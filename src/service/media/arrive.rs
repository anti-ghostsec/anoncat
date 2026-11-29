//! Big files from other servers, written to disk as they arrive.
//!
//! A peer's file is read into memory only when it says it is small (see
//! [`Service::spool_over`]). Anything bigger, or of unknown size, goes to the
//! spool in the database directory (inside the encrypted vault) a piece at a
//! time, as uploads do, and from there to the storage providers. A 2 GB video
//! forwarded from another server never sits in memory whole.
//!
//! The authenticated download answers `multipart/mixed`: a JSON part, then
//! the file or a `Location` to fetch it from. Only the start (the JSON and
//! the file's headers) is held in memory; the file part goes to disk, less
//! the closing boundary, which is held back until the end.

use http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use ruma::http_headers::ContentDisposition;
use tuwunel_core::{Err, Result, implement};

use super::spool::{Spool, Spooled};

/// The most of a multipart answer read before the file part starts.
const MAX_PREAMBLE: usize = 64 * 1024;

/// Held back at the end of the file part, to find the closing boundary in.
const TAIL_SLACK: usize = 1024;

/// A file from another server, on disk.
pub(super) struct Arrived {
	pub(super) file: Spooled,
	pub(super) content_type: Option<String>,
	pub(super) content_disposition: Option<ContentDisposition>,
}

/// What a peer's authenticated download held.
pub(super) enum Streamed {
	File(Arrived),
	Location(String),
}

/// Writes the file in a `multipart/mixed` download to disk.
#[implement(super::Service)]
pub(super) async fn arrive_multipart(
	&self,
	mut response: reqwest::Response,
	limit: u64,
) -> Result<Streamed> {
	let Some(boundary) = response
		.headers()
		.get(CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
		.and_then(boundary_of)
	else {
		return Err!(BadServerResponse("Media answer isn't multipart/mixed"));
	};

	// The JSON part and the file part's headers.
	let mut head = Vec::new();
	let (headers, body_start) = loop {
		if let Some(found) = file_part_start(&head, &boundary) {
			break found;
		}
		if head.len() > MAX_PREAMBLE {
			return Err!(BadServerResponse("Media answer's file part never starts"));
		}
		let Some(chunk) = response.chunk().await? else {
			return Err!(BadServerResponse("Media answer ended before its file part"));
		};
		head.extend_from_slice(&chunk);
	};

	if let Some(location) = headers.location {
		return Ok(Streamed::Location(location));
	}

	let expected = response.content_length().unwrap_or(0);
	let mut out = Tail::new(self.spool(expected).await?, closing(&boundary), limit);
	out.write(&head[body_start..]).await?;
	drop(head);
	while let Some(chunk) = response.chunk().await? {
		out.write(&chunk).await?;
	}

	Ok(Streamed::File(Arrived {
		file: out.finish().await?,
		content_type: headers.content_type,
		content_disposition: headers
			.content_disposition
			.and_then(|v| ContentDisposition::try_from(v.as_bytes()).ok()),
	}))
}

/// Writes a plain download (the older media API) to disk.
#[implement(super::Service)]
pub(super) async fn arrive_plain(
	&self,
	mut response: reqwest::Response,
	limit: u64,
) -> Result<Arrived> {
	let header = |name| {
		response
			.headers()
			.get(name)
			.and_then(|v: &http::HeaderValue| v.to_str().ok())
			.map(str::to_owned)
	};
	let content_type = header(CONTENT_TYPE);
	let content_disposition = header(CONTENT_DISPOSITION)
		.and_then(|v| ContentDisposition::try_from(v.as_bytes()).ok());

	let mut spool = self
		.spool(response.content_length().unwrap_or(0))
		.await?;
	while let Some(chunk) = response.chunk().await? {
		if spool.len().saturating_add(chunk.len() as u64) > limit {
			return Err!(BadServerResponse("Response body exceeds the {limit} byte limit"));
		}
		spool.write(&chunk).await?;
	}

	Ok(Arrived {
		file: spool.finish().await?,
		content_type,
		content_disposition,
	})
}

/// The file part's headers, from the multipart answer.
#[derive(Debug, Default, PartialEq, Eq)]
struct PartHeaders {
	content_type: Option<String>,
	content_disposition: Option<String>,
	location: Option<String>,
}

/// The boundary named in a `multipart/mixed` content type.
fn boundary_of(content_type: &str) -> Option<String> {
	let (kind, params) = content_type.split_once(';')?;
	if !kind.trim().eq_ignore_ascii_case("multipart/mixed") {
		return None;
	}

	params.split(';').find_map(|param| {
		let (name, value) = param.split_once('=')?;
		name.trim()
			.eq_ignore_ascii_case("boundary")
			.then(|| value.trim().trim_matches('"').to_owned())
			.filter(|b| !b.is_empty())
	})
}

/// The closing delimiter's start, as it follows the file: `\r\n--boundary`.
fn closing(boundary: &str) -> Vec<u8> { format!("\r\n--{boundary}").into_bytes() }

/// Where the second part (the file) starts, and its headers, once `head`
/// holds that far.
fn file_part_start(head: &[u8], boundary: &str) -> Option<(PartHeaders, usize)> {
	let delim = format!("--{boundary}");
	let delim = delim.as_bytes();

	// The first part's delimiter, then the second's on a line of its own.
	let first = find(head, delim, 0)?;
	let second = find(head, &closing(boundary), first + delim.len())? + 2 + delim.len();
	// The rest of that line (spaces are allowed), then the part's headers.
	let line_end = find(head, b"\r\n", second)? + 2;
	if head.get(line_end..line_end + 2)? == b"\r\n" {
		// A part with no headers.
		return Some((PartHeaders::default(), line_end + 2));
	}
	let headers_end = find(head, b"\r\n\r\n", line_end)?;

	let mut headers = PartHeaders::default();
	for line in head[line_end..headers_end].split(|&b| b == b'\n') {
		let line = String::from_utf8_lossy(line);
		let Some((name, value)) = line.trim_end_matches('\r').split_once(':') else {
			continue;
		};
		let value = Some(value.trim().to_owned());
		match name.trim().to_ascii_lowercase().as_str() {
			| "content-type" => headers.content_type = value,
			| "content-disposition" => headers.content_disposition = value,
			| "location" => headers.location = value,
			| _ => {},
		}
	}

	Some((headers, headers_end + 4))
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
	haystack
		.get(from..)?
		.windows(needle.len())
		.position(|w| w == needle)
		.map(|at| at + from)
}

/// Writes the file part to the spool, holding back its last bytes until the
/// end, where the closing boundary is cut off.
struct Tail {
	spool: Spool,
	closing: Vec<u8>,
	held: Vec<u8>,
	limit: u64,
}

impl Tail {
	fn new(spool: Spool, closing: Vec<u8>, limit: u64) -> Self {
		Self { spool, closing, held: Vec::new(), limit }
	}

	fn hold(&self) -> usize { self.closing.len() + TAIL_SLACK }

	async fn write(&mut self, data: &[u8]) -> Result {
		self.held.extend_from_slice(data);
		let Some(out) = self.held.len().checked_sub(self.hold()) else {
			return Ok(());
		};
		if self.spool.len().saturating_add(out as u64) > self.limit {
			let limit = self.limit;
			return Err!(BadServerResponse("Response body exceeds the {limit} byte limit"));
		}
		self.spool.write(&self.held[..out]).await?;
		self.held.drain(..out);
		Ok(())
	}

	async fn finish(mut self) -> Result<Spooled> {
		let Some(end) = self
			.held
			.windows(self.closing.len())
			.rposition(|w| w == self.closing)
		else {
			return Err!(BadServerResponse("Media answer's file part has no end"));
		};
		if self.spool.len().saturating_add(end as u64) > self.limit {
			let limit = self.limit;
			return Err!(BadServerResponse("Response body exceeds the {limit} byte limit"));
		}
		self.spool.write(&self.held[..end]).await?;
		self.spool.finish().await
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn boundaries() {
		assert_eq!(boundary_of("multipart/mixed; boundary=abc").as_deref(), Some("abc"));
		assert_eq!(boundary_of("Multipart/Mixed;boundary=\"a b\"").as_deref(), Some("a b"));
		assert_eq!(boundary_of("application/json"), None);
		assert_eq!(boundary_of("multipart/mixed; charset=x"), None);
	}

	#[test]
	fn file_part() {
		let head = b"--xyz\r\nContent-Type: application/json\r\n\r\n{}\r\n--xyz\r\n\
			Content-Type: video/mp4\r\ncontent-disposition: attachment; filename=a.mp4\r\n\r\nDATA";
		let (headers, start) = file_part_start(head, "xyz").unwrap();
		assert_eq!(headers.content_type.as_deref(), Some("video/mp4"));
		assert_eq!(headers.content_disposition.as_deref(), Some("attachment; filename=a.mp4"));
		assert_eq!(headers.location, None);
		assert_eq!(&head[start..], b"DATA");

		let head = b"--xyz\r\n\r\n{}\r\n--xyz\r\nLocation: https://example.org/f\r\n\r\n";
		let (headers, _) = file_part_start(head, "xyz").unwrap();
		assert_eq!(headers.location.as_deref(), Some("https://example.org/f"));

		// Not there yet: the file's headers haven't all arrived.
		assert!(file_part_start(b"--xyz\r\n\r\n{}\r\n--xyz\r\nContent-Type: vi", "xyz").is_none());
	}

	/// What ruma sends (as this server does) is read back the same: the
	/// file's type and name, and the file without the closing boundary, which
	/// ends the answer (the router puts a streamed file in just before it).
	#[tokio::test]
	async fn reads_ruma_answer() {
		use ruma::api::{
			OutgoingResponse,
			federation::authenticated_media::{
				Content, ContentMetadata, FileOrLocation, get_content,
			},
		};

		let data: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
		let response = get_content::v1::Response {
			content: FileOrLocation::File(Content {
				file: data.clone(),
				content_type: Some("video/mp4".into()),
				content_disposition: ContentDisposition::try_from(&b"attachment; filename=a.mp4"[..])
					.ok(),
			}),
			metadata: ContentMetadata::new(),
		}
		.try_into_http_response::<Vec<u8>>()
		.unwrap();

		let boundary = boundary_of(
			response.headers()[CONTENT_TYPE].to_str().unwrap(),
		)
		.unwrap();
		let body = response.into_body();
		assert!(body.ends_with(format!("\r\n--{boundary}--").as_bytes()));

		let (headers, start) = file_part_start(&body, &boundary).unwrap();
		assert_eq!(headers.content_type.as_deref(), Some("video/mp4"));
		assert!(headers.content_disposition.unwrap().contains("a.mp4"));

		let dir = std::env::temp_dir().join(format!("anoncat-arrive-ruma-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let path = dir.join("f");
		let mut tail = Tail::new(Spool::at(path.clone()).await, closing(&boundary), 1 << 30);
		for chunk in body[start..].chunks(10_000) {
			tail.write(chunk).await.unwrap();
		}
		let spooled = tail.finish().await.unwrap();
		assert_eq!(std::fs::read(&path).unwrap(), data);
		drop(spooled);
		std::fs::remove_dir_all(&dir).ok();
	}

	/// The file is written whole, in any size of pieces, without the closing
	/// boundary; a file that never ends is refused.
	#[tokio::test]
	async fn tail_cuts_closing() {
		let dir = std::env::temp_dir().join(format!("anoncat-arrive-test-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let data: Vec<u8> = (0..300_000_u32).map(|i| (i % 253) as u8).collect();
		let mut body = data.clone();
		body.extend_from_slice(b"\r\n--xyz--\r\n");

		for piece in [1, 7, 4096, 1 << 20] {
			let path = dir.join(format!("f{piece}"));
			let mut tail = Tail::new(Spool::at(path.clone()).await, closing("xyz"), 1 << 30);
			for chunk in body.chunks(piece) {
				tail.write(chunk).await.unwrap();
			}
			let spooled = tail.finish().await.unwrap();
			assert_eq!(std::fs::read(&path).unwrap(), data, "pieces of {piece}");
			drop(spooled);
		}

		let mut tail = Tail::new(Spool::at(dir.join("cut")).await, closing("xyz"), 1 << 30);
		tail.write(&data).await.unwrap();
		assert!(tail.finish().await.is_err());

		let mut tail = Tail::new(Spool::at(dir.join("big")).await, closing("xyz"), 1000);
		assert!(tail.write(&body).await.is_err());
		std::fs::remove_dir_all(&dir).ok();
	}
}
