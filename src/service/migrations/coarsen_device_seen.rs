use ruma::api::client::device::Device;
use tuwunel_core::{
	Result, info,
	utils::{ReadyExt, stream::TryExpect},
};

use crate::{Services, users::device::last_seen_day};

pub(super) const MARKER: &str = "anoncat_coarsen_device_seen";

/// Rounds the last-seen time stored with every device down to its day.
///
/// anoncat now keeps only the day a device was last seen; this rounds the
/// exact times older versions stored, then compacts so they leave the disk too.
pub(super) async fn coarsen_device_seen(services: &Services) -> Result {
	let db = &services.db;
	let cork = db.cork_and_sync();
	let metadata = db["userdeviceid_metadata"].clone();

	let rounded = metadata
		.raw_stream()
		.expect_ok()
		.ready_fold(0_usize, |rounded, (key, val)| {
			let Ok(mut device) = serde_json::from_slice::<Device>(val) else {
				return rounded;
			};

			let day = device.last_seen_ts.map(last_seen_day);
			if day == device.last_seen_ts {
				return rounded;
			}

			device.last_seen_ts = day;
			device.last_seen_ip = None;
			let val = serde_json::to_vec(&device).expect("device serializes");
			metadata.insert(key, val);

			rounded.saturating_add(1)
		})
		.await;

	drop(cork);
	info!(rounded, "Rounded device last-seen times to the day");

	metadata.compact_blocking(Default::default())
}
