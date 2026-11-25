//! `POST /_anoncat/admin/v1/users/states`: the state of many accounts here
//! in one request, for the panel's Users page, which would otherwise ask
//! once per person (slow over Tor). Body: `{"localparts": [...]}`, at most
//! [`MAX`]; answer: `{"states": {"<localpart>": {...} | null}}`, null when
//! there's no such account.

use std::collections::BTreeMap;

use axum::{Json, body::Bytes, extract::State, http::HeaderMap};
use futures::future::join_all;
use ruma::UserId;
use serde::{Deserialize, Serialize};
use tuwunel_core::{Err, Result};

const MAX: usize = 500;

#[derive(Deserialize)]
struct Request {
	localparts: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct AccountState {
	deactivated: bool,
	locked: bool,
	suspended: bool,
}

#[derive(Serialize)]
pub(crate) struct Response {
	states: BTreeMap<String, Option<AccountState>>,
}

pub(crate) async fn states_route(
	State(services): State<crate::State>,
	headers: HeaderMap,
	body: Bytes,
) -> Result<Json<Response>> {
	super::require_admin_token(&services, &headers).await?;
	let Ok(request) = serde_json::from_slice::<Request>(&body) else {
		return Err!(Request(BadJson("Expected {{\"localparts\": [...]}}.")));
	};
	if request.localparts.len() > MAX {
		return Err!(Request(InvalidParam("Too many at once.")));
	}

	let server = services.globals.server_name();
	let states = join_all(request.localparts.into_iter().map(|localpart| {
		let services = &services;
		async move {
			let Ok(user_id) = UserId::parse(format!("@{localpart}:{server}")) else {
				return (localpart, None);
			};
			if !services.users.exists(&user_id).await {
				return (localpart, None);
			}
			let deactivated = services
				.users
				.is_deactivated(&user_id)
				.await
				.unwrap_or(false);
			let state = AccountState {
				deactivated,
				locked: services.users.is_locked(&user_id).await,
				suspended: services.users.is_suspended(&user_id).await,
			};
			(localpart, Some(state))
		}
	}))
	.await;

	Ok(Json(Response { states: states.into_iter().collect() }))
}
