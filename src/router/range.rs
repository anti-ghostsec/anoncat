//! Media downloads without holding big files in memory. Partial requests
//! (`Range: bytes=…`) are answered with 206 Partial Content, so video
//! players can seek and start playing before the whole file has arrived;
//! a big file downloaded whole is streamed from storage.
//!
//! The reading is done by the download handler (see
//! `tuwunel_service::media::range`); this passes the request in and dresses
//! the answer. Several ranges in one request, or `If-Range`, get the whole
//! file, which HTTP allows.
//!
//! Another server downloading a big file here gets it streamed too: the
//! handler answers with the file left out, and the file is put back in, read
//! from storage as it goes out, where the answer's last part ends.

use axum::{body::Body, extract::Request, middleware::Next, response::Response};
use bytes::Bytes;
use futures::{StreamExt, stream::BoxStream};
use http::{
	HeaderValue, Method, StatusCode,
	header::{
		ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_ENCODING, CONTENT_LENGTH,
		CONTENT_RANGE, CONTENT_TYPE, IF_RANGE, RANGE,
	},
	response::Parts,
};
use tuwunel_service::media::range::{Answer, WANTED, Wanted};

/// Where apps download files from.
const DOWNLOADS: &[&str] = &["/_matrix/client/v1/media/download/"];

/// Where other servers download files from.
const FEDERATION_DOWNLOADS: &[&str] = &["/_matrix/federation/v1/media/download/"];

/// The most of a federation answer, less its file, read to put the file in.
const MAX_ENVELOPE: usize = 64 * 1024;

pub(crate) async fn handle(req: Request, next: Next) -> Response {
	if *req.method() != Method::GET {
		return next.run(req).await;
	}

	let path = req.uri().path();
	if DOWNLOADS.iter().any(|p| path.starts_with(p)) {
		client(req, next).await
	} else if FEDERATION_DOWNLOADS
		.iter()
		.any(|p| path.starts_with(p))
	{
		federation(req, next).await
	} else {
		next.run(req).await
	}
}

/// A server's download: a big file goes out streamed, whole.
async fn federation(mut req: Request, next: Next) -> Response {
	req.headers_mut().remove(ACCEPT_ENCODING);
	let (response, answer) = WANTED
		.scope(Wanted::new(None), async move {
			let response = next.run(req).await;
			(response, WANTED.with(Wanted::take))
		})
		.await;

	let Some(Answer::Whole { total, body: file }) = answer else {
		return response;
	};
	if response.status() != StatusCode::OK || response.headers().contains_key(CONTENT_ENCODING) {
		return response;
	}

	let (parts, body) = response.into_parts();
	splice(parts, body, total, file)
		.await
		.unwrap_or_else(|| {
			let mut response = Response::new(Body::empty());
			*response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
			response
		})
}

/// Puts the file into a multipart answer that was made without it: just
/// before the closing boundary, which ends the answer.
async fn splice(
	mut parts: Parts,
	body: Body,
	total: u64,
	file: BoxStream<'static, std::io::Result<Bytes>>,
) -> Option<Response> {
	let boundary = parts
		.headers
		.get(CONTENT_TYPE)?
		.to_str()
		.ok()?
		.split(';')
		.find_map(|p| p.trim().strip_prefix("boundary="))?
		.trim_matches('"')
		.to_owned();
	let envelope = axum::body::to_bytes(body, MAX_ENVELOPE).await.ok()?;
	let end = format!("\r\n--{boundary}--");
	let start = envelope.strip_suffix(end.as_bytes())?;

	let len = (start.len() as u64)
		.saturating_add(total)
		.saturating_add(end.len() as u64);
	let start = envelope.slice(..start.len());
	let stream = futures::stream::once(async move { Ok(start) })
		.chain(file)
		.chain(futures::stream::once(async move { Ok(Bytes::from(end)) }));

	parts
		.headers
		.insert(CONTENT_LENGTH, header(&len.to_string()));
	Some(Response::from_parts(parts, Body::from_stream(stream)))
}

/// An app's download: pieces for a video player, or a big file streamed.
async fn client(mut req: Request, next: Next) -> Response {
	let spec = req
		.headers()
		.get(RANGE)
		.and_then(|v| v.to_str().ok())
		.filter(|_| !req.headers().contains_key(IF_RANGE))
		.map(str::to_owned);

	// Byte positions count in the file as stored, not a compressed copy; and
	// a streamed body goes out as stored.
	req.headers_mut().remove(ACCEPT_ENCODING);
	let (response, answer) = WANTED
		.scope(Wanted::new(spec), async move {
			let response = next.run(req).await;
			(response, WANTED.with(Wanted::take))
		})
		.await;

	if response.status() != StatusCode::OK || response.headers().contains_key(CONTENT_ENCODING) {
		return response;
	}
	let (mut parts, body) = response.into_parts();
	parts
		.headers
		.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));

	match answer {
		| Some(Answer::Piece { start, end, total }) => {
			parts.status = StatusCode::PARTIAL_CONTENT;
			parts
				.headers
				.insert(CONTENT_RANGE, header(&format!("bytes {start}-{end}/{total}")));
			parts
				.headers
				.insert(CONTENT_LENGTH, header(&(end - start + 1).to_string()));
			Response::from_parts(parts, body)
		},
		| Some(Answer::Unsatisfiable { total }) => {
			parts.status = StatusCode::RANGE_NOT_SATISFIABLE;
			parts
				.headers
				.insert(CONTENT_RANGE, header(&format!("bytes */{total}")));
			parts
				.headers
				.insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
			parts.headers.remove(CONTENT_DISPOSITION);
			Response::from_parts(parts, Body::empty())
		},
		| Some(Answer::Whole { total, body }) => {
			parts
				.headers
				.insert(CONTENT_LENGTH, header(&total.to_string()));
			Response::from_parts(parts, Body::from_stream(body))
		},
		| None => Response::from_parts(parts, body),
	}
}

fn header(value: &str) -> HeaderValue {
	HeaderValue::from_str(value).expect("digits, spaces and dashes are a valid header")
}
