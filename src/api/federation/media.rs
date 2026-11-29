use axum::extract::State;
use ruma::{
	Mxc,
	api::federation::authenticated_media::{
		Content, ContentMetadata, FileOrLocation, get_content, get_content_thumbnail,
	},
};
use tuwunel_core::{Result, utils::content_disposition::make_content_disposition};
use tuwunel_service::media::{Animate, Dim, Media};

use crate::{ClientIp, Ruma};

/// # `GET /_matrix/federation/v1/media/download/{mediaId}`
///
/// Load media from our server. Media swapped for the stand-in answers with
/// the stand-in picture.
#[tracing::instrument(
	name = "media_get",
	level = "debug",
	skip_all,

)]
pub(crate) async fn get_content_route(
	State(services): State<crate::State>,
	ClientIp(_client): ClientIp,
	body: Ruma<get_content::v1::Request>,
) -> Result<get_content::v1::Response> {
	let mxc = Mxc {
		server_name: services.globals.server_name(),
		media_id: &body.media_id,
	};

	let Media {
		content,
		content_type,
		content_disposition,
	} = match services.media.swapped_for_federation(&mxc) {
		| Some(stand_in) => stand_in,
		// A big file is left out here and streamed from storage as the
		// answer goes out (see the router's range layer).
		| None => match services.media.get_piece(&mxc).await {
			| Some(piece) => piece,
			| None => services.media.get(&mxc, None).await?,
		},
	};

	let content_disposition =
		make_content_disposition(content_disposition.as_ref(), content_type.as_deref(), None);

	let content = Content {
		file: content,
		content_type: content_type.map(Into::into),
		content_disposition: Some(content_disposition),
	};

	Ok(get_content::v1::Response {
		content: FileOrLocation::File(content),
		metadata: ContentMetadata::new(),
	})
}

/// # `GET /_matrix/federation/v1/media/thumbnail/{mediaId}`
///
/// Load media thumbnail from our server.
#[tracing::instrument(
	name = "media_thumbnail_get",
	level = "debug",
	skip_all,

)]
pub(crate) async fn get_content_thumbnail_route(
	State(services): State<crate::State>,
	ClientIp(_client): ClientIp,
	body: Ruma<get_content_thumbnail::v1::Request>,
) -> Result<get_content_thumbnail::v1::Response> {
	let dim = Dim::from_ruma(body.width, body.height, body.method.clone())?;
	let animate = Animate::from(body.animated);
	let mxc = Mxc {
		server_name: services.globals.server_name(),
		media_id: &body.media_id,
	};

	let Media {
		content,
		content_type,
		content_disposition,
	} = match services.media.swapped_for_federation(&mxc) {
		| Some(stand_in) => stand_in,
		| None =>
			services
				.media
				.get_thumbnail(&mxc, &dim, animate, None)
				.await?,
	};

	let content_disposition =
		make_content_disposition(content_disposition.as_ref(), content_type.as_deref(), None);

	let content = Content {
		file: content,
		content_type: content_type.map(Into::into),
		content_disposition: Some(content_disposition),
	};

	Ok(get_content_thumbnail::v1::Response {
		content: FileOrLocation::File(content),
		metadata: ContentMetadata::new(),
	})
}
