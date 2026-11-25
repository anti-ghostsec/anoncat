//! Selectively removes historical accepted events from a room timeline.
//!
//! Purging preserves state events and leaves forward-extremity mappings
//! untouched while coordinating deletion from search, relation, and
//! redaction-retention indexes. Selection follows room stream order rather
//! than graph depth.

use futures::TryStreamExt;
use ruma::{RoomId, api::Direction, events::TimelineEventType};
use tuwunel_core::{Result, implement, trace, utils::stream::TryReadyExt, warn};
use tuwunel_matrix::{
	Event,
	pdu::{PduCount, PduEvent},
};

use super::{ExtractBody, RawPduId, bias_count};

/// Purges eligible room history strictly before a timeline count.
///
/// State events are preserved, and locally sent events remain unless
/// `delete_local_events` is set. Forward extremities are untouched, while
/// search, relation, and retained-original data are removed for each deleted
/// event, and the moderation's record of the event's media links and its
/// sender's post count. An event that can't be read is left where it is and
/// counted, and the purge goes on past it; a database error can still stop
/// the operation after partial progress.
#[implement(super::Service)]
pub async fn purge_history(
	&self,
	room_id: &RoomId,
	until: PduCount,
	delete_local_events: bool,
) -> Result<usize> {
	self.purge_history_except(room_id, until, delete_local_events, |_| false)
		.await
}

/// [`purge_history`](Self::purge_history), also keeping every event `keep`
/// picks.
#[implement(super::Service)]
pub async fn purge_history_except<F>(
	&self,
	room_id: &RoomId,
	until: PduCount,
	delete_local_events: bool,
	keep: F,
) -> Result<usize>
where
	F: Fn(&PduEvent) -> bool + Send + Sync,
{
	let shortroomid = self
		.services
		.short
		.get_shortroomid(room_id)
		.await?;

	let start = self
		.count_to_id(room_id, PduCount::min(), Direction::Forward)
		.await?;

	let prefix = start.shortroomid();

	let (purged, unreadable) = self
		.db
		.pduid_pdu
		.raw_stream_from(&start)
		.ready_try_take_while(move |kv| {
			let (key, _) = *kv;
			Ok(key.starts_with(&prefix) && RawPduId::from(key).pdu_count() < until)
		})
		.try_fold((0_usize, 0_usize), async |(purged, unreadable), (key, value)| {
			let Ok(pdu) = serde_json::from_slice::<PduEvent>(value) else {
				return Ok((purged, unreadable.saturating_add(1)));
			};

			if pdu.state_key.is_some()
				|| (!delete_local_events && self.services.globals.user_is_local(&pdu.sender))
				|| keep(&pdu)
			{
				return Ok((purged, unreadable));
			}

			let mut txn = self.db.db.txn();

			let raw_id = RawPduId::from(key);
			let count = raw_id.pdu_count();
			let event_id = pdu.event_id.clone();
			let ts: u64 = pdu.origin_server_ts.into();

			txn.del_raw(&self.db.pduid_pdu, key);
			txn.del_raw(&self.db.eventid_pduid, &event_id);
			txn.del_raw(&self.db.eventid_outlierpdu, &event_id);

			let room_id_ts_id = (room_id, ts, bias_count(raw_id.count()));
			txn.del(&self.db.roomid_tscount_pducount, room_id_ts_id);

			txn.execute();

			if pdu.kind == TimelineEventType::RoomMessage
				&& let Ok(ExtractBody { body: Some(body) }) = pdu.get_content()
			{
				self.services
					.search
					.deindex_pdu(shortroomid, &raw_id, &body);
			}

			self.services
				.pdu_metadata
				.purge_event_relations(shortroomid, count, room_id, &event_id)
				.await;

			self.services.retention.purge_original(&event_id);

			self.services.moderation.forget_event(&pdu);

			trace!(?event_id, ?room_id, "Purged");

			Ok((purged.saturating_add(1), unreadable))
		})
		.await?;

	if unreadable > 0 {
		warn!(%room_id, unreadable, "Purge passed over events it couldn't read");
	}

	Ok(purged)
}
