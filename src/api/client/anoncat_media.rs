//! `POST /_anoncat/client/v1/media/delete`: deletes one of the caller's own
//! uploads, for good, wherever it was posted or forwarded.
//!
//! When someone deletes their own message the server deletes the files it
//! carried by itself, but only when it can read the message. In encrypted
//! rooms it can't see which file a message carries, so the app, which can,
//! asks here after deleting the message.
//!
//! A plain axum handler: ruma's request macros can't read this crate's
//! manifest, so the access token is checked here directly.

use axum::{
	Json,
	extract::State,
	http::{HeaderMap, header::AUTHORIZATION},
};
use serde::{Deserialize, Serialize};
use tuwunel_core::{Err, Error, Result, utils::time::timepoint_has_passed};

#[derive(Deserialize)]
pub(crate) struct DeleteRequest {
	/// The file's mxc:// link.
	mxc: String,
}

#[derive(Serialize)]
pub(crate) struct DeleteResponse {
	/// False when there was nothing left to delete.
	deleted: bool,
}

pub(crate) async fn anoncat_delete_own_media(
	State(services): State<crate::State>,
	headers: HeaderMap,
	Json(body): Json<DeleteRequest>,
) -> Result<Json<DeleteResponse>> {
	let Some(token) = headers
		.get(AUTHORIZATION)
		.and_then(|value| value.to_str().ok())
		.and_then(|value| value.strip_prefix("Bearer "))
	else {
		return Err!(Request(MissingToken("Missing access token.")));
	};

	let Ok((user_id, _device, expires)) = services.users.find_from_token(token.trim()).await
	else {
		return Err(Error::unknown_token(false, "Unknown access token."));
	};

	if expires.is_some_and(timepoint_has_passed) {
		return Err(Error::unknown_token(true, "Access token has expired."));
	}

	services.users.locked_check(&user_id).await?;

	let deleted = services
		.moderation
		.delete_own_media(&user_id, body.mxc.trim())
		.await?;

	Ok(Json(DeleteResponse { deleted }))
}
