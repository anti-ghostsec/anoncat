use axum::{
	Router,
	routing::{any, delete, get, post, put},
};
use tuwunel_api::router::RouterExt;
use tuwunel_core::Server;

use crate::{self as admin, State, mas_active};

/// Builds the administrator endpoint routes.
///
/// The authentication mode selects the available user and device routes.
pub fn build(server: &Server) -> Router<State> {
	use admin::anoncat::{self as a, moderation as m};

	let mas_active = mas_active(&server.config);
	let router = Router::new();
	let router = register_synapse_admin_users_routes(router, mas_active);
	let router = register_synapse_admin_devices_routes(router, mas_active);
	let router = register_synapse_admin_rooms_routes(router);
	let router = register_synapse_admin_media_routes(router);
	let router = register_synapse_admin_federation_routes(router);
	let router = register_synapse_admin_misc_routes(router);

	router
		.route("/_anoncat/admin/v1/command", post(admin::anoncat::anoncat_command_route))
		.route("/_anoncat/admin/v1/status", get(admin::anoncat::anoncat_status_route))
		.route("/_anoncat/admin/v1/notices", get(admin::anoncat::anoncat_notices_route))
		.route("/_anoncat/admin/v1/announce", get(a::announce::recipients_route).merge(post(a::announce::announce_route)))
		.route("/_anoncat/admin/v1/welcome", get(a::welcome::get_route).merge(put(a::welcome::put_route)))
		.route("/_anoncat/twin/v1/users/{localpart}", put(a::twin::put_user_route))
		.route("/_anoncat/twin/v1/users/{localpart}/join", post(a::twin::join_route))
		.route("/_anoncat/twin/v1/panel-token", post(a::twin::panel_token_route))
		.route("/_anoncat/twin/v1/moderation", get(a::twin::moderation_state_route).merge(put(a::twin::moderation_route)))
		.route("/_anoncat/admin/v1/twin/{*rest}", any(a::twin::forward_route))
		.route("/_anoncat/admin/v1/moderation/settings", get(m::get_settings_route).merge(put(m::put_settings_route)))
		.route("/_anoncat/admin/v1/moderation/test", post(m::test_route))
		.route("/_anoncat/admin/v1/moderation/models", get(m::models_route))
		.route("/_anoncat/admin/v1/moderation/reports", get(m::reports_route))
		.route("/_anoncat/admin/v1/moderation/reports/{id}", post(m::act_route))
		.route("/_anoncat/admin/v1/moderation/media/{server}/{media_id}", get(m::media_route))
		.route("/_anoncat/admin/v1/moderation/media/{server}/{media_id}/play", post(m::play_route))
		.route("/_anoncat/admin/v1/moderation/play/{key}", get(m::play_file_route))
		.route("/_anoncat/admin/v1/moderation/assistant", post(m::assistant_route))
		.route("/_anoncat/admin/v1/moderation/rooms/check", post(m::check_rooms_route))
		.route("/_anoncat/admin/v1/moderation/blocklist", get(m::blocklist_route).merge(post(m::block_route)))
		.route("/_anoncat/admin/v1/moderation/blocklist/{target}", delete(m::unblock_route))
		.route("/_anoncat/admin/v1/media/cached", get(a::cached_media::list_route))
		.route("/_anoncat/admin/v1/media/stand-in", put(a::cached_media::put_stand_in_route).merge(delete(a::cached_media::delete_stand_in_route)))
		.route("/_anoncat/admin/v1/media/stand-in/{name}", get(a::cached_media::stand_in_route))
		.route("/_anoncat/admin/v1/media/cached/purge", post(a::cached_media::purge_route))
		.route("/_anoncat/admin/v1/moderation/notes", post(m::notes_route))
		.route("/_anoncat/admin/v1/moderation/backlog", post(m::backlog_route).merge(get(m::backlog_status_route)))
		.route("/_anoncat/admin/v1/users/states", post(a::user_states::states_route))
		.route("/_anoncat/admin/v1/badfiles", get(a::badfiles::list_route))
		.route("/_anoncat/admin/v1/badfiles/export", get(a::badfiles::export_route))
		.route("/_anoncat/admin/v1/badfiles/import", post(a::badfiles::import_route))
		.route("/_anoncat/admin/v1/badfiles/remove", post(a::badfiles::remove_route))
		.route("/_anoncat/admin/v1/badfiles/scan", post(a::badfiles::scan_route))
		.route("/_anoncat/admin/v1/media/storage", get(a::storage::storage_route))
		.route("/_anoncat/admin/v1/media/storage/reindex", post(a::storage::reindex_route))
		.route("/_anoncat/admin/v1/media/storage/delete", post(a::storage::delete_route))
		.route("/_anoncat/admin/v1/media/item/{server}/{media_id}", get(a::cached_media::item_route).merge(delete(a::cached_media::delete_route)))
		.route("/_anoncat/admin/v1/media/item/{server}/{media_id}/hide", post(a::cached_media::hide_route).merge(delete(a::cached_media::unhide_route)))
		.route("/_anoncat/admin/v1/plugins", get(a::plugins::list_route))
		.route("/_anoncat/admin/v1/plugins/{name}", post(a::plugins::act_route))
		.route("/_anoncat/admin/v1/cleanup", get(a::cleanup::get_route).merge(put(a::cleanup::put_route)))
		.route("/_anoncat/admin/v1/cleanup/run", post(a::cleanup::run_route))
		.route("/_anoncat/admin/v1/backups", get(a::backups::get_route).merge(post(a::backups::run_route)))
		.route("/_anoncat/admin/v1/backups/{id}/verify", post(a::backups::verify_route))
		.route("/_anoncat/admin/v1/logs", get(a::logs::get_route))
		.ruma_route(&admin::is_user_suspended_route)
		.ruma_route(&admin::suspend_user_route)
		.ruma_route(&admin::is_user_locked_route)
		.ruma_route(&admin::lock_user_route)
}

fn register_synapse_admin_users_routes(router: Router<State>, mas_active: bool) -> Router<State> {
	let router = router
		.ruma_route(&admin::users::admin_list_users_v2_route)
		.ruma_route(&admin::users::admin_list_users_v3_route)
		.ruma_route(&admin::users::admin_get_details_route)
		.ruma_route(&admin::users::admin_create_or_modify_route)
		.ruma_route(&admin::users::admin_deactivate_account_route)
		.ruma_route(&admin::users::admin_list_joined_rooms_route)
		.ruma_route(&admin::users::admin_memberships_route)
		.ruma_route(&admin::users::admin_pushers_route)
		.ruma_route(&admin::users::admin_account_data_route)
		.ruma_route(&admin::users::admin_suspend_route)
		.ruma_route(&admin::users::admin_username_available_route)
		.ruma_route(&admin::users::admin_lookup_threepid_route)
		.ruma_route(&admin::users::admin_allow_cross_signing_replacement_route)
		.ruma_route(&admin::users::admin_redact_user_route)
		.ruma_route(&admin::users::admin_redact_status_route)
		// whois is served at the /_synapse admin path and the client-server admin
		// aliases where Synapse also mounts it.
		.route("/_synapse/admin/v1/whois/{user_id}", get(admin::users::admin_whois_route))
		.route("/_matrix/client/v3/admin/whois/{user_id}", get(admin::users::admin_whois_route))
		.route("/_matrix/client/r0/admin/whois/{user_id}", get(admin::users::admin_whois_route))
		.route(
			"/_matrix/client/unstable/admin/whois/{user_id}",
			get(admin::users::admin_whois_route),
		);

	// The Synapse user-provisioning routes MAS owns (register pair, password
	// reset, admin flag) are de-registered under MAS delegation, mirroring
	// Synapse.
	if mas_active {
		router
	} else {
		router
			.ruma_route(&admin::admin_register_nonce_route)
			.ruma_route(&admin::admin_register_route)
			.ruma_route(&admin::users::admin_reset_password_route)
			.ruma_route(&admin::users::admin_is_user_admin_route)
			.ruma_route(&admin::users::admin_login_as_route)
	}
}

fn register_synapse_admin_devices_routes(
	router: Router<State>,
	mas_active: bool,
) -> Router<State> {
	let router = router
		.ruma_route(&admin::devices::admin_list_devices_route)
		.ruma_route(&admin::devices::admin_create_device_route)
		.ruma_route(&admin::devices::admin_get_device_route)
		.ruma_route(&admin::devices::admin_update_device_route)
		.ruma_route(&admin::devices::admin_delete_device_route)
		.ruma_route(&admin::devices::admin_delete_devices_route);

	// Registration-token administration is de-registered under MAS, mirroring
	// Synapse.
	if mas_active {
		router
	} else {
		router
			.ruma_route(&admin::tokens::admin_list_tokens_route)
			.ruma_route(&admin::tokens::admin_create_token_route)
			.ruma_route(&admin::tokens::admin_get_token_route)
			.ruma_route(&admin::tokens::admin_update_token_route)
			.ruma_route(&admin::tokens::admin_delete_token_route)
	}
}

fn register_synapse_admin_rooms_routes(router: Router<State>) -> Router<State> {
	router
		.ruma_route(&admin::rooms::admin_list_rooms_route)
		.ruma_route(&admin::rooms::admin_room_details_route)
		.ruma_route(&admin::rooms::admin_room_members_route)
		.ruma_route(&admin::rooms::admin_join_room_route)
		.ruma_route(&admin::rooms::admin_get_room_block_route)
		.ruma_route(&admin::rooms::admin_set_room_block_route)
		.ruma_route(&admin::rooms::admin_make_room_admin_route)
		.ruma_route(&admin::rooms::admin_delete_room_v1_route)
		.ruma_route(&admin::rooms::admin_delete_room_v2_route)
		.ruma_route(&admin::rooms::admin_delete_status_by_id_route)
		.ruma_route(&admin::rooms::admin_delete_status_by_room_route)
		.ruma_route(&admin::rooms::admin_get_forward_extremities_route)
		.ruma_route(&admin::rooms::admin_delete_forward_extremities_route)
		.ruma_route(&admin::rooms::admin_purge_history_route)
		.ruma_route(&admin::rooms::admin_purge_history_by_event_route)
		.ruma_route(&admin::rooms::admin_purge_history_status_route)
		.ruma_route(&admin::rooms::admin_room_state_route)
		.ruma_route(&admin::rooms::admin_room_messages_route)
		.ruma_route(&admin::rooms::admin_room_context_route)
		.ruma_route(&admin::rooms::admin_room_timestamp_to_event_route)
		.ruma_route(&admin::rooms::admin_room_hierarchy_route)
}

fn register_synapse_admin_media_routes(router: Router<State>) -> Router<State> {
	router
		.ruma_route(&admin::media::admin_query_media_route)
		.ruma_route(&admin::media::admin_delete_media_route)
		.ruma_route(&admin::media::admin_list_user_media_route)
		.ruma_route(&admin::media::admin_list_room_media_route)
		.ruma_route(&admin::media::admin_delete_user_media_route)
		.ruma_route(&admin::media::admin_purge_media_cache_route)
		.ruma_route(&admin::media::admin_user_media_statistics_route)
		.route(
			"/_synapse/admin/v1/media/delete",
			post(admin::media::admin_delete_media_by_date_size_route),
		)
		// Synapse's deprecated per-server alias for the same date/size purge.
		.route(
			"/_synapse/admin/v1/media/{server_name}/delete",
			post(admin::media::admin_delete_media_by_date_size_route),
		)
}

fn register_synapse_admin_federation_routes(router: Router<State>) -> Router<State> {
	router
		.ruma_route(&admin::federation::admin_list_destinations_route)
		.ruma_route(&admin::federation::admin_destination_details_route)
		.ruma_route(&admin::federation::admin_destination_rooms_route)
		.ruma_route(&admin::federation::admin_reset_connection_route)
}

fn register_synapse_admin_misc_routes(router: Router<State>) -> Router<State> {
	router
		.route("/_synapse/admin/v1/server_version", get(admin::misc::admin_server_version_route))
		.ruma_route(&admin::misc::admin_fetch_event_route)
		.ruma_route(&admin::misc::admin_scheduled_tasks_route)
		.ruma_route(&admin::misc::admin_send_server_notice_route)
		.ruma_route(&admin::misc::admin_send_server_notice_txn_route)
}
