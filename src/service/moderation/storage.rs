//! Keeping this server from being used as free file storage.
//!
//! Tools exist that sign in to any homeserver, cut a file into encrypted
//! pieces of about a megabyte (`chunk_0.enc`, `chunk_1.enc`, ...) and upload
//! them as media without ever posting them in a room. The list of pieces is
//! shared somewhere else, so anyone can put the file back together through
//! this server, and nobody here ever sees what it is.
//!
//! Real attachments get posted: one message per file, even in encrypted rooms,
//! where the server can't read which file a message carries but still sees
//! the message. So an account may upload only as many files as it posted
//! messages over the last day, plus an allowance; pieces named like those
//! tools' are refused outright. Admins aren't limited.
//!
//! To find what got through, every event's mxc:// links are recorded with the
//! room they appeared in (`anoncat_mxc_rooms`), and each local account's posts
//! are counted (`anoncat_sender_posts`). Events from before this existed are
//! read once, in the background, at the first start; the panel can ask again.

use std::{
	collections::{BTreeMap, HashMap, VecDeque},
	sync::{
		Arc, LazyLock,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use futures::StreamExt;
use regex::Regex;
use ruma::{Mxc, OwnedRoomId, OwnedUserId, RoomId, UserId, events::TimelineEventType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use tuwunel_core::{
	Err, Result, implement, info,
	utils::{
		stream::{ReadyExt, TryIgnore},
		time::now_millis,
	},
	warn,
};
use tuwunel_matrix::{Event, PduEvent};

/// Marks that events from before the index existed have been read.
const INDEXED_KEY: &[u8] = b"storage_index:v1";
/// How far back uploads and posts are compared.
const WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
/// Links recorded from one event; real ones carry one or two.
const MXCS_PER_EVENT: usize = 32;
/// How deep into an event's content links are looked for.
const MAX_DEPTH: usize = 6;
/// Uploads beyond posts before an account is listed as suspicious.
const FLAG_SLACK: usize = 20;

/// File-splitting tools' piece names: `chunk_12.enc`, `part0003.bin` and
/// the like.
static PIECE_NAME: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(r"(?i)^(chunk|part|piece|shard|blob|seg(ment)?)[_\-.]?\d+(\.(enc|bin|dat|part|chunk))?$")
		.expect("valid regex")
});

/// Whether an upload's file name is one of those tools' pieces.
#[must_use]
pub fn piece_name(name: &str) -> bool { PIECE_NAME.is_match(name.trim()) }

/// One account's uploads and posts over the last [`WINDOW`], kept in memory.
#[derive(Default)]
pub(super) struct Recent {
	uploads: VecDeque<Instant>,
	posts: VecDeque<Instant>,
}

impl Recent {
	fn prune(&mut self, now: Instant) {
		for times in [&mut self.uploads, &mut self.posts] {
			while times
				.front()
				.is_some_and(|t| now.duration_since(*t) > WINDOW)
			{
				times.pop_front();
			}
		}
	}
}

/// The background read of past events.
#[derive(Default)]
pub(super) struct Scan {
	running: AtomicBool,
	events: AtomicU64,
}

/// Where the index stands, for the panel.
#[derive(Clone, Copy, Serialize)]
pub struct IndexStatus {
	/// Events from before the index existed have all been read.
	pub indexed: bool,
	pub scanning: bool,
	/// Events read so far by the running (or last) scan.
	pub events_read: u64,
}

/// One local account's uploads, for the panel's storage check.
#[derive(Serialize)]
pub struct Uploader {
	pub user_id: String,
	pub uploads: usize,
	pub bytes: u64,
	/// Uploads whose link was seen in some room. Files posted in encrypted
	/// rooms never are, since their messages can't be read.
	pub in_rooms: usize,
	/// Messages they've posted, encrypted ones included.
	pub posts: u64,
	pub pieces: usize,
	pub piece_bytes: u64,
	pub newest_ts: u64,
	pub flagged: bool,
	pub reasons: Vec<String>,
}

/// Records an event's mxc:// links and counts a local account's post. Runs on
/// every event this server accepts.
#[implement(super::Service)]
pub fn record_event(&self, pdu: &PduEvent) {
	let content = pdu.content().get();
	if content.contains("mxc://") {
		for mxc in mxcs_in(content) {
			self.mxc_rooms
				.insert(&mxc_room_key(&mxc, pdu.room_id()), []);
		}
	}

	if is_post(pdu.kind()) && self.services.globals.user_is_local(pdu.sender()) {
		self.add_posts(pdu.sender(), 1);
		self.recent
			.lock()
			.expect("locked")
			.entry(pdu.sender().to_owned())
			.or_default()
			.posts
			.push_back(Instant::now());
	}
}

/// Takes a purged event back out of the index: its media links in its room,
/// and, for a local account's post, one from the account's count. A link
/// another message in the same room still carries goes too; reading the
/// events again (the panel's Storage page) records it once more.
#[implement(super::Service)]
pub fn forget_event(&self, pdu: &PduEvent) {
	let content = pdu.content().get();
	if content.contains("mxc://") {
		for mxc in mxcs_in(content) {
			self.mxc_rooms
				.remove(&mxc_room_key(&mxc, pdu.room_id()));
		}
	}

	if is_post(pdu.kind()) && self.services.globals.user_is_local(pdu.sender()) {
		self.remove_posts(pdu.sender(), 1);
	}
}

/// Takes a deleted room out of the index: every link seen in it, and its
/// local accounts' posts from their counts. Run before its events go.
#[implement(super::Service)]
pub async fn forget_room_index(&self, room_id: &RoomId) {
	let mut posts: HashMap<OwnedUserId, u64> = HashMap::new();
	let events = self
		.services
		.timeline
		.pdus(None, room_id, None)
		.ignore_err();
	futures::pin_mut!(events);
	while let Some((_, pdu)) = events.next().await {
		if is_post(pdu.kind()) && self.services.globals.user_is_local(pdu.sender()) {
			let n = posts.entry(pdu.sender().to_owned()).or_default();
			*n = n.saturating_add(1);
		}
	}
	for (user, n) in posts {
		self.remove_posts(&user, n);
	}

	// Keys are the link, 0xFF, then the room: every one ending in this room.
	let mut suffix = vec![0xFF];
	suffix.extend_from_slice(room_id.as_bytes());
	let keys: Vec<Vec<u8>> = self
		.mxc_rooms
		.raw_keys()
		.ignore_err()
		.ready_filter(|key| key.ends_with(&suffix))
		.map(<[u8]>::to_vec)
		.collect()
		.await;
	for key in &keys {
		self.mxc_rooms.remove(key);
	}
}

/// Refuses an upload that would make this server someone's file storage, and
/// counts it otherwise.
#[implement(super::Service)]
pub async fn check_upload(&self, user: &UserId, filename: Option<&str>) -> Result {
	if !self.guards(user).await {
		return Ok(());
	}

	check_name(filename)?;

	let allowance = usize::try_from(self.settings().upload_allowance).unwrap_or(usize::MAX);
	let now = Instant::now();
	let mut recent = self.recent.lock().expect("locked");
	let mine = recent.entry(user.to_owned()).or_default();
	mine.prune(now);
	if mine.uploads.len() >= mine.posts.len().saturating_add(allowance) {
		return Err!(Request(Forbidden(
			"You've uploaded many files today without posting them. Post what you've \
			 uploaded in a room before uploading more."
		)));
	}

	mine.uploads.push_back(now);

	Ok(())
}

/// Refuses only a split-file piece: for content sent to a link made earlier,
/// which was counted when it was made.
#[implement(super::Service)]
pub async fn check_upload_name(&self, user: &UserId, filename: Option<&str>) -> Result {
	if self.guards(user).await {
		check_name(filename)?;
	}

	Ok(())
}

/// Whether the upload limits apply to this account.
#[implement(super::Service)]
async fn guards(&self, user: &UserId) -> bool {
	self.settings().upload_guard && !self.services.admin.user_is_admin(user).await
}

fn check_name(filename: Option<&str>) -> Result {
	if filename.is_some_and(piece_name) {
		return Err!(Request(Forbidden(
			"This server doesn't store pieces of split-up files. Send files whole, in a room."
		)));
	}

	Ok(())
}

/// Takes out of the index what nothing needs any more: links to this
/// server's own files that are gone, links seen only in rooms this server has
/// left, and the post counts of accounts that are gone or deactivated. Run by
/// the cleanup; skipped while the index is being read again.
/// Returns (links, counts) removed.
#[implement(super::Service)]
pub async fn prune_index(&self) -> (usize, usize) {
	if self.scan.running.load(Ordering::Relaxed) {
		return (0, 0);
	}

	let keys: Vec<Vec<u8>> = self
		.mxc_rooms
		.raw_keys()
		.ignore_err()
		.map(<[u8]>::to_vec)
		.collect()
		.await;

	let our_name = self.services.globals.server_name();
	let mut gone_files: HashMap<String, bool> = HashMap::new();
	let mut left_rooms: HashMap<OwnedRoomId, bool> = HashMap::new();
	let mut links = 0_usize;
	for key in &keys {
		let Some(split) = key.iter().position(|&b| b == 0xFF) else {
			continue;
		};
		let (Ok(mxc), Ok(room)) = (
			std::str::from_utf8(&key[..split]),
			std::str::from_utf8(&key[split.saturating_add(1)..]),
		) else {
			continue;
		};

		let file_gone = match gone_files.get(mxc) {
			| Some(&gone) => gone,
			| None => {
				let gone = match <Mxc<'_>>::try_from(mxc) {
					| Ok(parsed) if self.services.globals.server_is_ours(parsed.server_name) =>
						self.services.media.media_entry(&parsed).await.is_none(),
					| _ => false,
				};
				gone_files.insert(mxc.to_owned(), gone);
				gone
			},
		};

		let room_left = match OwnedRoomId::try_from(room) {
			| Ok(room) => match left_rooms.get(&room) {
				| Some(&left) => left,
				| None => {
					let left = !self
						.services
						.state_cache
						.server_in_room(our_name, &room)
						.await;
					left_rooms.insert(room, left);
					left
				},
			},
			| Err(_) => true,
		};

		if file_gone || room_left {
			self.mxc_rooms.remove(key.as_slice());
			links = links.saturating_add(1);
		}
	}

	let users: Vec<Vec<u8>> = self
		.sender_posts
		.raw_keys()
		.ignore_err()
		.map(<[u8]>::to_vec)
		.collect()
		.await;
	let mut counts = 0_usize;
	for key in &users {
		let keep = match std::str::from_utf8(key).ok().and_then(|u| UserId::parse(u).ok()) {
			| Some(user) =>
				self.services.users.exists(&user).await
					&& !self
						.services
						.users
						.is_deactivated(&user)
						.await
						.unwrap_or(false),
			| None => false,
		};
		if !keep {
			self.sender_posts.remove(key.as_slice());
			counts = counts.saturating_add(1);
		}
	}

	if links > 0 || counts > 0 {
		info!(links, counts, "Pruned the media index");
	}

	(links, counts)
}

/// Rooms an mxc:// link has been seen in.
#[implement(super::Service)]
pub async fn rooms_of(&self, mxc: &str) -> Vec<OwnedRoomId> {
	let prefix = mxc_prefix(mxc);
	self.mxc_rooms
		.raw_keys_prefix(&prefix)
		.ignore_err()
		.filter_map(async |key| {
			let room = std::str::from_utf8(key.get(prefix.len()..)?).ok()?;
			RoomId::parse(room).ok()
		})
		.collect()
		.await
}

/// Whether an mxc:// link has been seen in any room.
#[implement(super::Service)]
pub async fn in_any_room(&self, mxc: &str) -> bool {
	let prefix = mxc_prefix(mxc);
	let keys = self.mxc_rooms.raw_keys_prefix(&prefix).ignore_err();
	futures::pin_mut!(keys);
	keys.next().await.is_some()
}

/// The thumbnails the messages carrying a file show with it, from rooms that
/// aren't encrypted. A video's still, or a picture's small copy, is a file of
/// its own, and stays when only the file is swapped.
#[implement(super::Service)]
pub async fn thumbnails_of(&self, mxc: &str) -> Vec<String> {
	let mut found: Vec<String> = Vec::new();
	for room in self.rooms_of(mxc).await {
		let posts: Vec<_> = self
			.services
			.timeline
			.pdus_rev(None, &room, None)
			.ignore_err()
			.take(THUMBS_EVENTS_READ)
			.filter(|(_, pdu)| std::future::ready(pdu.content().get().contains(mxc)))
			.take(THUMBS_POSTS)
			.collect()
			.await;
		for (_, pdu) in posts {
			let Ok(content) = serde_json::from_str::<Value>(pdu.content().get()) else {
				continue;
			};
			// Only a message that is this file: one that merely uses it as
			// its own thumbnail doesn't make its file a thumbnail.
			if content.get("url").and_then(Value::as_str) != Some(mxc) {
				continue;
			}
			let info = content.get("info");
			let thumbs = [
				info.and_then(|i| i.get("thumbnail_url")),
				info.and_then(|i| i.get("thumbnail_file"))
					.and_then(|f| f.get("url")),
			];
			for thumb in thumbs.into_iter().flatten().filter_map(Value::as_str) {
				if thumb != mxc
					&& Mxc::try_from(thumb).is_ok()
					&& !found.iter().any(|f| f == thumb)
				{
					found.push(thumb.to_owned());
				}
			}
		}
	}

	found
}

/// Messages a local account has posted, as far as this server knows.
#[implement(super::Service)]
pub async fn posts_by(&self, user: &UserId) -> u64 {
	self.sender_posts
		.get(user.as_bytes())
		.await
		.ok()
		.and_then(|v| v.as_ref().try_into().ok())
		.map_or(0, u64::from_be_bytes)
}

#[implement(super::Service)]
fn add_posts(&self, user: &UserId, n: u64) {
	// One lock for every count, so two posts at once both land.
	let _guard = self.posts_lock.lock().expect("locked");
	let old = self
		.sender_posts
		.get_blocking(user.as_bytes())
		.ok()
		.and_then(|v| v.as_ref().try_into().ok())
		.map_or(0, u64::from_be_bytes);
	self.sender_posts
		.insert(user.as_bytes(), old.saturating_add(n).to_be_bytes());
}

#[implement(super::Service)]
fn remove_posts(&self, user: &UserId, n: u64) {
	let _guard = self.posts_lock.lock().expect("locked");
	let old = self
		.sender_posts
		.get_blocking(user.as_bytes())
		.ok()
		.and_then(|v| v.as_ref().try_into().ok())
		.map_or(0, u64::from_be_bytes);
	match old.saturating_sub(n) {
		| 0 => self.sender_posts.remove(user.as_bytes()),
		| left => self
			.sender_posts
			.insert(user.as_bytes(), left.to_be_bytes()),
	}
}

#[implement(super::Service)]
pub async fn index_status(&self) -> IndexStatus {
	IndexStatus {
		indexed: self.settings_map.get(INDEXED_KEY).await.is_ok(),
		scanning: self.scan.running.load(Ordering::Relaxed),
		events_read: self.scan.events.load(Ordering::Relaxed),
	}
}

/// Reads past events once, at the first start after the index was added.
#[implement(super::Service)]
pub(super) async fn index_if_new(self: &Arc<Self>) {
	if self.settings_map.get(INDEXED_KEY).await.is_err() {
		self.start_index_scan();
	}
}

/// Reads every stored event into the index, in the background. Does nothing
/// while a read is running already.
#[implement(super::Service)]
pub fn start_index_scan(self: &Arc<Self>) {
	if self.scan.running.swap(true, Ordering::Relaxed) {
		return;
	}

	let this = Arc::clone(self);
	self.services.server.runtime().spawn(async move {
		this.scan.events.store(0, Ordering::Relaxed);
		info!("Indexing where media appears in rooms...");
		let Some(posts) = this.index_scan().await else {
			this.scan.running.store(false, Ordering::Relaxed);
			return;
		};
		this.sender_posts.clear().await;
		for (user, n) in posts {
			this.sender_posts
				.insert(user.as_bytes(), n.to_be_bytes());
		}
		this.settings_map
			.insert(INDEXED_KEY, now_millis().to_be_bytes());
		info!("Media index done: {} events read", this.scan.events.load(Ordering::Relaxed));
		this.scan.running.store(false, Ordering::Relaxed);
	});
}

/// Records every stored event's links, and returns each local account's
/// posts; nothing when the server began shutting down before the end.
#[implement(super::Service)]
async fn index_scan(&self) -> Option<BTreeMap<OwnedUserId, u64>> {
	let mut posts: HashMap<OwnedUserId, u64> = HashMap::new();
	let events = self.services.timeline.pdus_raw().ignore_err();
	futures::pin_mut!(events);
	loop {
		// Each event is done with before the next await; they borrow the cursor.
		match events.next().await {
			| Some(value) => self.index_row(value, &mut posts),
			| None => break,
		}
		let read = self.scan.events.fetch_add(1, Ordering::Relaxed);
		if read % 1024 == 0 {
			tokio::task::yield_now().await;
			if self.services.server.is_stopping() {
				warn!("Media index stopped for shutdown; it runs again at the next start.");
				return None;
			}
		}
	}

	Some(posts.into_iter().collect())
}

#[implement(super::Service)]
fn index_row(&self, value: &[u8], posts: &mut HashMap<OwnedUserId, u64>) {
	#[derive(Deserialize)]
	struct Row<'a> {
		#[serde(borrow)]
		room_id: Option<&'a str>,
		#[serde(borrow)]
		sender: &'a str,
		#[serde(rename = "type", borrow)]
		kind: &'a str,
		#[serde(borrow)]
		content: Option<&'a RawValue>,
	}

	let Ok(row) = serde_json::from_slice::<Row<'_>>(value) else {
		return;
	};
	if let Some(room) = row.room_id.and_then(|r| RoomId::parse(r).ok())
		&& let Some(content) = row.content
		&& content.get().contains("mxc://")
	{
		for mxc in mxcs_in(content.get()) {
			self.mxc_rooms
				.insert(&mxc_room_key(&mxc, &room), []);
		}
	}
	if is_post(&row.kind.into())
		&& let Ok(user) = UserId::parse(row.sender)
		&& self.services.globals.user_is_local(&user)
	{
		let n = posts.entry(user).or_default();
		*n = n.saturating_add(1);
	}
}

/// Every local account with uploads, the suspicious ones first.
#[implement(super::Service)]
pub async fn uploaders(&self) -> Vec<Uploader> {
	let by_user = self.services.media.uploads_by_user().await;
	let mut out = Vec::with_capacity(by_user.len());
	for (user, entries) in by_user {
		let mut row = Uploader {
			user_id: user.to_string(),
			uploads: entries.len(),
			bytes: 0,
			in_rooms: 0,
			posts: self.posts_by(&user).await,
			pieces: 0,
			piece_bytes: 0,
			newest_ts: 0,
			flagged: false,
			reasons: Vec::new(),
		};
		for entry in &entries {
			let bytes = entry.media_length.unwrap_or(0);
			row.bytes = row.bytes.saturating_add(bytes);
			row.newest_ts = row.newest_ts.max(entry.created_ts);
			if self.in_any_room(entry.mxc.as_str()).await {
				row.in_rooms = row.in_rooms.saturating_add(1);
			}
			if entry.upload_name.as_deref().is_some_and(piece_name) {
				row.pieces = row.pieces.saturating_add(1);
				row.piece_bytes = row.piece_bytes.saturating_add(bytes);
			}
		}

		if row.pieces > 0 {
			row.reasons.push(if row.pieces == 1 {
				"1 upload is named like a piece of a split-up file (chunk_0.enc and so on)".to_owned()
			} else {
				format!(
					"{} uploads are named like pieces of a split-up file (chunk_0.enc and so on)",
					row.pieces
				)
			});
		}
		let posts = usize::try_from(row.posts).unwrap_or(usize::MAX);
		if row.uploads > posts.saturating_mul(2).saturating_add(FLAG_SLACK) {
			row.reasons.push(format!(
				"{} uploads but only {} messages posted",
				row.uploads, row.posts
			));
		}
		row.flagged = !row.reasons.is_empty();
		out.push(row);
	}

	out.sort_by(|a, b| b.flagged.cmp(&a.flagged).then(b.bytes.cmp(&a.bytes)));
	out
}

/// Deletes a local account's uploads: only the split-file pieces, or all.
/// Returns how many and how many bytes.
#[implement(super::Service)]
pub async fn delete_uploads(&self, user: &UserId, only_pieces: bool) -> Result<(usize, u64)> {
	if !self.services.globals.user_is_local(user) {
		return Err!(Request(InvalidParam("{user} isn't an account on this server.")));
	}

	let entries = self.services.media.user_media(user).await?;
	let (mut items, mut bytes) = (0_usize, 0_u64);
	for entry in entries {
		if only_pieces && !entry.upload_name.as_deref().is_some_and(piece_name) {
			continue;
		}
		let Ok(mxc) = <Mxc<'_>>::try_from(entry.mxc.as_str()) else {
			continue;
		};
		match self.services.media.delete(&mxc).await {
			| Ok(()) => {
				items = items.saturating_add(1);
				bytes = bytes.saturating_add(entry.media_length.unwrap_or(0));
			},
			| Err(e) => warn!("Couldn't delete {mxc}: {e}"),
		}
	}

	Ok((items, bytes))
}

/// Deletes one of this server's files for the account that uploaded it,
/// with its thumbnails, here and in the archive. Every message on this server
/// carrying it stops showing it, forwards included: whoever posted a file
/// decides when it's gone, not whoever passed it on. Other servers keep
/// whatever copy they already fetched. Returns whether it was deleted; a
/// file another account uploaded, or that isn't this server's, is refused.
#[implement(super::Service)]
pub async fn delete_own_media(&self, user: &UserId, mxc: &str) -> Result<bool> {
	let Ok(parsed) = <Mxc<'_>>::try_from(mxc) else {
		return Err!(Request(InvalidParam("That isn't an mxc:// link.")));
	};

	if !self.services.globals.server_is_ours(parsed.server_name) {
		return Err!(Request(Forbidden("Only this server's own files can be deleted here.")));
	}

	match self.services.media.uploader(&parsed).await {
		| Some(uploader) if uploader.as_str() == user.as_str() => {},
		// Already gone, or never recorded: nothing to do.
		| None => return Ok(false),
		| Some(_) => return Err!(Request(Forbidden("Only the account that uploaded a file can delete it."))),
	}

	self.services.media.delete(&parsed).await?;

	let prefix = mxc_prefix(mxc);
	let keys: Vec<Vec<u8>> = self
		.mxc_rooms
		.raw_keys_prefix(&prefix)
		.ignore_err()
		.map(<[u8]>::to_vec)
		.collect()
		.await;
	for key in &keys {
		self.mxc_rooms.remove(key.as_slice());
	}

	Ok(true)
}

/// When someone deletes their own message, deletes the files it carried
/// that they uploaded (forwarded copies stop showing them too). Encrypted
/// messages hide which file they carry, so for those the app asks with
/// [`Service::delete_own_media`] itself. Returns how many were deleted.
#[implement(super::Service)]
pub async fn delete_media_of_redacted(
	&self,
	redacter: &UserId,
	sender: &UserId,
	kind: &str,
	content: &str,
) -> usize {
	// Only a message's own attachment: not a reaction, a profile or room
	// change, or a link typed into the text.
	if redacter != sender
		|| !matches!(kind, "m.room.message" | "m.sticker")
		|| !self.services.globals.user_is_local(sender)
		|| !content.contains("mxc://")
	{
		return 0;
	}

	let mut deleted = 0_usize;
	for mxc in attachments_in(content) {
		if self.media_in_use(sender, &mxc).await {
			tuwunel_core::debug!("Kept {mxc} of a deleted message: still in use");
			continue;
		}

		match self.delete_own_media(sender, &mxc).await {
			| Ok(true) => deleted = deleted.saturating_add(1),
			| Ok(false) => {},
			// Someone else's file (a forward of it, say): that stays theirs.
			| Err(e) => tuwunel_core::debug!("Kept {mxc} of a deleted message: {e}"),
		}
	}

	if deleted > 0 {
		info!(deleted, "Deleted the files of a message its sender deleted");
	}

	deleted
}

/// Whether a file is still used where deleting a message shouldn't reach:
/// the account's own picture, its account data (personal emoji and sticker
/// packs), or the current state of a room it appeared in (a room's picture,
/// a room's emoji pack). Those stay until changed there.
#[implement(super::Service)]
async fn media_in_use(&self, user: &UserId, mxc: &str) -> bool {
	use ruma::events::AnyRawAccountDataEvent;

	if self
		.services
		.profile
		.avatar_url(user)
		.await
		.is_ok_and(|avatar| avatar.as_str() == mxc)
	{
		return true;
	}

	let in_account_data = self
		.services
		.account_data
		.changes_since(None, user, 0, None)
		.any(|event| {
			let json = match &event {
				| AnyRawAccountDataEvent::Global(raw) => raw.json().get(),
				| AnyRawAccountDataEvent::Room(raw) => raw.json().get(),
			};
			futures::future::ready(json.contains(mxc))
		})
		.await;
	if in_account_data {
		return true;
	}

	let prefix = mxc_prefix(mxc);
	let rooms: Vec<OwnedRoomId> = self
		.mxc_rooms
		.raw_keys_prefix(&prefix)
		.ignore_err()
		.ready_filter_map(|key| {
			let room = std::str::from_utf8(key.get(prefix.len()..)?).ok()?;
			OwnedRoomId::try_from(room).ok()
		})
		.collect()
		.await;
	for room in &rooms {
		let in_state = self
			.services
			.state_accessor
			.room_state_full_pdus(room)
			.ignore_err()
			.any(|pdu| futures::future::ready(pdu.content().get().contains(mxc)))
			.await;
		if in_state {
			return true;
		}
	}

	false
}

/// A message's attachment links: the file, its encrypted form, and its
/// thumbnail. Links anywhere else in it (typed into the text, say) aren't
/// what the message carries.
fn attachments_in(content: &str) -> Vec<String> {
	let Ok(value) = serde_json::from_str::<Value>(content) else {
		return Vec::new();
	};

	let mut out: Vec<String> = Vec::new();
	for path in [
		&["url"][..],
		&["file", "url"],
		&["info", "thumbnail_url"],
		&["info", "thumbnail_file", "url"],
	] {
		let link = path
			.iter()
			.try_fold(&value, |v, key| v.get(key))
			.and_then(Value::as_str);
		if let Some(link) = link
			&& Mxc::try_from(link).is_ok()
			&& !out.iter().any(|seen| seen == link)
		{
			out.push(link.to_owned());
		}
	}

	out
}

/// Messages that carry a file, or could: everything a person posts.
fn is_post(kind: &TimelineEventType) -> bool {
	matches!(
		kind,
		TimelineEventType::RoomMessage
			| TimelineEventType::RoomEncrypted
			| TimelineEventType::Sticker
	)
}

/// Messages read back per room looking for the ones that carry a file.
const THUMBS_EVENTS_READ: usize = 50_000;
/// Messages carrying the file looked at per room.
const THUMBS_POSTS: usize = 20;

fn mxc_prefix(mxc: &str) -> Vec<u8> {
	let mut key = mxc.as_bytes().to_vec();
	key.push(0xFF);
	key
}

fn mxc_room_key(mxc: &str, room: &RoomId) -> Vec<u8> {
	let mut key = mxc_prefix(mxc);
	key.extend_from_slice(room.as_bytes());
	key
}

/// The valid mxc:// links anywhere in an event's content.
fn mxcs_in(content: &str) -> Vec<String> {
	fn walk(value: &Value, depth: usize, out: &mut Vec<String>) {
		if out.len() >= MXCS_PER_EVENT || depth > MAX_DEPTH {
			return;
		}
		match value {
			| Value::String(s) if s.starts_with("mxc://") =>
				if Mxc::try_from(s.as_str()).is_ok() && !out.contains(s) {
					out.push(s.clone());
				},
			| Value::Array(items) => items
				.iter()
				.for_each(|v| walk(v, depth.saturating_add(1), out)),
			| Value::Object(map) => map
				.values()
				.for_each(|v| walk(v, depth.saturating_add(1), out)),
			| _ => {},
		}
	}

	let mut out = Vec::new();
	if let Ok(value) = serde_json::from_str::<Value>(content) {
		walk(&value, 0, &mut out);
	}

	out
}

#[cfg(test)]
mod tests {
	use super::{mxcs_in, piece_name};

	#[test]
	fn pieces() {
		for name in ["chunk_0.enc", "chunk_1234.enc", "CHUNK_7.ENC", "part0003.bin", "piece-12"] {
			assert!(piece_name(name), "{name}");
		}
		for name in ["holiday.jpg", "chunk.enc", "image.png", "partner.pdf", "chunky_5.mp4"] {
			assert!(!piece_name(name), "{name}");
		}
	}

	#[test]
	fn links() {
		let content = r#"{"msgtype":"m.image","url":"mxc://a.org/abc","info":{"thumbnail_url":"mxc://a.org/def"},"body":"mxc://not valid"}"#;
		let mut found = mxcs_in(content);
		found.sort();
		assert_eq!(found, ["mxc://a.org/abc", "mxc://a.org/def"]);
	}
}
