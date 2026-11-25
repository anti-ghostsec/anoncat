use axum::{Json, extract::State, http::HeaderMap};
use serde_json::{Value, json};
use tuwunel_core::{Result, version::version};

/// # `GET /_synapse/admin/v1/server_version`
///
/// Reports the running server version, to a server admin only. Synapse
/// answers anyone; here the software and its version aren't published (the
/// other version endpoints answer empty), and this route is also served on
/// the public listener when no panel address is set.
pub(crate) async fn admin_server_version_route(
	State(services): State<crate::State>,
	headers: HeaderMap,
) -> Result<Json<Value>> {
	crate::anoncat::require_admin_token(&services, &headers).await?;

	Ok(Json(json!({ "server_version": version() })))
}
