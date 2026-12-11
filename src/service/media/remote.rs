use std::{fmt::Debug, time::Duration};

use http::header::{CONTENT_DISPOSITION, CONTENT_TYPE, HeaderValue};
use ruma::{
	Mxc, ServerName,
	api::{
		OutgoingRequest,
		client::media,
		error::ErrorKind::{NotFound, Unrecognized},
		federation,
		federation::authenticated_media::{Content, FileOrLocation},
	},
	http_headers::ContentDisposition,
};
use tuwunel_core::{
	Err, Error, Result, debug_warn, err, implement,
	utils::{content_disposition::make_content_disposition, memory_budget},
};
use url::Url;

use super::{
	Animate, Dim, Fetched, Media,
	arrive::{Arrived, Streamed},
	preview::Agent,
	thumbnail::sequence,
};
use crate::{
	client::read_response_capped,
	moderation::Arrival,
	federation::{
		MediaResponse,
		scheme::{FedAuth, FedPath},
	},
};

/// Which client fetches a media location, and as whom.
///
/// The client and the agent are not independent, so they travel together:
/// only preview media carries a configured agent, and only the extern client
/// serves federation and remote-media downloads.
pub(super) enum Fetch {
	Extern,
	Preview(Agent),
}

/// Fetches a thumbnail at this dimension from the origin server.
///
/// The authenticated endpoint is asked first, falling back to the legacy one
/// only where the peer answers no such media and this server is configured to
/// ask. What the walk filing the answer settled travels back with it, so a
/// caller deciding whether the picture may be served reads no bytes again.
#[implement(super::Service)]
#[tracing::instrument(level = "debug", skip(self))]
pub async fn fetch_remote_thumbnail(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	timeout_ms: Duration,
	dim: &Dim,
	animate: Animate,
) -> Result<Fetched> {
	self.check_fetch_authorized(mxc)?;

	memory_budget::hold(self.fetch_reservation(mxc), async {
		let result = self
			.fetch_thumbnail_authenticated(mxc, server, timeout_ms, dim, animate)
			.await;

		if let Err(Error::Request(NotFound, ..)) = &result
			&& self.services.server.config.request_legacy_media
		{
			return self
				.fetch_thumbnail_unauthenticated(mxc, server, timeout_ms, dim, animate)
				.await;
		}

		result
	})
	.await
}

/// Fetches the original file from the origin server.
///
/// The authenticated endpoint is asked first, falling back to the legacy one
/// only where the peer answers no such media and this server is configured to
/// ask. What the walk filing the answer settled travels back with it, so a
/// caller deciding whether the picture may be served reads no bytes again.
#[implement(super::Service)]
#[tracing::instrument(level = "debug", skip(self))]
pub async fn fetch_remote_content(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	timeout_ms: Duration,
) -> Result<Fetched> {
	self.check_fetch_authorized(mxc)?;

	memory_budget::hold(self.fetch_reservation(mxc), async {
		let result = self
			.fetch_content_authenticated(mxc, server, timeout_ms)
			.await;

		if let Err(Error::Request(NotFound, ..)) = &result
			&& self.services.server.config.request_legacy_media
		{
			return self
				.fetch_content_unauthenticated(mxc, server, timeout_ms)
				.await;
		}

		result
	})
	.await
}

/// Room in the budget for big files, for a file from the server `mxc` names:
/// each other server gets one file of the biggest size at a time.
#[implement(super::Service)]
fn fetch_reservation(&self, mxc: &Mxc<'_>) -> memory_budget::Reservation {
	self.services
		.server
		.big_bodies
		.reserve(&format!("server {}", mxc.server_name))
}

#[implement(super::Service)]
async fn fetch_thumbnail_authenticated(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	timeout_ms: Duration,
	dim: &Dim,
	animate: Animate,
) -> Result<Fetched> {
	use federation::authenticated_media::get_content_thumbnail::v1::{Request, Response};

	let request = Request {
		media_id: mxc.media_id.into(),
		method: dim.method.clone().into(),
		width: dim.width.into(),
		height: dim.height.into(),
		animated: animate.into(),
		timeout_ms,
	};

	let Response { content, .. } = self
		.federation_request(mxc, server, request)
		.await?;

	match content {
		| FileOrLocation::File(content) =>
			self.handle_thumbnail_file(mxc, dim, content)
				.await,
		| FileOrLocation::Location(location) => self.handle_location(mxc, &location).await,
	}
}

#[implement(super::Service)]
async fn fetch_content_authenticated(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	timeout_ms: Duration,
) -> Result<Fetched> {
	use federation::authenticated_media::get_content::v1::{Request, Response};

	let request = Request {
		media_id: mxc.media_id.into(),
		timeout_ms,
	};

	let content = match self
		.federation_media_request(mxc, server, request)
		.await?
	{
		| MediaResponse::Decoded(Response { content, .. }) => content,
		| MediaResponse::Streaming(response) => {
			let limit = self.fetch_limit();
			return match self.arrive_multipart(response, limit).await? {
				| Streamed::File(arrived) => self.store_arrived(mxc, arrived).await,
				| Streamed::Location(location) => self.handle_location(mxc, &location).await,
			};
		},
	};

	match content {
		| FileOrLocation::File(content) => self.handle_content_file(mxc, content).await,
		| FileOrLocation::Location(location) => self.handle_location(mxc, &location).await,
	}
}

#[expect(deprecated)]
#[implement(super::Service)]
async fn fetch_thumbnail_unauthenticated(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	timeout_ms: Duration,
	dim: &Dim,
	animate: Animate,
) -> Result<Fetched> {
	use media::get_content_thumbnail::v3::{Request, Response};

	let request = Request {
		allow_remote: true,
		allow_redirect: false,
		animated: animate.into(),
		method: dim.method.clone().into(),
		width: dim.width.into(),
		height: dim.height.into(),
		server_name: mxc.server_name.into(),
		media_id: mxc.media_id.into(),
		timeout_ms,
	};

	let Response {
		file, content_type, content_disposition, ..
	} = self
		.federation_request(mxc, server, request)
		.await?;

	let content = Content { file, content_type, content_disposition };

	self.handle_thumbnail_file(mxc, dim, content)
		.await
}

#[expect(deprecated)]
#[implement(super::Service)]
async fn fetch_content_unauthenticated(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	timeout_ms: Duration,
) -> Result<Fetched> {
	use media::get_content::v3::{Request, Response};

	let request = Request {
		allow_remote: true,
		allow_redirect: false,
		server_name: mxc.server_name.into(),
		media_id: mxc.media_id.into(),
		timeout_ms,
	};

	let Response {
		file, content_type, content_disposition, ..
	} = match self
		.federation_media_request(mxc, server, request)
		.await?
	{
		| MediaResponse::Decoded(response) => response,
		| MediaResponse::Streaming(response) => {
			let arrived = self
				.arrive_plain(response, self.fetch_limit())
				.await?;
			return self.store_arrived(mxc, arrived).await;
		},
	};

	let content = Content { file, content_type, content_disposition };

	self.handle_content_file(mxc, content).await
}

#[implement(super::Service)]
async fn handle_thumbnail_file(
	&self,
	mxc: &Mxc<'_>,
	dim: &Dim,
	content: Content,
) -> Result<Fetched> {
	if let Some(fetched) = self.refuse_known_bad(mxc, &content.file).await {
		return Ok(fetched);
	}

	let content_disposition = make_content_disposition(
		content.content_disposition.as_ref(),
		content.content_type.as_deref(),
		None,
	);

	let walk = sequence(&content.file);
	let content_type = walk.stored_type(content.content_type.as_deref());

	self.upload_thumbnail(mxc, Some(&content_disposition), content_type, dim, &content.file)
		.await?;

	let animates = Some(walk.animates());
	let media = fetched_media(content, content_disposition);

	Ok(Fetched { media, animates, on_disk: false, disk_len: 0 })
}

#[implement(super::Service)]
async fn handle_content_file(&self, mxc: &Mxc<'_>, content: Content) -> Result<Fetched> {
	if let Some(fetched) = self.refuse_known_bad(mxc, &content.file).await {
		return Ok(fetched);
	}

	let content_disposition = make_content_disposition(
		content.content_disposition.as_ref(),
		content.content_type.as_deref(),
		None,
	);

	let animates = self
		.create(
			mxc,
			None,
			Some(&content_disposition),
			content.content_type.as_deref(),
			&content.file,
		)
		.await
		.map(Some)?;

	self.services.moderation.notify_fetched(
		&mxc.to_string(),
		content.content_type.as_deref(),
		content.file.len(),
	);

	let media = fetched_media(content, content_disposition);

	Ok(Fetched { media, animates, on_disk: false, disk_len: 0 })
}

#[implement(super::Service)]
async fn handle_location(&self, mxc: &Mxc<'_>, location: &str) -> Result<Fetched> {
	let limit = self.services.server.config.media_fetch_limit();

	let media = self
		.location_request(Fetch::Extern, location, limit)
		.await
		.map_err(|error| {
			err!(Request(NotFound(
				debug_warn!(%mxc, ?location, ?error, "Fetching media from location failed")
			)))
		})?;

	// nothing files a redirected object, so no walk of it has happened and the
	// one caller that asks pays for its own
	Ok(Fetched { media, animates: None, on_disk: false, disk_len: 0 })
}

/// Assembles what a peer answered into media under the disposition it was
/// filed with.
///
/// The type reported is the one the peer declared, where the row it was filed
/// under carries whatever its own container named instead.
fn fetched_media(content: Content, content_disposition: ContentDisposition) -> Media {
	Media {
		content: content.file,
		content_type: content.content_type.map(Into::into),
		content_disposition: Some(content_disposition),
	}
}

#[implement(super::Service)]
pub(super) async fn location_request(
	&self,
	fetch: Fetch,
	location: &str,
	limit: usize,
) -> Result<Media> {
	let url = Url::parse(location)
		.map_err(|e| err!(Request(Unknown("Invalid media location URL: {e}"))))?;

	self.check_url_host(&url)?;

	let request = match fetch {
		| Fetch::Extern => self
			.services
			.client
			.extern_media
			.get(url.as_str()),
		| Fetch::Preview(agent) => {
			let request = self.services.client.url_preview.get(url.as_str());

			self.preview_headers(request, &url, agent)
		},
	};

	let response = request.send().await?;

	// a missing peer address cannot be screened, so fail closed
	let Some(remote_addr) = response.remote_addr() else {
		return Err!(Request(Forbidden("Media response has no peer address")));
	};

	if !self
		.services
		.client
		.valid_cidr_range_remote_addr(response.url(), remote_addr)
	{
		return Err!(Request(Forbidden("Requesting from this address is forbidden")));
	}

	// an upstream error document must not be relayed as media
	if !response.status().is_success() {
		return Err!(Request(NotFound(debug_warn!(
			status = ?response.status(),
			%url,
			"Fetching media from location failed"
		))));
	}

	let content_type = response
		.headers()
		.get(CONTENT_TYPE)
		.map(HeaderValue::to_str)
		.and_then(Result::ok)
		.map(str::to_owned);

	let content_disposition = response
		.headers()
		.get(CONTENT_DISPOSITION)
		.map(HeaderValue::as_bytes)
		.map(TryFrom::try_from)
		.and_then(Result::ok);

	let content = read_response_capped(response, limit).await?;

	Ok(Media {
		content: content.to_vec(),
		content_type: content_type.clone(),
		content_disposition: Some(make_content_disposition(
			content_disposition.as_ref(),
			content_type.as_deref(),
			None,
		)),
	})
}

#[implement(super::Service)]
async fn federation_request<Request>(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	request: Request,
) -> Result<Request::IncomingResponse>
where
	Request: OutgoingRequest + Send + Debug,
	Request::Authentication: FedAuth,
	Request::PathBuilder: FedPath,
{
	// query-depth firewall
	let fetch = Box::pin(
		self.services
			.federation
			.execute(server.unwrap_or(mxc.server_name), request),
	);

	fetch
		.await
		.map_err(|error| handle_federation_error(mxc, server, error))
}

/// A file download from the origin server: small files decoded, big ones
/// handed back unread to be written to disk (see [`super::arrive`]).
#[implement(super::Service)]
async fn federation_media_request<Request>(
	&self,
	mxc: &Mxc<'_>,
	server: Option<&ServerName>,
	request: Request,
) -> Result<MediaResponse<Request::IncomingResponse>>
where
	Request: OutgoingRequest + Send + Debug,
	Request::Authentication: FedAuth,
	Request::PathBuilder: FedPath,
{
	let in_memory = u64::try_from(self.spool_over()).unwrap_or(u64::MAX);

	// query-depth firewall
	let fetch = Box::pin(self.services.federation.execute_media(
		server.unwrap_or(mxc.server_name),
		request,
		in_memory,
	));

	fetch
		.await
		.map_err(|error| handle_federation_error(mxc, server, error))
}

#[implement(super::Service)]
fn fetch_limit(&self) -> u64 {
	u64::try_from(self.services.server.config.media_fetch_limit()).unwrap_or(u64::MAX)
}

/// Stores a big file that arrived on disk, streamed to the providers. It is
/// too big for the video worker, so like a big upload it is stored as it is,
/// checked against known bad files by its SHA-256, and served from storage
/// (see [`super::range`]) rather than from memory.
#[implement(super::Service)]
async fn store_arrived(&self, mxc: &Mxc<'_>, arrived: Arrived) -> Result<Fetched> {
	let Arrived { file, content_type, content_disposition } = arrived;

	if let Some(why) = self.services.moderation.known_bad_hash(file.sha256) {
		return Ok(self.refuse_bad(mxc, &why).await);
	}

	let content_disposition =
		make_content_disposition(content_disposition.as_ref(), content_type.as_deref(), None);

	self.create_spooled(mxc, None, Some(&content_disposition), content_type.as_deref(), &file)
		.await?;

	self.services.moderation.notify_fetched(
		&mxc.to_string(),
		content_type.as_deref(),
		usize::try_from(file.len).unwrap_or(usize::MAX),
	);

	let media = Media {
		content: Vec::new(),
		content_type,
		content_disposition: Some(content_disposition),
	};

	Ok(Fetched { media, animates: None, on_disk: true, disk_len: file.len })
}

// Handles and adjusts the error for the caller to determine if they should
// request the fallback endpoint or give up.
fn handle_federation_error(mxc: &Mxc<'_>, server: Option<&ServerName>, error: Error) -> Error {
	let fallback =
		|| err!(Request(NotFound(debug_error!(%mxc, ?server, ?error, "Remote media not found"))));

	// Matrix server responses for fallback always taken.
	if error.kind() == NotFound || error.kind() == Unrecognized {
		return fallback();
	}

	// If we get these from any middleware we'll try the other endpoint rather than
	// giving up too early.
	if error.status_code().is_redirection()
		|| error.status_code().is_client_error()
		|| error.status_code().is_server_error()
	{
		return fallback();
	}

	// Reached for 5xx errors. This is where we don't fallback given the likelihood
	// the other endpoint will also be a 5xx and we're wasting time.
	error
}

/// Fetches a thumbnail from the origin server over the legacy media API.
///
/// The dimension the origin is asked for is the dimension its answer is filed
/// under, and every later lookup normalizes before it seeks, so the two have
/// to agree or nothing cached on one request is found on the next. A request
/// too large for any thumbnail size normalizes to the original file, which is
/// fetched rather than asked for at a dimension that is not a size.
#[implement(super::Service)]
pub async fn fetch_remote_thumbnail_legacy(
	&self,
	mxc: &Mxc<'_>,
	timeout_ms: Duration,
	dim: &Dim,
	animate: Animate,
) -> Result<Media> {
	self.check_legacy_freeze()?;
	self.check_fetch_authorized(mxc)?;

	let dim = dim.normalized();

	memory_budget::hold(self.fetch_reservation(mxc), async {
		// both helpers cache what they fetch, so a picture the request forbids
		// is kept beside the still derived from it rather than shadowed by it
		let fetched = match dim.is_original() {
			| true =>
				self.fetch_content_unauthenticated(mxc, None, timeout_ms)
					.await?,
			| false =>
				self.fetch_thumbnail_unauthenticated(mxc, None, timeout_ms, &dim, animate)
					.await?,
		};

		if fetched.on_disk {
			return Err!(Request(NotFound("No thumbnail for a file this big.")));
		}

		if animate.accepts_fetched(&fetched) {
			return Ok(fetched.media);
		}

		self.store_still(mxc, &dim, fetched.media).await
	})
	.await
}

#[implement(super::Service)]
pub async fn fetch_remote_content_legacy(
	&self,
	mxc: &Mxc<'_>,
	timeout_ms: Duration,
) -> Result<media::get_content::v3::Response, Error> {
	self.check_legacy_freeze()?;
	self.check_fetch_authorized(mxc)?;
	memory_budget::hold(
		self.fetch_reservation(mxc),
		self.fetch_content_legacy_held(mxc, timeout_ms),
	)
	.await
}

#[implement(super::Service)]
#[expect(deprecated)]
async fn fetch_content_legacy_held(
	&self,
	mxc: &Mxc<'_>,
	timeout_ms: Duration,
) -> Result<media::get_content::v3::Response, Error> {
	let response = self
		.services
		.federation
		.execute(mxc.server_name, media::get_content::v3::Request {
			allow_remote: true,
			server_name: mxc.server_name.into(),
			media_id: mxc.media_id.into(),
			timeout_ms,
			allow_redirect: false,
		})
		.await?;

	let content_disposition = make_content_disposition(
		response.content_disposition.as_ref(),
		response.content_type.as_deref(),
		None,
	);

	let mxc_text = mxc.to_string();
	let server = mxc.server_name.to_string();
	let at = Arrival {
		mxc: &mxc_text,
		from: &server,
		origin: "Fetched from another server",
	};
	if let Some(why) = self.services.moderation.known_bad(&response.file, Some(at)).await {
		self.services
			.moderation
			.bad_file_found(&mxc.to_string(), &why, "Fetched from another server")
			.await;
		return Err!(Request(NotFound("Media not found.")));
	}

	self.create(
		mxc,
		None,
		Some(&content_disposition),
		response.content_type.as_deref(),
		&response.file,
	)
	.await?;

	self.services.moderation.notify_fetched(
		&mxc.to_string(),
		response.content_type.as_deref(),
		response.file.len(),
	);

	Ok(response)
}

#[implement(super::Service)]
fn check_fetch_authorized(&self, mxc: &Mxc<'_>) -> Result {
	self.check_hidden(mxc)?;

	if self
		.services
		.server
		.config
		.prevent_media_downloads_from
		.is_match(mxc.server_name.host())
		|| self
			.services
			.server
			.config
			.is_forbidden_remote_server_name(mxc.server_name)
		|| self
			.services
			.moderation
			.server_blocked(mxc.server_name)
		|| self
			.services
			.moderation
			.media_server_blocked(mxc.server_name)
	{
		// we'll lie to the client and say the blocked server's media was not found and
		// log. the client has no way of telling anyways so this is a security bonus.
		debug_warn!(%mxc, "Received request for media on blocklisted server");
		return Err!(Request(NotFound("Media not found.")));
	}

	Ok(())
}

#[implement(super::Service)]
fn check_legacy_freeze(&self) -> Result {
	self.services
		.server
		.config
		.freeze_legacy_media
		.then_some(())
		.ok_or(err!(Request(NotFound("Remote media is frozen."))))
}

/// A file from another server on the known bad files list is never kept:
/// it's swapped for the stand-in, reported, and the stand-in answers in its
/// place.
#[implement(super::Service)]
async fn refuse_known_bad(&self, mxc: &Mxc<'_>, file: &[u8]) -> Option<Fetched> {
	let mxc_text = mxc.to_string();
	let server = mxc.server_name.to_string();
	let at = Arrival {
		mxc: &mxc_text,
		from: &server,
		origin: "Fetched from another server",
	};
	let why = self.services.moderation.known_bad(file, Some(at)).await?;
	Some(self.refuse_bad(mxc, &why).await)
}

/// A stand-in for a known bad file, which is reported and not stored.
#[implement(super::Service)]
async fn refuse_bad(&self, mxc: &Mxc<'_>, why: &str) -> Fetched {
	self.services
		.moderation
		.bad_file_found(&mxc.to_string(), why, "Fetched from another server")
		.await;

	let choice = self
		.services
		.moderation
		.stand_in_image()
		.unwrap_or_else(|| "orange".into());

	Fetched {
		media: self.stand_in_picture(&choice),
		animates: Some(false),
		on_disk: false,
		disk_len: 0,
	}
}
