//! Arachnid Shield: the Canadian Centre for Child Protection's list of known
//! child sexual abuse material, asked about pictures and videos as they
//! arrive, after the server's own known bad files list and before the AI.
//!
//! Only PDQ hashes are sent, never the file: the 32-byte perceptual hashes
//! already taken here for the known bad files list (of a picture, or of six
//! stills of a video). A hash is the same for countless images and can't be
//! turned back into one. Nothing about who uploaded it or where it was
//! posted goes with it. Files that don't decode as a picture or video, such
//! as attachments in encrypted rooms, have no PDQ hash and aren't asked
//! about.
//!
//! It's on when the login file is there: `arachnid` beside the AI key file
//! (`ai_key_file`), holding the API username and password on two lines (or
//! as `username:password`). If Shield can't be reached the check is skipped
//! and the file goes on to the AI as before.

use std::time::Duration;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;
use tuwunel_core::{implement, warn};

use super::Service;

const PDQ_URL: &str = "https://shield.projectarachnid.com/v1/pdq/";
/// Uploads wait on this, so it's kept short.
const TIMEOUT: Duration = Duration::from_secs(8);
/// Hashes below this quality match too much to be trusted.
const MIN_QUALITY: u8 = 50;

#[derive(Deserialize)]
struct Answer {
	scanned_hashes: std::collections::HashMap<String, Option<Match>>,
}

#[derive(Deserialize)]
struct Match {
	classification: Option<String>,
}

/// The Shield login, read fresh so a newly saved one works at once.
#[implement(Service)]
fn shield_login(&self) -> Option<(String, String)> {
	let path = self
		.services
		.config
		.ai_key_file
		.as_ref()?
		.with_file_name("arachnid");
	let text = std::fs::read_to_string(path).ok()?;
	let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
	let first = lines.next()?;
	let (user, pass) = match lines.next() {
		| Some(pass) => (first, pass),
		| None => first.split_once(':')?,
	};
	(!user.is_empty() && !pass.is_empty()).then(|| (user.to_owned(), pass.to_owned()))
}

/// Whether Shield is set up.
#[implement(Service)]
#[must_use]
pub fn shield_enabled(&self) -> bool { self.shield_login().is_some() }

/// What Shield knows a file to be.
pub(super) enum ShieldMatch {
	/// Child sexual abuse material: refused or swapped at once.
	Csam(String),
	/// Anything else Shield lists, such as "harmful-abusive-material":
	/// reported for the admin to judge, not blocked.
	Other(String),
}

/// What Shield says these PDQ hashes are, if any is known: a picture's one
/// hash, or a video's frames (a single known frame is enough, as Shield
/// itself judges videos; csam wins over anything else).
#[implement(Service)]
pub(super) async fn shield_match(&self, hashes: &[([u8; 32], u8)]) -> Option<ShieldMatch> {
	let (user, pass) = self.shield_login()?;
	let b64 = base64::engine::general_purpose::STANDARD;
	let hashes: Vec<String> = hashes
		.iter()
		.filter(|(_, quality)| *quality >= MIN_QUALITY)
		.map(|(hash, _)| b64.encode(hash))
		.collect();
	if hashes.is_empty() {
		return None;
	}

	let response = self
		.client()
		.post(PDQ_URL)
		.basic_auth(user, Some(pass))
		.timeout(TIMEOUT)
		.json(&json!({ "hashes": hashes }))
		.send()
		.await;

	let answer: Answer = match response {
		| Ok(r) if r.status().is_success() => match r.json().await {
			| Ok(answer) => answer,
			| Err(e) => {
				warn!("Arachnid Shield's answer didn't read: {e}");
				return None;
			},
		},
		| Ok(r) => {
			warn!("Arachnid Shield refused the check: {}", r.status());
			return None;
		},
		| Err(e) => {
			warn!("Arachnid Shield couldn't be reached: {e}");
			return None;
		},
	};

	answer
		.scanned_hashes
		.into_values()
		.flatten()
		.filter_map(|m| m.classification)
		.filter(|c| c != "no-known-match")
		.max_by_key(|c| c == "csam")
		.map(|c| {
			let why = format!("Arachnid Shield: {c}");
			if c == "csam" { ShieldMatch::Csam(why) } else { ShieldMatch::Other(why) }
		})
}

/// Shield listed a file as something other than csam: it's kept and
/// shown as usual, and reported for the admin to look at and swap if it
/// should go.
#[implement(Service)]
pub(super) async fn shield_flagged(&self, at: &Arrival<'_>, why: &str) {
	let mut report = self.upload_report(at.from, at.origin);
	report.mxc = Some(at.mxc.to_owned());
	report.category = "Arachnid Shield".into();
	report.severity = "high".into();
	report.reason = format!(
		"{why}. Not blocked: Shield lists it as harmful or abusive but not as child sexual abuse \
		 material. Look at it and swap it if it should go."
	);
	report.suggested = "review".into();
	report.source = "arachnid".into();
	self.save_report(&report);

	self.services
		.admin
		.notify_loud(&format!("Arachnid Shield flagged a file from {} ({why}). See Reports.", at.from))
		.await;
}

/// Where a file being checked came from, for a report if Shield flags it.
pub struct Arrival<'a> {
	pub mxc: &'a str,
	/// Who uploaded it, or the server it came from.
	pub from: &'a str,
	/// "Checked on upload", "Fetched from another server".
	pub origin: &'a str,
}
