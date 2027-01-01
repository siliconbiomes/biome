use crate::auth::{
    build_google_authorize_url, exchange_google_code, mint_google_oauth_state, mint_jwt,
    mint_provider_oauth_state, verify_google_id_token, verify_google_oauth_state,
    verify_provider_oauth_state, ApiError, AuthUser,
};
use crate::config::ServerConfig;
use crate::coordinator::decide_for_team_event;
use crate::hooks::process_event_pipeline;
use crate::models::{
    apply_model_update_request, build_team_models_status_json,
    compute_auto_default_team_model_config, require_provider_api_key, resolve_stored_model_config,
    resolve_team_model_config_pair,
};
use crate::scribe::run_scribe_for_session;
use crate::secrets::{constant_time_eq_bytes, encrypt_team_secret, resolve_team_secret};
use crate::{
    get_json_blob, get_text_blob, index_attachment_embedding, index_event_embedding,
    index_note_embedding, index_session_turn_embedding, index_thread_message_embedding,
    obj_or_empty, poll_single_provider, publish_event_envelope, put_json_bytes_blob, put_text_blob,
    run_team_compaction, trimmed_opt, truncate_chars, AppState,
};
use axum::body::Bytes;
use axum::extract::{Form, Multipart, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use biome_core::{
    sha256_hex, validate_secret_name, AddTeamMemberRequest, AgentSession, AgentSessionWithTurns,
    ApiTokenRecord, AppendSessionTurnRequest, AuthInfoResponse, AuthResponse, CliAuthPollResponse,
    CliAuthSessionRecord, CliAuthStartResponse, CompactionRequest, CoordinatorConfig,
    CoordinatorRuleRecord, BiomeEvent, BiomeEventWithPayload, BiomeRecallItem, BiomeRecallRequest,
    BiomeSearchQuery,
    CreateApiTokenRequest, CreateApiTokenResponse, CreateNoteRequest, CreateTeamInviteRequest,
    CreateTeamRequest, CreateThreadRequest, DaemonEventInput, DevLoginRequest, HookRecord,
    JoinTeamInviteRequest, Note, NoteAttachment, NoteWithContent, PostThreadMessageRequest,
    PresenceHeartbeatRequest, ProviderRecord, PubSubEventEnvelope, RegisterSessionRequest,
    ScribeConfig, SendSessionMessageRequest, SessionSummary, SessionTurn, SessionTurnWithContent,
    SetDefaultTeamRequest, SetNoteKeepRequest, SetPreferredHarnessRequest, SyncSessionTurnRequest, Team, TeamInvite,
    TeamMembership, TeamRole, TeamSecretMetadata, TeamSecretRecord, Thread, ThreadMessage,
    ThreadMessageWithContent, ThreadWithMessages, UpdateCoordinatorConfigRequest,
    UpdateScribeConfigRequest, UpdateTeamModelConfigRequest, UpdateTeamSettingsRequest,
    UpsertTeamSecretRequest, UpsertYamlSpecRequest, User,
};
use biome_dsl::{
    CoordinatorRuleSpec, EventFieldSchema, EventSchemaSpec, HookSpec, ProviderExtract,
    ProviderRule, ProviderSpec,
};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;
type App = State<Arc<AppState>>;
type JsonRes<T = Value> = Result<Json<T>, ApiError>;
type CreatedJson<T = Value> = Result<(StatusCode, Json<T>), ApiError>;

const SETUP_SCRIPT_TEMPLATE: &str = include_str!("../../../scripts/setup.sh");
const EMBEDDED_UI_HTML: &str = include_str!("../assets/ui.html");

pub fn build_router(state: Arc<AppState>) -> Router {
    build_router_with_extension(state, Router::new())
}

pub fn build_router_with_extension(state: Arc<AppState>, extra_routes: Router<Arc<AppState>>) -> Router {
    let cors = if let Ok(origins) = std::env::var("CORS_ALLOWED_ORIGINS") {
        let parsed: Vec<axum::http::HeaderValue> = origins
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if parsed.is_empty() {
            CorsLayer::new()
        } else {
            CorsLayer::new()
                .allow_origin(parsed)
                .allow_methods([axum::http::Method::GET, axum::http::Method::POST, axum::http::Method::PUT, axum::http::Method::DELETE])
                .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        }
    } else {
        CorsLayer::new()
    };
    Router::new()
        .route("/healthz", get(healthz))
        .route("/health", get(healthz))
        .route("/api/v1/health", get(healthz))
        .route("/setup.sh", get(serve_setup_script))
        .route("/install.sh", get(serve_install_script))
        .route("/ui", get(serve_ui))
        .route("/ui/", get(serve_ui))
        .route("/downloads/{artifact}", get(serve_release_binary))
        .route("/auth/info", get(auth_info))
        .route("/auth/cli/start", post(cli_auth_start))
        .route("/auth/cli/poll/{session_id}", get(cli_auth_poll))
        .route("/auth/google/login", get(google_login).post(google_login_confirm))
        .route("/auth/google/callback", get(google_callback))
        .route("/auth/provider/callback", get(provider_oauth_callback))
        .route("/auth/google/id-token", post(google_id_token_login))
        .route("/auth/dev/login", post(dev_login))
        .route("/api/v1/me", get(get_me))
        .route("/api/v1/me/default-team", put(set_my_default_team))
        .route("/api/v1/me/preferred-harness", put(set_my_preferred_harness))
        .route("/api/v1/me/presence", post(record_my_presence))
        .route("/api/v1/tokens", post(create_api_token))
        .route("/api/v1/teams", post(create_team).get(list_my_teams))
        .route("/api/v1/teams/join", post(join_team_by_invite))
        .route("/api/v1/teams/{team_id}", get(get_team))
        .route("/api/v1/teams/{team_id}/invites", post(create_team_invite).get(list_team_invites))
        .route("/api/v1/teams/{team_id}/invites/{code}", delete(revoke_team_invite))
        .route("/api/v1/teams/{team_id}/members", get(list_team_members).post(add_team_member))
        .route("/api/v1/teams/{team_id}/members/{user_id}", delete(remove_team_member))
        .route("/api/v1/teams/{team_id}/notes", post(create_note).get(list_notes))
        .route("/api/v1/teams/{team_id}/notes/{note_id}", get(get_note).delete(delete_note))
        .route("/api/v1/teams/{team_id}/notes/{note_id}/keep", post(set_note_keep))
        .route(
            "/api/v1/teams/{team_id}/notes/{note_id}/attachments",
            post(upload_attachment).layer(axum::extract::DefaultBodyLimit::max(26 * 1024 * 1024)),
        )
        .route("/api/v1/teams/{team_id}/notes/{note_id}/attachments/{attachment_id}", get(download_attachment))
        .route("/api/v1/teams/{team_id}/secrets", post(upsert_team_secret).get(list_team_secrets))
        .route("/api/v1/teams/{team_id}/secrets/{name}", delete(delete_team_secret))
        .route("/api/v1/teams/{team_id}/providers", post(upsert_provider).get(list_providers))
        .route("/api/v1/teams/{team_id}/providers/{slug}", get(get_provider).delete(delete_provider))
        .route("/api/v1/teams/{team_id}/providers/{slug}/events", post(add_provider_event))
        .route("/api/v1/teams/{team_id}/providers/{slug}/test", post(test_provider))
        .route("/api/v1/teams/{team_id}/providers/{slug}/connect", post(connect_provider))
        .route("/api/v1/teams/{team_id}/providers/{slug}/poll", post(trigger_provider_poll))
        .route("/api/v1/teams/{team_id}/providers/{slug}/auth/start", post(start_provider_oauth))
        .route("/api/v1/ingest/webhook/{team_id}/{provider_slug}", post(ingest_provider_webhook))
        .route("/api/v1/teams/{team_id}/events", post(ingest_daemon_events).get(list_events))
        .route("/api/v1/teams/{team_id}/events/{event_id}", get(get_event_with_payload))
        .route("/api/v1/teams/{team_id}/search", get(search_biome_get).post(search_biome_post))
        .route("/api/v1/teams/{team_id}/stream", get(get_team_stream))
        .route("/api/v1/teams/{team_id}/embeddings/purge", post(purge_team_embeddings))
        .route("/api/v1/teams/{team_id}/reindex", post(reindex_team_data))
        .route("/api/v1/teams/{team_id}/compact", post(compact_team_data))
        .route("/api/v1/teams/{team_id}/models", get(get_team_models).put(update_team_models))
        .route("/api/v1/teams/{team_id}/settings", get(get_team_settings).put(update_team_settings))
        .route("/api/v1/sessions/sync", post(sync_session_across_teams))
        .route("/api/v1/sessions/updates", get(get_session_updates))
        .route("/api/v1/sessions/recall", post(recall_session_context))
        .route("/api/v1/teams/{team_id}/sessions", post(register_team_session).get(list_team_sessions))
        .route("/api/v1/teams/{team_id}/sessions/{session_ref}", get(get_team_session))
        .route("/api/v1/teams/{team_id}/sessions/{session_ref}/turns", post(append_team_session_turn))
        .route("/api/v1/teams/{team_id}/sessions/{session_ref}/messages", post(send_message_to_session))
        .route("/api/v1/teams/{team_id}/sessions/{session_ref}/inbox", get(get_session_inbox))
        .route("/api/v1/teams/{team_id}/threads", post(create_team_thread).get(list_team_threads))
        .route("/api/v1/teams/{team_id}/threads/{thread_id}", get(get_team_thread))
        .route("/api/v1/teams/{team_id}/threads/{thread_id}/messages", post(post_thread_message))
        .route("/api/v1/teams/{team_id}/scribe/config", get(get_scribe_config).put(update_scribe_config))
        .route("/api/v1/teams/{team_id}/scribe/summaries", get(list_scribe_summaries))
        .route("/api/v1/teams/{team_id}/sessions/{session_ref}/summary", get(get_session_scribe_summary))
        .route("/api/v1/teams/{team_id}/sessions/{session_ref}/scribe", post(trigger_session_scribe))
        .route("/api/v1/teams/{team_id}/coordinator/config", get(get_coordinator_config).put(update_coordinator_config))
        .route("/api/v1/teams/{team_id}/coordinator/decide", post(decide_coordinator_event))
        .route("/api/v1/teams/{team_id}/coordinator/rules", post(upsert_coordinator_rule).get(list_coordinator_rules))
        .route("/api/v1/teams/{team_id}/coordinator/rules/{slug}", delete(delete_coordinator_rule))
        .route("/api/v1/teams/{team_id}/coordinator/dispatches", get(list_coordinator_dispatches))
        .route("/api/v1/teams/{team_id}/online-members", get(list_team_online_members))
        .route("/api/v1/teams/{team_id}/hooks", post(upsert_hook).get(list_hooks))
        .route("/api/v1/teams/{team_id}/hooks/{slug}", delete(delete_hook))
        .route("/api/v1/teams/{team_id}/hook-executions", get(list_hook_executions))
        .route("/api/v1/pubsub/push", post(pubsub_push_handler))
        .merge(extra_routes)
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

fn sanitize_host_header(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 255 {
        return None;
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')) {
        return None;
    }
    Some(trimmed.to_string())
}

fn typed_response(content_type: &'static str, body: impl IntoResponse) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
    (StatusCode::OK, headers, body).into_response()
}

fn html_response(html: impl Into<String>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert("x-frame-options", "DENY".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'".parse().unwrap(),
    );
    (StatusCode::OK, headers, html.into()).into_response()
}

async fn serve_ui() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert("x-frame-options", "DENY".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'".parse().unwrap(),
    );
    (StatusCode::OK, headers, EMBEDDED_UI_HTML).into_response()
}

fn google_oauth_ready(cfg: &ServerConfig) -> bool {
    trimmed_opt(cfg.google_client_id.as_deref()).is_some()
        && trimmed_opt(cfg.google_client_secret.as_deref()).is_some()
}

fn parse_rfc3339_opt(raw: Option<&str>, err_prefix: &str) -> Result<Option<DateTime<Utc>>, ApiError> {
    biome_core::parse_rfc3339_opt(raw, err_prefix).map_err(ApiError::bad_request)
}

fn resolve_public_base_url_checked(config: &ServerConfig, headers: &HeaderMap) -> Result<String, ApiError> {
    if let Some(url) = trimmed_opt(config.public_base_url.as_deref()) {
        return Ok(url.trim_end_matches('/').to_string());
    }
    if let Ok(url) = std::env::var("PUBLIC_BASE_URL") {
        if !url.trim().is_empty() {
            return Ok(url.trim().trim_end_matches('/').to_string());
        }
    }
    if !config.allow_dev_auth && config.local_data_dir.is_none() {
        return Err(ApiError::internal(
            "PUBLIC_BASE_URL must be configured when ALLOW_DEV_AUTH is disabled",
        ));
    }
    let raw_proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or("http");
    let proto = match raw_proto.split(',').next().unwrap_or("http").trim().to_ascii_lowercase().as_str() {
        "https" => "https",
        _ => "http",
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_host_header)
        .unwrap_or_else(|| "127.0.0.1:8080".to_string());
    Ok(format!("{}://{}", proto, host))
}

fn resolve_public_base_url(config: &ServerConfig, headers: &HeaderMap) -> String {
    resolve_public_base_url_checked(config, headers).unwrap_or_else(|_| "https://localhost".to_string())
}

fn resolve_google_redirect_uri(config: &ServerConfig, headers: &HeaderMap) -> Result<String, ApiError> {
    if let Some(u) = trimmed_opt(config.google_redirect_uri.as_deref()) {
        return Ok(u.to_string());
    }
    Ok(format!("{}/auth/google/callback", resolve_public_base_url_checked(config, headers)?))
}

async fn mint_api_token_record(
    state: &Arc<AppState>, user_id: Uuid, name: String,
) -> Result<(ApiTokenRecord, String), ApiError> {
    let raw_token = format!("bio_{}", generate_random_hex_secret(32));
    let record = ApiTokenRecord {
        id: Uuid::new_v4(),
        user_id,
        name,
        token_hash: sha256_hex(raw_token.as_bytes()),
        created_at: Utc::now(),
        expires_at: None,
    };
    state.metadata.create_api_token(record.clone()).await?;
    Ok((record, raw_token))
}

async fn save_encrypted_secret(
    state: &Arc<AppState>, team_id: Uuid, created_by: Uuid,
    name: String, description: Option<String>, value: &str,
) -> Result<TeamSecretMetadata, ApiError> {
    let encrypted_value = encrypt_team_secret(&state.config.secrets_master_key, team_id, &name, value);
    let now = Utc::now();
    Ok(state
        .metadata
        .upsert_team_secret(TeamSecretRecord {
            id: Uuid::new_v4(),
            team_id,
            name,
            description,
            encrypted_value,
            created_by,
            created_at: now,
            updated_at: now,
        })
        .await?)
}

async fn get_provider_or_404(state: &Arc<AppState>, team_id: Uuid, slug: &str) -> Result<ProviderRecord, ApiError> {
    state
        .metadata
        .get_provider_by_slug(team_id, slug)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("provider `{}` not found for team", slug)))
}

async fn resolve_team_session(state: &Arc<AppState>, team_id: Uuid, session_ref: &str) -> Result<AgentSession, ApiError> {
    if let Ok(uuid) = Uuid::parse_str(session_ref) {
        if let Some(s) = state.metadata.get_agent_session_by_id(team_id, uuid).await? {
            return Ok(s);
        }
    }
    state
        .metadata
        .get_agent_session_by_key(team_id, session_ref)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("agent session `{}` not found in team", session_ref)))
}

async fn resolve_opt_session_id(
    state: &Arc<AppState>, team_id: Uuid, session_ref: Option<&str>,
) -> Result<Option<Uuid>, ApiError> {
    match trimmed_opt(session_ref) {
        Some(r) => Ok(Some(resolve_team_session(state, team_id, r).await?.id)),
        None => Ok(None),
    }
}

async fn load_thread_with_messages(
    state: &Arc<AppState>, team_id: Uuid, thread: Thread,
) -> Result<ThreadWithMessages, ApiError> {
    let msgs = state.metadata.list_thread_messages(team_id, thread.id).await?;
    let mut messages = Vec::with_capacity(msgs.len());
    for message in msgs {
        let content = get_text_blob(state, team_id, &message.content_blob_uri).await?;
        messages.push(ThreadMessageWithContent { message, content });
    }
    Ok(ThreadWithMessages { thread, messages })
}

#[allow(clippy::too_many_arguments)]
async fn emit_team_event(
    state: &Arc<AppState>, team_id: Uuid, source_kind: &str, provider_slug: String,
    event_type: String, external_id: Option<String>, actor: String, title: String,
    summary: String, tags: Vec<String>, metadata: Value, payload: Value,
    occurred_at: DateTime<Utc>, index_embed: bool,
) -> Result<BiomeEvent, ApiError> {
    let payload_bytes = serde_json::to_vec(&payload).map_err(|e| ApiError::internal(e.to_string()))?;
    let event_id = Uuid::new_v4();
    let (blob_uri, sha, size) =
        put_json_bytes_blob(state, team_id, &format!("events/{}.json", event_id), &payload_bytes).await?;
    let now = Utc::now();
    let event = BiomeEvent {
        id: event_id,
        team_id,
        source_kind: source_kind.to_string(),
        provider_slug,
        event_type,
        external_id,
        actor,
        title,
        summary,
        tags,
        payload_blob_uri: blob_uri,
        payload_sha256: sha,
        payload_size_bytes: size,
        metadata,
        occurred_at,
        ingested_at: now,
    };
    state.metadata.create_event(event.clone()).await?;
    if index_embed {
        index_event_embedding(state, &event).await?;
    }
    publish_event_envelope(state, &state.config.pubsub_topic, event.clone(), payload).await?;
    Ok(event)
}

#[derive(Deserialize)]
struct HealthzQuery {
    #[serde(default)]
    nonce: Option<String>,
}

async fn healthz(State(state): App, Query(q): Query<HealthzQuery>) -> impl IntoResponse {
    if state.config.local_data_dir.is_some() {
        if let Some(nonce) = q.nonce.as_deref().map(str::trim) {
            if (16..=64).contains(&nonce.len()) && nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
                let bound_port = state
                    .config
                    .bind_addr
                    .parse::<std::net::SocketAddr>()
                    .ok()
                    .map(|a| a.port())
                    .or_else(|| state.config.bind_addr.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()));
                if let Some(port) = bound_port {
                    let login_secret = biome_core::derive_local_login_secret(&state.config.jwt_secret);
                    let proof = biome_core::derive_local_healthz_proof(&login_secret, port, std::process::id(), nonce);
                    if !proof.is_empty() {
                        return Json(json!({ "status": "ok", "local_proof": proof }));
                    }
                }
            }
        }
    }
    Json(json!({ "status": "ok" }))
}

async fn serve_setup_script(State(state): App, headers: HeaderMap) -> Response {
    let base_url = resolve_public_base_url(&state.config, &headers);
    typed_response(
        "text/x-shellscript; charset=utf-8",
        SETUP_SCRIPT_TEMPLATE.replace("__BIOME_SERVER_URL__", base_url.trim_end_matches('/')),
    )
}

async fn serve_install_script() -> Response {
    typed_response("text/x-shellscript; charset=utf-8", SETUP_SCRIPT_TEMPLATE)
}

async fn serve_release_binary(State(state): App, Path(artifact): Path<String>) -> Result<Response, ApiError> {
    if artifact.is_empty() || artifact.contains('/') || artifact.contains('\\') || artifact.contains("..") {
        return Err(ApiError::bad_request("invalid artifact name"));
    }
    let uri = format!("gs://{}/releases/{}", state.blobs.bucket_name(), artifact);
    Ok(typed_response("application/octet-stream", state.blobs.get_object(&uri).await?))
}

async fn auth_info(State(state): App) -> impl IntoResponse {
    Json(AuthInfoResponse {
        google_oauth_enabled: google_oauth_ready(&state.config),
        dev_auth_enabled: state.config.allow_dev_auth,
    })
}

async fn cli_auth_start(State(state): App, headers: HeaderMap) -> CreatedJson<CliAuthStartResponse> {
    if !google_oauth_ready(&state.config) && !state.config.allow_dev_auth {
        return Err(ApiError::bad_request("Google OAuth is not configured on this server"));
    }
    let session_id = Uuid::new_v4();
    let poll_token = generate_random_hex_secret(32);
    let now = Utc::now();
    let expires_in_seconds = 600;
    state
        .metadata
        .create_cli_auth_session(CliAuthSessionRecord {
            id: session_id,
            poll_token_hash: sha256_hex(poll_token.as_bytes()),
            status: "pending".into(),
            auth_token: None,
            user: None,
            created_at: now,
            expires_at: now + Duration::seconds(expires_in_seconds),
        })
        .await?;
    let login_url = format!("{}/auth/google/login?cli_session={}", resolve_public_base_url_checked(&state.config, &headers)?, session_id);
    let user_code = Some(biome_core::derive_cli_user_code(session_id, &state.config.jwt_secret));
    Ok((StatusCode::CREATED, Json(CliAuthStartResponse { session_id, poll_token, login_url, expires_in_seconds, user_code })))
}

#[derive(Deserialize)]
struct CliAuthPollQuery { poll_token: String }

async fn cli_auth_poll(
    State(state): App, Path(session_id): Path<Uuid>, Query(q): Query<CliAuthPollQuery>,
) -> JsonRes<CliAuthPollResponse> {
    let record = state
        .metadata
        .poll_cli_auth_session(session_id, &sha256_hex(q.poll_token.as_bytes()))
        .await?
        .ok_or_else(|| ApiError::not_found("CLI auth session not found"))?;
    let resp = if record.expires_at <= Utc::now() || record.status == "consumed" {
        CliAuthPollResponse { status: "expired".into(), token: None, user: None }
    } else if record.status == "completed" {
        CliAuthPollResponse { status: "completed".into(), token: record.auth_token, user: record.user }
    } else {
        CliAuthPollResponse { status: "pending".into(), token: None, user: None }
    };
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct GoogleLoginQuery { cli_session: Option<Uuid> }

#[derive(Deserialize)]
struct GoogleCliConfirmForm {
    cli_session: Uuid,
    csrf_token: String,
    user_code: String,
}

const OAUTH_CSRF_COOKIE_NAME: &str = "biome_oauth_csrf";
const OAUTH_CSRF_HOST_COOKIE_NAME: &str = "__Host-biome_oauth_csrf";

fn oauth_cookie_name(secure: bool) -> &'static str {
    if secure { OAUTH_CSRF_HOST_COOKIE_NAME } else { OAUTH_CSRF_COOKIE_NAME }
}

fn is_oauth_cookie_secure(config: &ServerConfig, headers: &HeaderMap) -> bool {
    resolve_google_redirect_uri(config, headers).is_ok_and(|u| u.starts_with("https://"))
        || resolve_public_base_url(config, headers).starts_with("https://")
        || (!config.allow_dev_auth && config.local_data_dir.is_none())
}

fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found: Option<&'a str> = None;
    for raw in headers.get_all(header::COOKIE) {
        let Ok(s) = raw.to_str() else { continue };
        for part in s.split(';') {
            let Some((k, v)) = part.trim().split_once('=') else { continue };
            if k.trim() == name {
                if found.is_some() {
                    return None;
                }
                found = Some(v.trim());
            }
        }
    }
    found
}

fn format_oauth_csrf_cookie(nonce: &str, secure: bool, clear: bool) -> String {
    let name = oauth_cookie_name(secure);
    if secure {
        if clear {
            format!("{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0; Secure", name)
        } else {
            format!("{}={}; HttpOnly; SameSite=Lax; Path=/; Max-Age=600; Secure", name, nonce)
        }
    } else if clear {
        format!("{}=; HttpOnly; SameSite=Lax; Path=/auth/google; Max-Age=0", name)
    } else {
        format!("{}={}; HttpOnly; SameSite=Lax; Path=/auth/google; Max-Age=600", name, nonce)
    }
}

fn redirect_with_oauth_cookie(location: &str, status: StatusCode, cookie: String) -> Result<Response, ApiError> {
    Response::builder()
        .status(status)
        .header(header::LOCATION, location)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::SET_COOKIE, cookie)
        .body(axum::body::Body::empty())
        .map_err(|e| ApiError::internal(format!("failed building redirect response: {}", e)))
}

fn render_cli_confirm_html(cli_session: Uuid, csrf_token: &str) -> String {
    let safe_sid = html_escape(&cli_session.to_string());
    let safe_csrf = html_escape(csrf_token);
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Confirm Biome CLI Sign-In</title></head><body style="margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0b1120;color:#e2e8f0;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif"><div style="max-width:440px;width:90%;padding:32px;border-radius:16px;background:#1e293b;border:1px solid #334155;text-align:center;box-shadow:0 20px 40px rgba(0,0,0,0.4)"><h1 style="margin:0 0 10px;font-size:22px">Confirm Biome CLI Sign-In</h1><p style="margin:0 0 20px;color:#cbd5e1;font-size:14px;line-height:1.5">Enter the 8-character verification code displayed by <code>bio</code> in your terminal before continuing to Google.</p><form method="post" action="/auth/google/login" style="text-align:left"><input type="hidden" name="cli_session" value="{}"/><input type="hidden" name="csrf_token" value="{}"/><label for="user_code" style="display:block;font-size:13px;color:#94a3b8;margin-bottom:6px">Verification code</label><input id="user_code" name="user_code" type="text" required autofocus autocomplete="off" spellcheck="false" placeholder="XXXX-XXXX" maxlength="16" style="width:100%;padding:12px;border-radius:8px;border:1px solid #475569;background:#0f172a;color:#f8fafc;font-family:monospace;font-size:18px;letter-spacing:2px;text-transform:uppercase;text-align:center;box-sizing:border-box"/><button type="submit" style="margin-top:16px;width:100%;padding:12px;border-radius:8px;border:none;background:#38bdf8;color:#0f172a;font-weight:700;font-size:14px;cursor:pointer">Confirm &amp; Continue with Google</button></form></div></body></html>"#,
        safe_sid, safe_csrf
    )
}

async fn google_login(
    State(state): App, headers: HeaderMap, Query(q): Query<GoogleLoginQuery>,
) -> Result<Response, ApiError> {
    let client_id = state.config.google_client_id.as_deref()
        .ok_or_else(|| ApiError::internal("GOOGLE_CLIENT_ID is not configured"))?;
    let secure = is_oauth_cookie_secure(&state.config, &headers);
    let nonce = generate_random_hex_secret(24);
    if let Some(cli_id) = q.cli_session {
        if !state.metadata.is_cli_auth_session_pending(cli_id).await? {
            return Err(ApiError::forbidden("CLI sign-in session is invalid or expired; run `bio auth login` again"));
        }
        let mut resp = html_response(render_cli_confirm_html(cli_id, &nonce));
        let cookie = format_oauth_csrf_cookie(&nonce, secure, false);
        resp.headers_mut().insert(header::SET_COOKIE, cookie.parse().map_err(|_| ApiError::internal("invalid cookie"))?);
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'".parse().unwrap(),
        );
        return Ok(resp);
    }
    let redirect_uri = resolve_google_redirect_uri(&state.config, &headers)?;
    let st = mint_google_oauth_state(&nonce, None, &state.config.jwt_secret)?;
    let url = build_google_authorize_url(client_id, &redirect_uri, &st)?;
    redirect_with_oauth_cookie(&url, StatusCode::TEMPORARY_REDIRECT, format_oauth_csrf_cookie(&nonce, secure, false))
}

async fn google_login_confirm(
    State(state): App, headers: HeaderMap, Form(form): Form<GoogleCliConfirmForm>,
) -> Result<Response, ApiError> {
    let client_id = state.config.google_client_id.as_deref()
        .ok_or_else(|| ApiError::internal("GOOGLE_CLIENT_ID is not configured"))?;
    if !state.metadata.is_cli_auth_session_pending(form.cli_session).await? {
        return Err(ApiError::forbidden("CLI sign-in session is invalid or expired; run `bio auth login` again"));
    }
    let secure = is_oauth_cookie_secure(&state.config, &headers);
    let cookie_csrf = extract_cookie(&headers, oauth_cookie_name(secure))
        .ok_or_else(|| ApiError::forbidden("missing OAuth CSRF cookie; reload the sign-in page"))?;
    if form.csrf_token.is_empty() || !constant_time_eq_bytes(cookie_csrf.as_bytes(), form.csrf_token.as_bytes()) {
        return Err(ApiError::forbidden("invalid OAuth CSRF token; reload the sign-in page"));
    }
    let expected = biome_core::normalize_cli_user_code(&biome_core::derive_cli_user_code(form.cli_session, &state.config.jwt_secret));
    let provided = biome_core::normalize_cli_user_code(&form.user_code);
    if expected.is_empty() || provided.is_empty() || !constant_time_eq_bytes(provided.as_bytes(), expected.as_bytes()) {
        return Err(ApiError::forbidden("invalid verification code; check the code displayed by bio"));
    }
    let redirect_uri = resolve_google_redirect_uri(&state.config, &headers)?;
    let oauth_nonce = generate_random_hex_secret(24);
    let st = mint_google_oauth_state(&oauth_nonce, Some(form.cli_session), &state.config.jwt_secret)?;
    let url = build_google_authorize_url(client_id, &redirect_uri, &st)?;
    redirect_with_oauth_cookie(&url, StatusCode::SEE_OTHER, format_oauth_csrf_cookie(&oauth_nonce, secure, false))
}

#[derive(Deserialize)]
struct GoogleCallbackQuery { code: String, state: Option<String> }

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_auth_success_html(email: &str, token: &str, auto_cli: bool) -> String {
    let (safe_email, safe_token) = (html_escape(email), html_escape(token));
    let headline = if auto_cli { "You're signed in to Biome!" } else { "Signed in to Biome" };
    let subtitle = if auto_cli {
        "You can close this tab and return to your terminal — <code>bio</code> will continue automatically."
    } else {
        "Copy the token below and paste it into <code>bio setup</code> or run <code>bio setup --token &lt;TOKEN&gt;</code>."
    };
    let token_box = format!(
        r#"<input id="tok" readonly value="{}" style="width:100%;padding:10px;border-radius:8px;border:1px solid #334155;background:#0f172a;color:#e2e8f0;font-family:monospace;font-size:12px;box-sizing:border-box"/><button onclick="navigator.clipboard.writeText(document.getElementById('tok').value);this.textContent='Copied!'" style="margin-top:8px;padding:8px 14px;border-radius:8px;border:none;background:#38bdf8;color:#0f172a;font-weight:600;cursor:pointer">Copy Token</button>"#,
        safe_token
    );
    let token_section = if auto_cli {
        format!(r#"<details style="margin-top:20px;text-align:left"><summary style="cursor:pointer;color:#94a3b8;font-size:13px">Need to paste the token manually?</summary><div style="margin-top:10px">{}</div></details>"#, token_box)
    } else {
        format!(r#"<div style="margin-top:18px;text-align:left">{}</div>"#, token_box)
    };
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Biome Sign-In</title></head><body style="margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0b1120;color:#e2e8f0;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif"><div style="max-width:460px;width:90%;padding:32px;border-radius:16px;background:#1e293b;border:1px solid #334155;text-align:center;box-shadow:0 20px 40px rgba(0,0,0,0.4)"><div style="width:48px;height:48px;margin:0 auto 16px;border-radius:50%;background:#10b981;color:#022c22;display:flex;align-items:center;justify-content:center;font-size:26px;font-weight:700">&#10003;</div><h1 style="margin:0 0 8px;font-size:22px">{}</h1><p style="margin:0 0 12px;color:#38bdf8;font-size:14px">{}</p><p style="margin:0;color:#cbd5e1;font-size:14px;line-height:1.5">{}</p>{}</div></body></html>"#,
        headline, safe_email, subtitle, token_section
    )
}

async fn google_callback(
    State(state): App, headers: HeaderMap, Query(q): Query<GoogleCallbackQuery>,
) -> Result<Response, ApiError> {
    let client_id = state.config.google_client_id.as_deref()
        .ok_or_else(|| ApiError::internal("GOOGLE_CLIENT_ID not configured"))?;
    let client_secret = state.config.google_client_secret.as_deref()
        .ok_or_else(|| ApiError::internal("GOOGLE_CLIENT_SECRET not configured"))?;
    let raw_state = q.state.as_deref().ok_or_else(|| ApiError::forbidden("missing OAuth state parameter"))?;
    let state_claims = verify_google_oauth_state(raw_state, &state.config.jwt_secret)
        .map_err(|_| ApiError::forbidden("invalid or expired OAuth state parameter"))?;
    let secure = is_oauth_cookie_secure(&state.config, &headers);
    let cookie_csrf = extract_cookie(&headers, oauth_cookie_name(secure))
        .ok_or_else(|| ApiError::forbidden("missing OAuth CSRF cookie"))?;
    if !constant_time_eq_bytes(cookie_csrf.as_bytes(), state_claims.nonce.as_bytes()) {
        return Err(ApiError::forbidden("OAuth CSRF cookie mismatch"));
    }
    if let Some(cli_id) = state_claims.cli_session {
        if !state.metadata.is_cli_auth_session_pending(cli_id).await? {
            return Err(ApiError::forbidden("CLI sign-in session is invalid or expired"));
        }
    }
    let clear_cookie = format_oauth_csrf_cookie("", secure, true);
    let redirect_uri = resolve_google_redirect_uri(&state.config, &headers)?;
    let info = exchange_google_code(&state.http_client, client_id, client_secret, &redirect_uri, &q.code).await?;
    let display = info.name.unwrap_or_else(|| info.email.clone());
    let user = state
        .metadata
        .upsert_google_user(&info.sub, &info.email, &display, info.picture.as_deref(), info.hd.as_deref())
        .await?;

    let mut resp = if let Some(cli_id) = state_claims.cli_session {
        let (_, token) = mint_api_token_record(&state, user.id, "cli-browser-login".into()).await?;
        let linked = state.metadata.complete_cli_auth_session(cli_id, &token, &user).await?;
        if !linked {
            return Err(ApiError::forbidden("CLI sign-in session already completed or expired"));
        }
        html_response(render_auth_success_html(&user.email, &token, true))
    } else if headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("text/html")) {
        let (_, token) = mint_api_token_record(&state, user.id, "browser-login".into()).await?;
        html_response(render_auth_success_html(&user.email, &token, false))
    } else {
        let token = mint_jwt(&user, &state.config.jwt_secret)?;
        Json(AuthResponse { token, user }).into_response()
    };
    if let Ok(hv) = clear_cookie.parse() {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

#[derive(Deserialize)]
struct GoogleIdTokenRequest { id_token: String }

async fn google_id_token_login(State(state): App, Json(req): Json<GoogleIdTokenRequest>) -> JsonRes<AuthResponse> {
    let client_id = state.config.google_client_id.as_deref()
        .ok_or_else(|| ApiError::internal("GOOGLE_CLIENT_ID not configured"))?;
    let info = verify_google_id_token(&state.http_client, client_id, &req.id_token).await?;
    let display = info.name.unwrap_or_else(|| info.email.clone());
    let user = state
        .metadata
        .upsert_google_user(&info.sub, &info.email, &display, info.picture.as_deref(), info.hd.as_deref())
        .await?;
    Ok(Json(AuthResponse { token: mint_jwt(&user, &state.config.jwt_secret)?, user }))
}

fn is_direct_loopback_request(headers: &HeaderMap) -> bool {
    const PROXY_HEADERS: &[&str] = &[
        "x-forwarded-for",
        "x-forwarded-host",
        "forwarded",
        "cf-connecting-ip",
        "true-client-ip",
        "x-real-ip",
    ];
    if PROXY_HEADERS.iter().any(|h| headers.contains_key(*h)) {
        return false;
    }
    let Some(raw_host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = raw_host.trim().to_ascii_lowercase();
    let host_no_port = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(host_no_port, "127.0.0.1" | "localhost" | "::1")
}

async fn dev_login(State(state): App, headers: HeaderMap, Json(req): Json<DevLoginRequest>) -> JsonRes<AuthResponse> {
    if !state.config.allow_dev_auth {
        return Err(ApiError::forbidden("dev login is disabled; sign in with Google"));
    }
    if state.config.local_data_dir.is_some() {
        if !is_direct_loopback_request(&headers) {
            return Err(ApiError::forbidden("local dev login only accepts direct localhost requests"));
        }
        let provided = headers
            .get("x-biome-local-secret")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .unwrap_or("");
        let expected = biome_core::derive_local_login_secret(&state.config.jwt_secret);
        if provided.is_empty() || expected.is_empty() || !constant_time_eq_bytes(provided.as_bytes(), expected.as_bytes()) {
            return Err(ApiError::forbidden("valid X-Biome-Local-Secret header required for local dev login"));
        }
    }
    let sub = req.google_sub.unwrap_or_else(|| format!("dev-google-sub:{}", req.email.to_lowercase()));
    let display = req.display_name.unwrap_or_else(|| req.email.clone());
    let dev_hd = req
        .email
        .trim()
        .split_once('@')
        .map(|(_, d)| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty() && !biome_core::is_personal_email_domain(d));
    let user = state
        .metadata
        .upsert_google_user(&sub, &req.email, &display, None, dev_hd.as_deref())
        .await?;
    let token = if let Some(cli_id) = req.cli_session {
        if !state.metadata.is_cli_auth_session_pending(cli_id).await? {
            return Err(ApiError::forbidden("CLI sign-in session is invalid or expired"));
        }
        let (_, tok) = mint_api_token_record(&state, user.id, "cli-browser-login".into()).await?;
        if !state.metadata.complete_cli_auth_session(cli_id, &tok, &user).await? {
            return Err(ApiError::forbidden("CLI sign-in session is invalid or expired"));
        }
        tok
    } else {
        mint_jwt(&user, &state.config.jwt_secret)?
    };
    Ok(Json(AuthResponse { token, user }))
}

async fn get_me(AuthUser(user): AuthUser) -> impl IntoResponse { Json(user) }

async fn set_my_default_team(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<SetDefaultTeamRequest>,
) -> JsonRes<User> {
    require_team_member(&state, req.team_id, user.id).await?;
    Ok(Json(state.metadata.set_user_default_team(user.id, Some(req.team_id)).await?))
}

async fn set_my_preferred_harness(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<SetPreferredHarnessRequest>,
) -> JsonRes<User> {
    let trimmed = req.preferred_harness.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        return Err(ApiError::bad_request("invalid preferred_harness slug"));
    }
    Ok(Json(state.metadata.set_user_preferred_harness(user.id, Some(trimmed)).await?))
}

async fn record_my_presence(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<PresenceHeartbeatRequest>,
) -> JsonRes<User> {
    Ok(Json(
        state
            .metadata
            .record_user_presence(
                user.id,
                trimmed_opt(req.preferred_harness.as_deref()),
                &req.available_harnesses,
                req.hostname.as_deref(),
                &req.workspace_paths,
            )
            .await?,
    ))
}

async fn list_team_online_members(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let now = Utc::now();
    let (online_since, session_active_since) = (now - Duration::minutes(5), now - Duration::minutes(15));

    let all_members = state.metadata.list_team_members(team_id).await?;
    let online_map: HashMap<Uuid, _> = state
        .metadata
        .list_online_team_members(team_id, online_since)
        .await?
        .into_iter()
        .map(|m| (m.user_id, m))
        .collect();
    let summary_map: HashMap<Uuid, SessionSummary> = state
        .metadata
        .list_session_summaries(team_id, 200)
        .await?
        .into_iter()
        .map(|s| (s.session_id, s))
        .collect();

    let mut sessions_by_user: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for s in state.metadata.list_agent_sessions(team_id).await? {
        sessions_by_user.entry(s.owner_user_id).or_default().push(json!({
            "id": s.id, "session_key": s.session_key, "agent_name": s.agent_name,
            "harness": s.harness, "status": s.status,
            "active": s.status == "active" && s.last_seen_at >= session_active_since,
            "last_seen_at": s.last_seen_at,
            "summary": summary_map.get(&s.id).map(|sum| sum.summary.clone()),
        }));
    }

    let mut active_members = Vec::new();
    let mut offline_members = Vec::new();
    for m in all_members {
        let uid = m.user.id;
        let user_sessions = sessions_by_user.remove(&uid).unwrap_or_default();
        let active_session_count = user_sessions
            .iter()
            .filter(|s| s.get("active").and_then(|v| v.as_bool()).unwrap_or(false))
            .count();
        let online_info = online_map.get(&uid);
        let mut entry = json!({
            "user_id": uid, "email": m.user.email, "display_name": m.user.display_name, "role": m.role,
            "online": online_info.is_some(),
            "preferred_harness": online_info.map(|i| &i.preferred_harness).unwrap_or(&m.user.preferred_harness),
            "last_online_at": online_info.map(|i| i.last_online_at).or(m.user.last_online_at),
            "active_session_count": active_session_count,
            "sessions": user_sessions,
        });
        if let Some(info) = online_info {
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("available_harnesses".into(), json!(info.available_harnesses));
                obj.insert("workspace_paths".into(), json!(info.workspace_paths));
            }
            active_members.push(entry);
        } else {
            offline_members.push(entry);
        }
    }

    let online_workers = match &state.coordinator_ext {
        Some(ext) => ext.list_online_workers_json(team_id, online_since).await?,
        None => Vec::new(),
    };
    Ok(Json(json!({
        "team_id": team_id, "online_count": active_members.len(), "online_worker_count": online_workers.len(),
        "active_members": active_members, "offline_members": offline_members, "online_workers": online_workers,
    })))
}

async fn create_api_token(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<CreateApiTokenRequest>,
) -> CreatedJson<CreateApiTokenResponse> {
    let (record, token) = mint_api_token_record(&state, user.id, req.name).await?;
    Ok((
        StatusCode::CREATED,
        Json(CreateApiTokenResponse { id: record.id, name: record.name, token, created_at: record.created_at }),
    ))
}

pub async fn require_team_member(
    state: &Arc<AppState>, team_id: Uuid, user_id: Uuid,
) -> Result<TeamMembership, ApiError> {
    state
        .metadata
        .get_membership(team_id, user_id)
        .await?
        .ok_or_else(|| ApiError::forbidden("you are not a member of this team"))
}

pub async fn require_team_manager(
    state: &Arc<AppState>, team_id: Uuid, user_id: Uuid,
) -> Result<TeamMembership, ApiError> {
    let membership = require_team_member(state, team_id, user_id).await?;
    if !matches!(membership.role, TeamRole::Owner | TeamRole::Admin) {
        return Err(ApiError::forbidden("only team owners or admins can perform this action"));
    }
    Ok(membership)
}

async fn create_team(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<CreateTeamRequest>,
) -> CreatedJson<Team> {
    if req.slug.trim().is_empty() || req.name.trim().is_empty() {
        return Err(ApiError::bad_request("team slug and name are required"));
    }
    let now = Utc::now();
    let team = Team {
        id: Uuid::new_v4(),
        slug: req.slug.trim().to_lowercase(),
        name: req.name.trim().to_string(),
        description: req.description,
        auto_join_domain: None,
        created_by: user.id,
        created_at: now,
    };
    state.metadata.create_team(team.clone()).await?;
    state
        .metadata
        .upsert_membership(TeamMembership { team_id: team.id, user_id: user.id, role: TeamRole::Owner, joined_at: now })
        .await?;
    Ok((StatusCode::CREATED, Json(team)))
}

async fn ensure_domain_auto_join(state: &Arc<AppState>, user: &User) -> Result<(), ApiError> {
    let Some((_, raw_domain)) = user.email.trim().split_once('@') else { return Ok(()) };
    let domain = raw_domain.trim().to_ascii_lowercase();
    if domain.is_empty() || biome_core::is_personal_email_domain(&domain) {
        return Ok(());
    }
    let Some(hd) = user.hosted_domain.as_deref() else {
        return Ok(());
    };
    if !hd.eq_ignore_ascii_case(&domain) {
        return Ok(());
    }
    for team in state.metadata.find_teams_by_auto_join_domain(&domain).await? {
        if state.metadata.get_membership(team.id, user.id).await?.is_none()
            && !state.metadata.is_member_removed(team.id, user.id).await?
        {
            state
                .metadata
                .upsert_membership(TeamMembership {
                    team_id: team.id,
                    user_id: user.id,
                    role: TeamRole::Member,
                    joined_at: Utc::now(),
                })
                .await?;
        }
    }
    Ok(())
}

async fn list_my_teams(State(state): App, AuthUser(user): AuthUser) -> JsonRes {
    ensure_domain_auto_join(&state, &user).await?;
    let teams = state.metadata.list_user_teams(user.id).await?;
    let default_team_id = user.default_team_id.or_else(|| teams.first().map(|t| t.team.id));
    Ok(Json(json!({ "default_team_id": default_team_id, "teams": teams })))
}

fn generate_invite_code(team_slug: &str) -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut rng = rand::thread_rng();
    let suffix: String = (0..8).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char).collect();
    let prefix: String = team_slug.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(16).collect();
    if prefix.is_empty() { format!("ctx-{}", suffix) } else { format!("{}-{}", prefix, suffix) }
}

async fn create_team_invite(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
    body: Option<Json<CreateTeamInviteRequest>>,
) -> CreatedJson<TeamInvite> {
    require_team_manager(&state, team_id, user.id).await?;
    let team = state.metadata.get_team_by_id(team_id).await?.ok_or_else(|| ApiError::not_found("team not found"))?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let role = match trimmed_opt(req.role.as_deref()) {
        Some(raw) => {
            let parsed = TeamRole::from_str_checked(raw)?;
            if parsed == TeamRole::Owner {
                return Err(ApiError::bad_request("invites may only grant `member` or `admin` role"));
            }
            parsed
        }
        None => TeamRole::Member,
    };
    let now = Utc::now();
    let invite = TeamInvite {
        id: Uuid::new_v4(),
        team_id,
        code: generate_invite_code(&team.slug),
        role,
        max_uses: req.max_uses.filter(|n| *n > 0),
        uses_count: 0,
        created_by: user.id,
        expires_at: req
            .expires_in_hours
            .filter(|h| *h > 0)
            .map(|h| h.min(8_760))
            .and_then(|h| Duration::try_hours(h).and_then(|d| now.checked_add_signed(d))),
        revoked_at: None,
        created_at: now,
    };
    Ok((StatusCode::CREATED, Json(state.metadata.create_team_invite(invite).await?)))
}

async fn list_team_invites(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    Ok(Json(json!({ "invites": state.metadata.list_team_invites(team_id).await? })))
}

async fn revoke_team_invite(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, code)): Path<(Uuid, String)>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let trimmed = code.trim();
    Ok(Json(json!({ "code": trimmed, "revoked": state.metadata.revoke_team_invite(team_id, trimmed).await? })))
}

async fn join_team_by_invite(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<JoinTeamInviteRequest>,
) -> JsonRes {
    let code = req.code.trim();
    if code.is_empty() {
        return Err(ApiError::bad_request("invite code is required"));
    }
    let (team, role) = state.metadata.redeem_team_invite(code, user.id).await?;
    Ok(Json(json!({ "joined": true, "team": team, "role": role.as_str() })))
}

async fn get_team(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes<Team> {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(state.metadata.get_team_by_id(team_id).await?.ok_or_else(|| ApiError::not_found("team not found"))?))
}

async fn list_team_members(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "members": state.metadata.list_team_members(team_id).await? })))
}

async fn add_team_member(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<AddTeamMemberRequest>,
) -> CreatedJson<TeamMembership> {
    let caller = require_team_member(&state, team_id, user.id).await?;
    if !caller.role.can_manage_team() {
        return Err(ApiError::forbidden("only team owners or admins can add members"));
    }
    if req.role == TeamRole::Owner && caller.role != TeamRole::Owner {
        return Err(ApiError::forbidden("only team owners can grant the owner role"));
    }
    if !state.config.allow_dev_auth {
        let team = state.metadata.get_team_by_id(team_id).await?.ok_or_else(|| ApiError::not_found("team not found"))?;
        let req_domain = req.email.trim().split_once('@').map(|(_, d)| d.trim().to_ascii_lowercase());
        let same_org = team
            .auto_join_domain
            .as_deref()
            .is_some_and(|dom| req_domain.as_deref() == Some(dom));
        let is_existing_member = state
            .metadata
            .list_team_members(team_id)
            .await?
            .iter()
            .any(|m| m.user.email.eq_ignore_ascii_case(req.email.trim()));
        if !same_org && !is_existing_member {
            return Err(ApiError::forbidden(
                "direct member addition requires an existing team member or matching auto_join_domain; create a team invite instead",
            ));
        }
    }
    let target = state
        .metadata
        .get_user_by_email(&req.email)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("user with email `{}` not found", req.email)))?;
    let existing_membership = state.metadata.get_membership(team_id, target.id).await?;
    if !state.config.allow_dev_auth && existing_membership.is_none() {
        let team = state.metadata.get_team_by_id(team_id).await?.ok_or_else(|| ApiError::not_found("team not found"))?;
        let verified_org_match = team.auto_join_domain.as_deref().is_some_and(|dom| {
            target
                .hosted_domain
                .as_deref()
                .is_some_and(|hd| hd.eq_ignore_ascii_case(dom))
        });
        if !verified_org_match {
            return Err(ApiError::forbidden(
                "direct member addition requires a verified Workspace domain match or existing membership; create a team invite instead",
            ));
        }
    }
    if let Some(ref existing) = existing_membership {
        if existing.role == TeamRole::Owner {
            if caller.role != TeamRole::Owner {
                return Err(ApiError::forbidden("only team owners can modify an owner's membership"));
            }
            if req.role != TeamRole::Owner {
                let owners = state
                    .metadata
                    .list_team_members(team_id)
                    .await?
                    .into_iter()
                    .filter(|m| m.role == TeamRole::Owner)
                    .count();
                if owners <= 1 {
                    return Err(ApiError::bad_request("cannot demote the sole remaining team owner"));
                }
            }
        }
    }
    let membership = TeamMembership { team_id, user_id: target.id, role: req.role, joined_at: Utc::now() };
    state.metadata.upsert_membership(membership.clone()).await?;
    Ok((StatusCode::CREATED, Json(membership)))
}

async fn remove_team_member(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, target_user_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let my_membership = require_team_member(&state, team_id, user.id).await?;
    if !my_membership.role.can_manage_team() && user.id != target_user_id {
        return Err(ApiError::forbidden("cannot remove another member without admin/owner role"));
    }
    if let Some(target_membership) = state.metadata.get_membership(team_id, target_user_id).await? {
        if target_membership.role == TeamRole::Owner {
            if my_membership.role != TeamRole::Owner {
                return Err(ApiError::forbidden("only team owners can remove an owner"));
            }
            let owners = state
                .metadata
                .list_team_members(team_id)
                .await?
                .into_iter()
                .filter(|m| m.role == TeamRole::Owner)
                .count();
            if owners <= 1 {
                return Err(ApiError::bad_request("cannot remove the sole remaining team owner"));
            }
        }
    }
    state.metadata.remove_membership(team_id, target_user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_note(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<CreateNoteRequest>,
) -> CreatedJson<Note> {
    require_team_member(&state, team_id, user.id).await?;
    if req.title.trim().is_empty() {
        return Err(ApiError::bad_request("note title is required"));
    }
    if let Some(old_id) = req.supersedes_note_id {
        state
            .metadata
            .get_note(team_id, old_id)
            .await?
            .ok_or_else(|| ApiError::not_found(format!("superseded note `{}` not found in team", old_id)))?;
    }

    if let Some(parent_id) = req.parent_note_id {
        if state.metadata.get_note(team_id, parent_id).await?.is_none() {
            return Err(ApiError::not_found("parent note not found in this team"));
        }
    }
    let note_id = Uuid::new_v4();
    let (content_blob_uri, sha, size) =
        put_text_blob(&state, team_id, &format!("notes/{}.md", note_id), &req.content).await?;
    let now = Utc::now();
    let author_kind = match req.author_kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => "agent".to_string(),
        Some("agent" | "human" | "user") => req.author_kind.unwrap().trim().to_string(),
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "invalid author_kind `{}` (expected `agent`, `human`, or `user`)",
                other
            )));
        }
    };
    let note = Note {
        id: note_id, team_id, author_id: user.id,
        author_kind,
        title: req.title, summary: req.summary, tags: req.tags,
        content_blob_uri, content_sha256: sha, content_size_bytes: size,
        parent_note_id: req.parent_note_id, supersedes_note_id: req.supersedes_note_id,
        superseded_by_note_id: None, valid_until: req.valid_until,
        metadata: obj_or_empty(req.metadata), created_at: now, updated_at: now,
    };

    state.metadata.create_note(note.clone()).await?;
    if let Some(old_id) = req.supersedes_note_id {
        state.metadata.mark_note_superseded(team_id, old_id, note.id, now).await?;
    }
    index_note_embedding(&state, &note, &req.content, None).await?;

    if note.metadata.get("message_attachment_bundle").and_then(|v| v.as_bool()) != Some(true) {
        let event_payload = json!({
            "note_id": note.id, "title": note.title, "summary": note.summary,
            "author_kind": note.author_kind, "content_blob_uri": note.content_blob_uri, "tags": note.tags,
        });
        emit_team_event(
            &state, team_id, "note", "notes".into(), "note.created".into(), Some(note.id.to_string()),
            user.email, note.title.clone(), note.summary.clone().unwrap_or_default(),
            note.tags.clone(), note.metadata.clone(), event_payload, now, false,
        )
        .await?;
    }
    Ok((StatusCode::CREATED, Json(note)))
}

#[derive(Deserialize)]
struct ListNotesQuery {
    tag: Option<String>,
    q: Option<String>,
    #[serde(default)]
    include_superseded: bool,
    limit: Option<i64>,
}

fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(120)
        .collect();
    let trimmed = clean.trim_start_matches('.');
    if trimmed.is_empty() || trimmed.contains("..") { "attachment.bin".to_string() } else { trimmed.to_string() }
}

#[allow(clippy::too_many_arguments)]
async fn hybrid_search_team(
    state: &Arc<AppState>,
    team_id: Uuid,
    query: &str,
    provider: Option<&str>,
    kind: Option<&str>,
    event_type: Option<&str>,
    tag: Option<&str>,
    include_superseded: bool,
    limit: usize,
) -> Result<(Vec<biome_core::BiomeSearchHit>, String), ApiError> {
    let bounded_query = truncate_chars(query.trim(), 2048);
    let (query_vec, embedding_backend) = crate::models::embed_for_team(state, team_id, &bounded_query).await?;
    let candidate_limit = limit.saturating_mul(4).clamp(40, 200);
    let raw_hits = state
        .metadata
        .search_embeddings(team_id, &query_vec, provider, kind, event_type, tag, include_superseded, candidate_limit)
        .await?;
    let hits = biome_storage::rerank_hybrid_hits(raw_hits, &bounded_query, state.lexical_scorer.as_ref(), limit);
    Ok((hits, embedding_backend))
}

async fn list_notes(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<ListNotesQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500) as usize;
    if let Some(search_q) = trimmed_opt(q.q.as_deref()) {
        let (hits, _) = hybrid_search_team(
            &state, team_id, search_q, None, Some("note"), None, q.tag.as_deref(), q.include_superseded, limit,
        )
        .await?;
        let mut notes = Vec::with_capacity(hits.len());
        for hit in &hits {
            if let Some(note) = state.metadata.get_note(team_id, hit.item_id).await? {
                notes.push(note);
            }
        }
        return Ok(Json(json!({ "notes": notes, "hits": hits })));
    }
    let notes = state.metadata.list_notes(team_id, q.tag.as_deref(), q.include_superseded, limit as i64).await?;
    Ok(Json(json!({ "notes": notes })))
}

async fn get_note(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, note_id)): Path<(Uuid, Uuid)>,
) -> JsonRes<NoteWithContent> {
    require_team_member(&state, team_id, user.id).await?;
    let note = state.metadata.get_note(team_id, note_id).await?.ok_or_else(|| ApiError::not_found("note not found"))?;
    let content = get_text_blob(&state, team_id, &note.content_blob_uri).await?;
    let attachments = state.metadata.list_attachments(team_id, note.id).await?;
    Ok(Json(NoteWithContent { note, content, attachments }))
}

async fn delete_note(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, note_id)): Path<(Uuid, Uuid)>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let Some(blob_uris) = state.metadata.delete_note(team_id, note_id).await? else {
        return Err(ApiError::not_found("note not found"));
    };
    for uri in blob_uris {
        let _ = state.blobs.delete_team_object(team_id, &uri).await;
    }
    Ok(Json(json!({ "deleted": true, "note_id": note_id })))
}

async fn upload_attachment(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, note_id)): Path<(Uuid, Uuid)>,
    mut multipart: Multipart,
) -> CreatedJson<NoteAttachment> {
    require_team_member(&state, team_id, user.id).await?;
    let note = state.metadata.get_note(team_id, note_id).await?.ok_or_else(|| ApiError::not_found("note not found"))?;

    const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
    let mut filename = "attachment.bin".to_string();
    let mut content_type = "application/octet-stream".to_string();
    let mut file_bytes: Option<Vec<u8>> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("invalid multipart form: {}", e)))?
    {
        if field.file_name().is_none() && field.name() != Some("file") {
            continue;
        }
        if let Some(fname) = field.file_name() { filename = fname.to_string(); }
        if let Some(ct) = field.content_type() { content_type = ct.to_string(); }
        let mut buf = Vec::new();
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|e| ApiError::bad_request(format!("failed reading file: {}", e)))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_ATTACHMENT_BYTES {
                return Err(ApiError::bad_request(format!(
                    "attachment exceeds {} MiB limit",
                    MAX_ATTACHMENT_BYTES / (1024 * 1024)
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        file_bytes = Some(buf);
        break;
    }
    let bytes = file_bytes.ok_or_else(|| ApiError::bad_request("multipart form must include a file field"))?;

    let att_id = Uuid::new_v4();
    let safe_name = sanitize_filename(&filename);
    let rel_path = format!("notes/{}/attachments/{}-{}", note_id, att_id, safe_name);
    let blob_uri = state.blobs.put_team_object(team_id, &rel_path, &bytes, &content_type).await?;

    let att = NoteAttachment {
        id: att_id, note_id, team_id, filename: safe_name, content_type: content_type.clone(), blob_uri,
        sha256: sha256_hex(&bytes), size_bytes: bytes.len() as i64,
        uploaded_by: user.id, created_at: Utc::now(),
    };
    state.metadata.create_attachment(att.clone()).await?;
    let _ = index_attachment_embedding(&state, &note, &att, &bytes).await;

    if let Ok(note_content) = get_text_blob(&state, team_id, &note.content_blob_uri).await {
        let all_atts = state.metadata.list_attachments(team_id, note.id).await?;
        let mut extra = all_atts.iter().map(|a| a.filename.as_str()).collect::<Vec<_>>().join(" ");
        if content_type.starts_with("text/") || content_type == "application/json" {
            if let Ok(excerpt) = std::str::from_utf8(&bytes) {
                extra.push('\n');
                extra.push_str(&truncate_chars(excerpt, 1024));
            }
        }
        let _ = index_note_embedding(&state, &note, &note_content, Some(&extra)).await;
    }
    Ok((StatusCode::CREATED, Json(att)))
}

async fn download_attachment(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, note_id, attachment_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    require_team_member(&state, team_id, user.id).await?;
    let att = state
        .metadata
        .get_attachment(team_id, note_id, attachment_id)
        .await?
        .ok_or_else(|| ApiError::not_found("attachment not found"))?;
    let bytes = state.blobs.get_team_object(team_id, &att.blob_uri).await?;
    let mut headers = HeaderMap::new();
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert("content-security-policy", "sandbox".parse().unwrap());
    let safe_ct = match att.content_type.to_ascii_lowercase().as_str() {
        ct if ct.contains("html") || ct.contains("svg") || ct.contains("javascript") => "application/octet-stream",
        _ => att.content_type.as_str(),
    };
    if let Ok(val) = safe_ct.parse() { headers.insert(header::CONTENT_TYPE, val); }
    let safe_fname = sanitize_filename(&att.filename);
    if let Ok(val) = format!("attachment; filename=\"{}\"", safe_fname).parse() {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn upsert_provider(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<UpsertYamlSpecRequest>,
) -> CreatedJson<ProviderRecord> {
    let membership = require_team_manager(&state, team_id, user.id).await?;
    let parsed = ProviderSpec::from_yaml(&req.yaml).map_err(|e| ApiError::dsl(e.to_string()))?;
    if parsed.spec.auth.is_some() && membership.role != TeamRole::Owner {
        return Err(ApiError::forbidden("only team owners can configure providers with spec.auth (OAuth2)"));
    }
    let now = Utc::now();
    let saved = state
        .metadata
        .upsert_provider(ProviderRecord {
            id: Uuid::new_v4(), team_id, slug: parsed.metadata.slug, name: parsed.metadata.name,
            source_type: parsed.spec.source.source_type, yaml_spec: req.yaml, enabled: req.enabled,
            created_by: user.id, created_at: now, updated_at: now,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn list_providers(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "providers": state.metadata.list_providers(team_id).await? })))
}

async fn delete_provider(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    require_team_manager(&state, team_id, user.id).await?;
    state.metadata.delete_provider(team_id, &slug).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_provider(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let provider = get_provider_or_404(&state, team_id, &slug).await?;
    let parsed = ProviderSpec::from_yaml(&provider.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;
    let mut declared_events: Vec<String> = parsed.spec.events.keys().cloned().collect();
    declared_events.sort();
    let rule_names: Vec<String> = parsed.spec.rules.iter().map(|r| r.name.clone()).collect();
    Ok(Json(json!({
        "provider": provider,
        "webhook_path": format!("/api/v1/ingest/webhook/{}/{}", team_id, slug),
        "events": declared_events,
        "rules": rule_names,
        "connect": parsed.spec.connect,
        "auth": parsed.spec.auth,
    })))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ConnectProviderRequest {
    params: HashMap<String, String>,
    auth_token: Option<String>,
    save_auth_token: bool,
    webhook_secret: Option<String>,
    rotate_secret: bool,
    manual: bool,
    public_base_url: Option<String>,
}

fn default_webhook_secret_name(slug: &str) -> String {
    let cleaned: String = slug
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
        .collect();
    format!("{}_WEBHOOK_SECRET", cleaned.trim_matches('_'))
}

fn generate_random_hex_secret(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

async fn connect_provider(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
    headers: HeaderMap, body: Option<Json<ConnectProviderRequest>>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let existing = get_provider_or_404(&state, team_id, &slug).await?;
    let mut parsed = ProviderSpec::from_yaml(&existing.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;

    let mut resolved_params = req.params.clone();
    if let Some(conn) = &parsed.spec.connect {
        for (pname, pspec) in &conn.params {
            if !resolved_params.contains_key(pname) {
                if let Some(def) = &pspec.default {
                    resolved_params.insert(pname.clone(), def.clone());
                } else if pspec.required && !req.manual {
                    return Err(ApiError::bad_request(format!(
                        "missing required connect param `{}` (pass `--param {}=<value>`)", pname, pname
                    )));
                }
            }
        }
    }

    let secret_ref_name = parsed
        .spec
        .connect
        .as_ref()
        .and_then(|c| c.webhook_secret_ref.clone())
        .or_else(|| parsed.spec.source.signature.as_ref().and_then(|s| s.secret_ref.clone()))
        .unwrap_or_else(|| default_webhook_secret_name(&slug));
    validate_secret_name(&secret_ref_name)?;
    let sec_upper = secret_ref_name.trim().to_ascii_uppercase();
    if crate::is_protected_secret_name(&sec_upper)
        || !(sec_upper.ends_with("_WEBHOOK_SECRET") || sec_upper.ends_with("_SIGNING_SECRET"))
    {
        return Err(ApiError::forbidden(
            "provider webhookSecretRef/signature.secretRef must reference a `*_WEBHOOK_SECRET` or `*_SIGNING_SECRET` secret",
        ));
    }

    let existing_secret = resolve_team_secret(&state, team_id, &secret_ref_name).await.ok();
    let (webhook_secret, secret_created) = match trimmed_opt(req.webhook_secret.as_deref()) {
        Some(explicit) => (explicit.to_string(), true),
        None if !req.rotate_secret && existing_secret.is_some() => (existing_secret.unwrap(), false),
        None => (generate_random_hex_secret(32), true),
    };
    if secret_created {
        save_encrypted_secret(
            &state, team_id, user.id, secret_ref_name.clone(),
            Some(format!("Webhook signing secret for provider `{}`", slug)), &webhook_secret,
        )
        .await?;
    }

    let mut spec_changed = false;
    if let Some(sig) = parsed.spec.source.signature.as_mut() {
        sig.secret_ref = Some(secret_ref_name.clone());
        sig.secret_value = None;
        spec_changed = true;
    }
    if let Some(conn) = parsed.spec.connect.as_mut() {
        for (pname, pval) in &resolved_params {
            if let Some(pspec) = conn.params.get_mut(pname) {
                if pspec.default.as_deref() != Some(pval.as_str()) {
                    pspec.default = Some(pval.clone());
                    spec_changed = true;
                }
            }
        }
    }
    if spec_changed {
        let updated_yaml = parsed.to_yaml().map_err(|e| ApiError::dsl(e.to_string()))?;
        state
            .metadata
            .upsert_provider(ProviderRecord { yaml_spec: updated_yaml, updated_at: Utc::now(), ..existing })
            .await?;
    }

    let base_url = match trimmed_opt(req.public_base_url.as_deref()) {
        Some(raw) => {
            let parsed_url = url::Url::parse(raw)
                .map_err(|_| ApiError::bad_request("invalid public_base_url"))?;
            if !matches!(parsed_url.scheme(), "http" | "https") || parsed_url.host_str().is_none() {
                return Err(ApiError::bad_request("public_base_url must be an http(s) URL"));
            }
            if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
                return Err(ApiError::bad_request("public_base_url cannot contain credentials"));
            }
            raw.trim_end_matches('/').to_string()
        }
        None => resolve_public_base_url_checked(&state.config, &headers)?,
    };
    let webhook_url = format!("{}/api/v1/ingest/webhook/{}/{}", base_url, team_id, slug);

    let token_secret_ref = parsed.spec.connect.as_ref().and_then(|c| c.token.as_ref()).and_then(|t| t.secret_ref.clone());
    let explicit_token = trimmed_opt(req.auth_token.as_deref()).map(str::to_string);
    if req.save_auth_token {
        if let (Some(tok), Some(ref tname)) = (&explicit_token, &token_secret_ref) {
            validate_secret_name(tname)?;
            if !crate::is_secret_allowed_in_hook(tname) {
                return Err(ApiError::forbidden(format!(
                    "provider connect cannot write protected or signing secret `{}`",
                    tname
                )));
            }
            save_encrypted_secret(
                &state, team_id, user.id, tname.clone(),
                Some(format!("API token for provider `{}`", slug)), tok,
            )
            .await?;
        }
    }

    let resolved_auth_token = match explicit_token {
        Some(t) => Some(t),
        None => match token_secret_ref.as_deref() {
            Some(tname) if crate::is_secret_allowed_in_hook(tname) => resolve_team_secret(&state, team_id, tname).await.ok(),
            _ => None,
        },
    };

    if !req.manual && resolved_auth_token.is_some() {
        let reg_uses_webhook_secret = parsed
            .spec
            .connect
            .as_ref()
            .and_then(|c| c.register.as_ref())
            .is_some_and(|r| {
                serde_json::to_string(r)
                    .map(|s| s.contains("webhook_secret"))
                    .unwrap_or(false)
            });
        if reg_uses_webhook_secret && !secret_created {
            return Err(ApiError::forbidden(
                "cannot reuse an existing write-only webhook secret in automatic registration; pass `rotate_secret: true` or supply an explicit `webhook_secret`",
            ));
        }
        let tmpl_ctx = json!({
            "webhook_url": webhook_url,
            "webhook_secret": if secret_created { webhook_secret.clone() } else { String::new() },
            "auth_token": resolved_auth_token.clone().unwrap_or_default(),
            "params": resolved_params, "team_id": team_id.to_string(),
            "provider": { "slug": parsed.metadata.slug, "name": parsed.metadata.name },
        });
        if let Some(rendered) = parsed.render_connect_http(&tmpl_ctx).map_err(|e| ApiError::dsl(e.to_string()))? {
            crate::validate_egress_url(&state.config, &rendered.url).await?;
            let method = reqwest::Method::from_bytes(rendered.method.as_bytes())
                .map_err(|e| ApiError::bad_request(format!("invalid HTTP method: {}", e)))?;
            let mut http_req = state
                .http_client
                .request(method, &rendered.url)
                .header("User-Agent", "biome-provider-connect");
            for (k, v) in &rendered.headers { http_req = http_req.header(k, v); }
            if !rendered.body.is_null() { http_req = http_req.json(&rendered.body); }
            let resp = http_req.send().await.map_err(|e| {
                ApiError::internal(format!("provider webhook registration request failed: {}", e.without_url()))
            })?;
            let status = resp.status();
            let raw_bytes = crate::read_http_body_capped(resp, 1024 * 1024, "provider connect").await?;
            let raw_body = String::from_utf8_lossy(&raw_bytes).into_owned();
            if !status.is_success() {
                let snippet: String = raw_body.chars().take(512).collect();
                return Err(ApiError::bad_request(format!("provider API returned HTTP {}: {}", status, snippet)));
            }
            let resp_json: Value = serde_json::from_str(&raw_body).unwrap_or_else(|_| json!({ "raw": raw_body }));
            let remote_id = parsed
                .spec
                .connect
                .as_ref()
                .and_then(|c| c.register.as_ref())
                .and_then(|r| r.remote_id_expr.as_deref())
                .and_then(|expr| biome_dsl::eval_expr(expr, &json!({ "response": resp_json, "params": resolved_params })).ok())
                .and_then(|v| match v {
                    Value::String(s) => Some(s),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                });

            return Ok(Json(json!({
                "connected": true, "mode": "automatic", "provider": slug, "provider_slug": slug,
                "params": resolved_params, "webhook_url": webhook_url, "secret_ref": secret_ref_name,
                "secret_rotated": secret_created, "remote_status": status.as_u16(),
                "remote_id": remote_id, "remote_response": resp_json,
            })));
        }
    }

    let manual_ctx = json!({
        "webhook_url": webhook_url,
        "webhook_secret": if secret_created { webhook_secret.clone() } else { format!("<stored in team secret {}>", secret_ref_name) },
        "auth_token": "",
        "params": resolved_params, "team_id": team_id.to_string(),
        "provider": { "slug": parsed.metadata.slug, "name": parsed.metadata.name },
    });
    let manual_instructions = parsed
        .render_manual_instructions(&manual_ctx)
        .map_err(|e| ApiError::dsl(e.to_string()))?
        .unwrap_or_else(|| {
            if secret_created {
                format!("Configure a webhook pointing to {} using secret `{}`.", webhook_url, webhook_secret)
            } else {
                format!("Configure a webhook pointing to {} using existing team secret `{}`.", webhook_url, secret_ref_name)
            }
        });
    Ok(Json(json!({
        "connected": true, "mode": "manual", "provider": slug, "provider_slug": slug,
        "params": resolved_params, "webhook_url": webhook_url, "secret_ref": secret_ref_name,
        "webhook_secret": if secret_created { Value::String(webhook_secret) } else { Value::Null },
        "secret_rotated": secret_created,
        "manual_instructions": manual_instructions,
    })))
}

async fn trigger_provider_poll(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let prov = get_provider_or_404(&state, team_id, &slug).await?;
    Ok(Json(json!({ "provider": slug, "ingested_count": poll_single_provider(&state, &prov).await? })))
}

fn validate_provider_oauth_refs(auth: &biome_dsl::provider::ProviderAuthSpec) -> Result<String, ApiError> {
    let cid_upper = auth.client_id_secret_ref.trim().to_ascii_uppercase();
    if crate::is_protected_secret_name(&cid_upper) || !(cid_upper == "CLIENT_ID" || cid_upper.ends_with("_CLIENT_ID")) {
        return Err(ApiError::forbidden(
            "provider auth.clientIdSecretRef must reference a `*_CLIENT_ID` secret",
        ));
    }
    let csec_upper = auth.client_secret_ref.trim().to_ascii_uppercase();
    if crate::is_protected_secret_name(&csec_upper) || !(csec_upper == "CLIENT_SECRET" || csec_upper.ends_with("_CLIENT_SECRET")) {
        return Err(ApiError::forbidden(
            "provider auth.clientSecretRef must reference a `*_CLIENT_SECRET` secret",
        ));
    }
    validate_secret_name(&auth.save_token_as)?;
    if !crate::is_secret_allowed_in_hook(&auth.save_token_as) {
        return Err(ApiError::forbidden(
            "provider auth.saveTokenAs cannot overwrite protected model, signing, or internal secrets",
        ));
    }
    Ok(sha256_hex(
        format!(
            "{}|{}|{}|{}",
            auth.token_url.trim(),
            auth.client_id_secret_ref.trim(),
            auth.client_secret_ref.trim(),
            auth.save_token_as.trim()
        )
        .as_bytes(),
    ))
}

async fn start_provider_oauth(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>, headers: HeaderMap,
) -> JsonRes {
    let membership = require_team_manager(&state, team_id, user.id).await?;
    if membership.role != TeamRole::Owner {
        return Err(ApiError::forbidden("only team owners can start provider OAuth"));
    }
    let existing = get_provider_or_404(&state, team_id, &slug).await?;
    let parsed = ProviderSpec::from_yaml(&existing.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;
    let auth = parsed.spec.auth
        .ok_or_else(|| ApiError::bad_request(format!("provider `{}` does not declare spec.auth (OAuth2)", slug)))?;
    let spec_hash = validate_provider_oauth_refs(&auth)?;

    let client_id = resolve_team_secret(&state, team_id, &auth.client_id_secret_ref).await?;
    let _client_secret = resolve_team_secret(&state, team_id, &auth.client_secret_ref).await?;
    let callback_url = format!("{}/auth/provider/callback", resolve_public_base_url_checked(&state.config, &headers)?.trim_end_matches('/'));
    let state_token = mint_provider_oauth_state(team_id, &slug, user.id, &callback_url, &spec_hash, &state.config.jwt_secret)?;

    let mut query_pairs = vec![
        ("client_id", client_id),
        ("redirect_uri", callback_url.clone()),
        ("response_type", "code".into()),
        ("state", state_token),
    ];
    if !auth.scopes.is_empty() {
        query_pairs.push(("scope", auth.scopes.join(" ")));
    }
    let auth_url = reqwest::Url::parse_with_params(&auth.authorize_url, &query_pairs)
        .map_err(|e| ApiError::bad_request(format!("invalid authorizeUrl: {}", e)))?;
    let allow_http = state.config.allow_dev_auth || state.config.local_data_dir.is_some();
    if auth_url.scheme() != "https" && !(allow_http && auth_url.scheme() == "http") {
        return Err(ApiError::bad_request("provider authorizeUrl must use https://"));
    }
    Ok(Json(json!({
        "provider_slug": slug, "authorize_url": auth_url.to_string(),
        "callback_url": callback_url, "save_token_as": auth.save_token_as,
    })))
}

#[derive(Deserialize)]
struct ProviderOAuthCallbackQuery { code: String, state: String }

async fn provider_oauth_callback(
    State(state): App, Query(q): Query<ProviderOAuthCallbackQuery>,
) -> Result<Response, ApiError> {
    let claims = verify_provider_oauth_state(&q.state, &state.config.jwt_secret)?;
    let membership = require_team_manager(&state, claims.team_id, claims.user_id).await?;
    if membership.role != TeamRole::Owner {
        return Err(ApiError::forbidden("only team owners can complete provider OAuth"));
    }
    let existing = get_provider_or_404(&state, claims.team_id, &claims.provider_slug).await?;
    let parsed = ProviderSpec::from_yaml(&existing.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;
    let auth = parsed.spec.auth.ok_or_else(|| ApiError::bad_request("provider has no spec.auth"))?;
    let expected_hash = validate_provider_oauth_refs(&auth)?;
    if !constant_time_eq_bytes(claims.spec_hash.as_bytes(), expected_hash.as_bytes()) {
        return Err(ApiError::forbidden("provider OAuth configuration changed since authorization started"));
    }
    {
        let now = Utc::now();
        let mut used = state.used_oauth_states.lock().unwrap_or_else(|e| e.into_inner());
        used.retain(|_, exp| *exp > now);
        if used.contains_key(&claims.jti) {
            return Err(ApiError::forbidden("provider OAuth state has already been used"));
        }
        if used.len() >= 4_096 {
            if let Some(oldest_k) = used.iter().min_by_key(|(_, exp)| **exp).map(|(k, _)| *k) {
                used.remove(&oldest_k);
            }
        }
        used.insert(claims.jti, now + chrono::Duration::minutes(20));
    }

    crate::validate_egress_url(&state.config, &auth.token_url).await?;
    let client_id = resolve_team_secret(&state, claims.team_id, &auth.client_id_secret_ref).await?;
    let client_secret = resolve_team_secret(&state, claims.team_id, &auth.client_secret_ref).await?;
    let token_resp = state
        .http_client
        .post(&auth.token_url)
        .header("Accept", "application/json")
        .header("User-Agent", "biome-provider-oauth")
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("code", q.code.as_str()),
            ("redirect_uri", claims.callback_url.as_str()),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("provider OAuth token exchange failed: {}", e.without_url())))?;
    if !token_resp.status().is_success() {
        let status = token_resp.status();
        let bytes = crate::read_http_body_capped(token_resp, 8 * 1024, "provider OAuth").await.unwrap_or_default();
        let text: String = String::from_utf8_lossy(&bytes).chars().take(512).collect();
        tracing::warn!(provider = %claims.provider_slug, status = %status, body = %text, "provider OAuth token exchange failed");
        return Err(ApiError::bad_request(format!("provider OAuth token endpoint returned HTTP {}", status)));
    }
    let token_bytes = crate::read_http_body_capped(token_resp, 1024 * 1024, "provider OAuth").await?;
    let token_body: Value = serde_json::from_slice(&token_bytes)
        .map_err(|e| ApiError::bad_request(format!("invalid JSON from provider OAuth token endpoint: {}", e)))?;
    let access_token = trimmed_opt(token_body.get(&auth.token_field).and_then(|v| v.as_str()))
        .ok_or_else(|| ApiError::bad_request(format!("OAuth token response missing `{}` field", auth.token_field)))?;

    save_encrypted_secret(
        &state, claims.team_id, claims.user_id, auth.save_token_as.clone(),
        Some(format!("OAuth2 access token for provider `{}`", claims.provider_slug)), access_token,
    )
    .await?;

    let safe_slug = html_escape(&claims.provider_slug);
    let safe_secret = html_escape(&auth.save_token_as);
    Ok(html_response(format!(
        "<!doctype html><html><body style=\"font-family:system-ui;max-width:520px;margin:64px auto;text-align:center\">\
        <h2>Provider connected</h2>\
        <p>Saved OAuth token for <code>{}</code> into your team secret <code>{}</code>.</p>\
        <p>You can close this tab and run <code>bio provider connect {}</code>.</p>\
        </body></html>",
        safe_slug, safe_secret, safe_slug
    )))
}

#[derive(Deserialize)]
struct AddProviderEventRequest {
    event_type: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    fields: HashMap<String, EventFieldSchema>,
    #[serde(default)]
    rule_name: Option<String>,
    when: String,
    #[serde(default)]
    event_type_expr: Option<String>,
    #[serde(default)]
    external_id: Option<String>,
    actor: String,
    title: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    tags: Option<String>,
    #[serde(default)]
    metadata: HashMap<String, String>,
    #[serde(default)]
    replace_existing: bool,
}

async fn add_provider_event(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
    Json(req): Json<AddProviderEventRequest>,
) -> CreatedJson {
    require_team_manager(&state, team_id, user.id).await?;
    let event_type = req.event_type.trim().to_string();
    if event_type.is_empty() {
        return Err(ApiError::bad_request("event_type cannot be empty"));
    }
    let existing = get_provider_or_404(&state, team_id, &slug).await?;
    let mut spec = ProviderSpec::from_yaml(&existing.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;

    let rule_name = trimmed_opt(req.rule_name.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| event_type.replace('.', "-"));
    let event_type_expr = trimmed_opt(req.event_type_expr.as_deref())
        .map(str::to_string)
        .unwrap_or_else(|| serde_json::to_string(&event_type).unwrap_or_else(|_| format!("\"{}\"", event_type)));

    let new_rule = ProviderRule {
        name: rule_name.clone(),
        when: req.when,
        extract: ProviderExtract {
            event_type: event_type_expr,
            external_id: req.external_id,
            actor: req.actor,
            title: req.title,
            summary: req.summary,
            tags: req.tags,
            metadata: req.metadata,
        },
    };

    if let Some(pos) = spec.spec.rules.iter().position(|r| r.name == rule_name) {
        if !req.replace_existing {
            return Err(ApiError::conflict(format!(
                "rule `{}` already exists on provider `{}` (pass replace_existing=true to overwrite)",
                rule_name, slug
            )));
        }
        spec.spec.rules[pos] = new_rule;
    } else {
        spec.spec.rules.push(new_rule);
    }

    spec.spec.events.insert(event_type.clone(), EventSchemaSpec { description: req.description, fields: req.fields });
    let updated_yaml = spec.to_yaml().map_err(|e| ApiError::dsl(e.to_string()))?;
    let saved = state
        .metadata
        .upsert_provider(ProviderRecord {
            name: spec.metadata.name.clone(),
            source_type: spec.spec.source.source_type.clone(),
            yaml_spec: updated_yaml,
            updated_at: Utc::now(),
            ..existing
        })
        .await?;
    let mut declared_events: Vec<String> = spec.spec.events.keys().cloned().collect();
    declared_events.sort();
    Ok((
        StatusCode::OK,
        Json(json!({ "added_event": event_type, "rule_name": rule_name, "events": declared_events, "provider": saved })),
    ))
}

#[derive(Deserialize)]
struct TestProviderRequest {
    #[serde(default)]
    headers: HashMap<String, String>,
    payload: Value,
}

async fn test_provider(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
    Json(req): Json<TestProviderRequest>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let provider = get_provider_or_404(&state, team_id, &slug).await?;
    let spec = ProviderSpec::from_yaml(&provider.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;
    let events = spec.evaluate_all(&req.headers, &req.payload).map_err(|e| ApiError::dsl(e.to_string()))?;
    Ok(Json(json!({ "provider_slug": slug, "matched": !events.is_empty(), "event_count": events.len(), "events": events })))
}

async fn upsert_team_secret(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<UpsertTeamSecretRequest>,
) -> CreatedJson<TeamSecretMetadata> {
    require_team_manager(&state, team_id, user.id).await?;
    validate_secret_name(&req.name)?;
    if req.value.is_empty() {
        return Err(ApiError::bad_request("secret value cannot be empty"));
    }
    let meta = save_encrypted_secret(&state, team_id, user.id, req.name.trim().to_string(), req.description, &req.value).await?;
    Ok((StatusCode::CREATED, Json(meta)))
}

async fn list_team_secrets(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "secrets": state.metadata.list_team_secrets(team_id).await? })))
}

async fn delete_team_secret(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, name)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    require_team_manager(&state, team_id, user.id).await?;
    validate_secret_name(&name)?;
    state.metadata.delete_team_secret(team_id, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn ingest_provider_webhook(
    State(state): App, Path((team_id, provider_slug)): Path<(Uuid, String)>, headers: HeaderMap, body: Bytes,
) -> CreatedJson {
    let provider_rec = get_provider_or_404(&state, team_id, &provider_slug).await?;
    if !provider_rec.enabled {
        return Ok((StatusCode::ACCEPTED, Json(json!({ "status": "ignored", "reason": "provider disabled" }))));
    }
    let spec = ProviderSpec::from_yaml(&provider_rec.yaml_spec).map_err(|e| ApiError::dsl(e.to_string()))?;
    if spec.spec.source.source_type != "webhook" {
        return Err(ApiError::bad_request(format!(
            "provider `{}` uses source type `{}` and does not accept webhook ingestion",
            provider_slug, spec.spec.source.source_type
        )));
    }
    let header_map: HashMap<String, String> = headers
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_lowercase(), s.to_string())))
        .collect();

    if let Some(sig_cfg) = &spec.spec.source.signature {
        verify_webhook_signature(&state, team_id, sig_cfg, &header_map, &body).await?;
    }
    let payload: Value = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("invalid JSON payload: {}", e)))?;
    if let Some(challenge_resp) = spec.evaluate_challenge(&header_map, &payload).map_err(|e| ApiError::dsl(e.to_string()))? {
        return Ok((StatusCode::OK, Json(challenge_resp)));
    }

    let normalized_list = spec.evaluate_all(&header_map, &payload).map_err(|e| ApiError::dsl(e.to_string()))?;
    if normalized_list.is_empty() {
        return Ok((StatusCode::ACCEPTED, Json(json!({ "status": "filtered", "matched": false }))));
    }

    let payload_sha256 = sha256_hex(&body);
    let (mut ingested_events, mut duplicate_events) = (Vec::with_capacity(normalized_list.len()), Vec::new());
    let (mut first_rule, mut first_topic, mut first_msg_id) = (String::new(), String::new(), String::new());

    for normalized in normalized_list {
        let rule_name = normalized.rule_name.clone();
        match crate::ingest_normalized_provider_event(
            &state, team_id, &provider_slug, normalized, &body, payload_sha256.clone(), payload.clone(),
        )
        .await?
        {
            crate::ProviderIngestOutcome::Duplicate { event, topic } => {
                if first_rule.is_empty() {
                    first_rule = rule_name;
                    first_topic = topic;
                }
                duplicate_events.push(event);
            }
            crate::ProviderIngestOutcome::Ingested { event, topic, pubsub_msg_id } => {
                if ingested_events.is_empty() {
                    first_rule = rule_name;
                    first_topic = topic;
                    first_msg_id = pubsub_msg_id;
                }
                ingested_events.push(event);
            }
        }
    }

    if ingested_events.is_empty() && !duplicate_events.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(json!({
                "status": "duplicate", "matched": true, "deduplicated": true, "ingested": 0,
                "rule": first_rule, "pubsub_topic": first_topic,
                "event": duplicate_events[0], "events": duplicate_events,
            })),
        ));
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "status": "ingested", "matched": true, "deduplicated": false,
            "embedding_mode": if state.config.async_webhook_embedding { "async" } else { "sync" },
            "ingested": ingested_events.len(), "rule": first_rule,
            "pubsub_topic": first_topic, "pubsub_message_id": first_msg_id,
            "event": ingested_events[0], "events": ingested_events,
        })),
    ))
}

#[derive(Deserialize, Default)]
struct PurgeEmbeddingsRequest {
    #[serde(default)]
    as_of: Option<String>,
}

async fn purge_team_embeddings(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
    body: Option<Json<PurgeEmbeddingsRequest>>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let raw = body.and_then(|Json(req)| req.as_of);
    let as_of = parse_rfc3339_opt(raw.as_deref(), "invalid RFC3339 `as_of` timestamp")?.unwrap_or_else(Utc::now);
    if !state.config.allow_dev_auth && as_of > Utc::now() + chrono::Duration::minutes(5) {
        return Err(ApiError::bad_request("`as_of` timestamp cannot be in the future"));
    }
    let purged = state.metadata.purge_expired_embeddings(Some(team_id), as_of).await?;
    Ok(Json(json!({ "team_id": team_id, "as_of": as_of.to_rfc3339(), "purged": purged })))
}

async fn compact_team_data(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
    body: Option<Json<CompactionRequest>>,
) -> JsonRes<biome_core::CompactionReport> {
    require_team_manager(&state, team_id, user.id).await?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    biome_core::validate_compaction_request(&req).map_err(ApiError::bad_request)?;
    if !state.config.allow_dev_auth {
        if let Some(as_of) = parse_rfc3339_opt(req.as_of.as_deref(), "invalid RFC3339 `as_of` timestamp")? {
            if as_of > Utc::now() + chrono::Duration::minutes(5) {
                return Err(ApiError::bad_request("`as_of` timestamp cannot be in the future"));
            }
        }
    }
    Ok(Json(run_team_compaction(&state, team_id, &req).await?))
}

async fn set_note_keep(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, note_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<SetNoteKeepRequest>,
) -> JsonRes<Note> {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(state.metadata.set_note_keep(team_id, note_id, req.keep).await?))
}

async fn get_team_models(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let (stored, resolved, explicit) = resolve_team_model_config_pair(&state, team_id).await?;
    Ok(Json(build_team_models_status_json(&state, team_id, &stored, &resolved, explicit).await))
}

async fn check_model_role_key(
    state: &Arc<AppState>, team_id: Uuid, should_check: bool,
    stored_provider: &str, resolved_provider: &str, role: &str,
) -> Result<(), ApiError> {
    if !should_check || stored_provider.eq_ignore_ascii_case("default") {
        return Ok(());
    }
    if resolved_provider == "cli" && state.config.local_data_dir.is_none() {
        return Err(ApiError::bad_request("local CLI harness provider (`cli/...`) is only available in local mode"));
    }
    if matches!(resolved_provider, "ollama" | "local") && !crate::models::allows_local_model_providers(state) {
        return Err(ApiError::bad_request(format!(
            "local model provider `{}` is only available in local mode",
            resolved_provider
        )));
    }
    require_provider_api_key(state, team_id, resolved_provider, role).await?;
    Ok(())
}

async fn apply_and_save_team_models(
    state: &Arc<AppState>, team_id: Uuid, req: &UpdateTeamModelConfigRequest,
) -> Result<(biome_core::TeamModelConfig, biome_core::TeamModelConfig), ApiError> {
    let (current_stored, prev_resolved, _) = resolve_team_model_config_pair(state, team_id).await?;
    let updated = apply_model_update_request(&current_stored, req)?;
    let auto = compute_auto_default_team_model_config(state, team_id).await;
    let resolved = resolve_stored_model_config(&updated, &auto);

    let coord_t = req.coordinator.is_some() || req.coordinator_provider.is_some() || req.coordinator_model.is_some();
    let scribe_t = req.scribe.is_some() || req.scribe_provider.is_some() || req.scribe_model.is_some();
    let embed_t = req.embedding.is_some() || req.embedding_provider.is_some() || req.embedding_model.is_some();

    check_model_role_key(state, team_id, coord_t || (!scribe_t && !embed_t), &updated.coordinator_provider, &resolved.coordinator_provider, "coordinator").await?;
    check_model_role_key(state, team_id, scribe_t || (!coord_t && !embed_t), &updated.scribe_provider, &resolved.scribe_provider, "scribe").await?;
    check_model_role_key(state, team_id, embed_t, &updated.embedding_provider, &resolved.embedding_provider, "embedding").await?;

    let saved = state.metadata.upsert_team_model_config(updated).await?;
    let saved_resolved = resolve_stored_model_config(&saved, &auto);
    if (prev_resolved.embedding_provider != saved_resolved.embedding_provider
        || prev_resolved.embedding_model != saved_resolved.embedding_model)
        && state.config.embedding_provider.as_deref() != Some("hash")
    {
        crate::spawn_team_reindex_background(state.clone(), team_id);
    }
    Ok((saved, saved_resolved))
}

async fn update_team_models(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
    Json(req): Json<UpdateTeamModelConfigRequest>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let (saved, saved_resolved) = apply_and_save_team_models(&state, team_id, &req).await?;
    Ok(Json(build_team_models_status_json(&state, team_id, &saved, &saved_resolved, true).await))
}

async fn render_team_settings_json(state: &Arc<AppState>, team_id: Uuid) -> Result<Value, ApiError> {
    let team = state.metadata.get_team_by_id(team_id).await?.ok_or_else(|| ApiError::not_found("team not found"))?;
    let (stored_cfg, resolved_cfg, explicit) = resolve_team_model_config_pair(state, team_id).await?;
    let models_json = build_team_models_status_json(state, team_id, &stored_cfg, &resolved_cfg, explicit).await;
    Ok(json!({
        "team_id": team_id,
        "auto_join_domain": team.auto_join_domain,
        "models": models_json,
        "coordinator": state.metadata.get_coordinator_config(team_id).await?,
        "scribe": state.metadata.get_scribe_config(team_id).await?,
    }))
}

async fn get_team_settings(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(render_team_settings_json(&state, team_id).await?))
}

#[allow(clippy::too_many_arguments)]
fn apply_coordinator_config_patch(
    cfg: &mut CoordinatorConfig, enabled: Option<bool>, mode: Option<String>, mode_field: &str,
    prompt: Option<String>, trim_prompt: bool, max_targets: Option<i32>,
    min_confidence: Option<f64>, spawn_approval_required: Option<bool>,
    worker_skills: Option<Vec<biome_core::WorkerSkillSource>>, allow_local_skills: bool,
) -> Result<(), ApiError> {
    if let Some(v) = enabled { cfg.enabled = v; }
    if let Some(m) = mode {
        let norm = m.trim().to_lowercase();
        if !matches!(norm.as_str(), "fallback" | "always" | "disabled") {
            return Err(ApiError::bad_request(format!("{} must be `fallback`, `always`, or `disabled`", mode_field)));
        }
        cfg.llm_mode = norm;
    }
    if let Some(p) = prompt {
        let t = p.trim();
        cfg.system_prompt = if t.is_empty() { None } else if trim_prompt { Some(t.to_string()) } else { Some(p) };
    }
    if let Some(max_t) = max_targets { cfg.max_targets = max_t.clamp(1, 50); }
    if let Some(min_c) = min_confidence { cfg.min_confidence = min_c.clamp(0.0, 1.0); }
    if let Some(v) = spawn_approval_required { cfg.spawn_approval_required = v; }
    if let Some(sources) = worker_skills {
        cfg.worker_skills = crate::skills::validate_worker_skill_sources(&sources, allow_local_skills)
            .map_err(ApiError::bad_request)?;
    }
    cfg.updated_at = Utc::now();
    Ok(())
}

async fn update_team_settings(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
    Json(req): Json<UpdateTeamSettingsRequest>,
) -> JsonRes {
    let caller = require_team_manager(&state, team_id, user.id).await?;
    let validated_auto_join_domain = if let Some(ref raw_domain) = req.auto_join_domain {
        if caller.role != TeamRole::Owner {
            return Err(ApiError::forbidden("only team owners can configure auto_join_domain"));
        }
        let normalized = biome_core::normalize_org_domain(raw_domain).map_err(ApiError::bad_request)?;
        if !normalized.is_empty() && !state.config.allow_dev_auth {
            let caller_domain = user.email.split_once('@').map(|(_, d)| d.trim().to_ascii_lowercase());
            let verified_hd = user
                .hosted_domain
                .as_deref()
                .is_some_and(|hd| hd.eq_ignore_ascii_case(&normalized));
            if caller_domain.as_deref() != Some(normalized.as_str()) || !verified_hd {
                return Err(ApiError::forbidden(
                    "auto_join_domain must match the owner's verified Google Workspace domain",
                ));
            }
        }
        Some((!normalized.is_empty()).then_some(normalized))
    } else {
        None
    };

    if req.coordinator.is_some() || req.scribe.is_some() || req.embedding.is_some() {
        let model_req = UpdateTeamModelConfigRequest {
            coordinator: req.coordinator.clone(),
            scribe: req.scribe.clone(),
            embedding: req.embedding.clone(),
            ..Default::default()
        };
        apply_and_save_team_models(&state, team_id, &model_req).await?;
    }

    if req.coordinator_enabled.is_some()
        || req.coordinator_mode.is_some()
        || req.coordinator_prompt.is_some()
        || req.max_targets.is_some()
        || req.min_confidence.is_some()
        || req.spawn_approval_required.is_some()
        || req.worker_skills.is_some()
    {
        let allow_local_skills = state.config.local_data_dir.is_some();
        let mut coord = state.metadata.get_coordinator_config(team_id).await?;
        apply_coordinator_config_patch(
            &mut coord, req.coordinator_enabled, req.coordinator_mode, "coordinator_mode",
            req.coordinator_prompt, false, req.max_targets, req.min_confidence, req.spawn_approval_required,
            req.worker_skills, allow_local_skills,
        )?;
        state.metadata.upsert_coordinator_config(coord).await?;
    }

    if req.scribe_enabled.is_some() || req.scribe_auto_notes.is_some() || req.scribe_note_every.is_some() {
        let mut scribe = state.metadata.get_scribe_config(team_id).await?;
        if let Some(v) = req.scribe_enabled { scribe.enabled = v; }
        if let Some(v) = req.scribe_auto_notes { scribe.auto_write_notes = v; }
        if let Some(n) = req.scribe_note_every { scribe.note_every_n_turns = n.max(1); }
        scribe.updated_at = Utc::now();
        state.metadata.upsert_scribe_config(scribe).await?;
    }

    if let Some(domain_opt) = validated_auto_join_domain {
        state.metadata.update_team_auto_join_domain(team_id, domain_opt).await?;
    }

    Ok(Json(render_team_settings_json(&state, team_id).await?))
}

async fn verify_webhook_signature(
    state: &Arc<AppState>, team_id: Uuid, cfg: &biome_dsl::provider::WebhookSignatureConfig,
    headers: &HashMap<String, String>, body: &[u8],
) -> Result<(), ApiError> {
    let secret = if let Some(name) = trimmed_opt(cfg.secret_ref.as_deref()) {
        if crate::is_protected_secret_name(name) {
            return Err(ApiError::forbidden("webhook signature cannot reference protected internal secrets"));
        }
        resolve_team_secret(state, team_id, name).await.map_err(|_| {
            ApiError::internal(format!("team secret `{}` referenced by provider signature is not configured", name))
        })?
    } else {
        return Err(ApiError::internal("webhook signature secretRef is not configured"));
    };

    let provided = headers
        .get(&cfg.header.to_lowercase())
        .ok_or_else(|| ApiError::unauthorized(format!("missing signature header `{}`", cfg.header)))?;
    let stripped = match &cfg.prefix {
        Some(p) => provided.strip_prefix(p.as_str()).ok_or_else(|| ApiError::unauthorized("invalid signature prefix"))?,
        None => provided.as_str(),
    };

    match cfg.algorithm.as_str() {
        "token" => {
            if !constant_time_eq_bytes(stripped.as_bytes(), secret.as_bytes()) {
                return Err(ApiError::unauthorized("invalid webhook token"));
            }
            Ok(())
        }
        "hmac-sha256" => {
            let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).map_err(|e| ApiError::internal(e.to_string()))?;
            if let Some(ts_hdr) = trimmed_opt(cfg.timestamp_header.as_deref()) {
                let ts = headers.get(&ts_hdr.to_lowercase()).ok_or_else(|| {
                    ApiError::unauthorized(format!("missing signature timestamp header `{}`", ts_hdr))
                })?;
                if !state.config.allow_dev_auth {
                    let ts_unix = ts.trim().parse::<i64>()
                        .map_err(|_| ApiError::unauthorized("invalid signature timestamp"))?;
                    if Utc::now().timestamp().abs_diff(ts_unix) > 300 {
                        return Err(ApiError::unauthorized("webhook signature timestamp outside replay window"));
                    }
                }
                if let Some(ver) = trimmed_opt(cfg.signature_version.as_deref()) {
                    mac.update(ver.as_bytes());
                    mac.update(b":");
                    mac.update(ts.as_bytes());
                    mac.update(b":");
                } else {
                    mac.update(ts.as_bytes());
                    mac.update(b".");
                }
            }
            mac.update(body);
            let provided_bytes = hex::decode(stripped)
                .map_err(|_| ApiError::unauthorized("HMAC-SHA256 signature verification failed"))?;
            mac.verify_slice(&provided_bytes)
                .map_err(|_| ApiError::unauthorized("HMAC-SHA256 signature verification failed"))?;
            Ok(())
        }
        other => Err(ApiError::bad_request(format!("unsupported signature algorithm: {}", other))),
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DaemonIngestPayload {
    Batch { events: Vec<DaemonEventInput> },
    Single(DaemonEventInput),
}

async fn ingest_daemon_events(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(input): Json<DaemonIngestPayload>,
) -> CreatedJson {
    require_team_member(&state, team_id, user.id).await?;
    let batch = match input {
        DaemonIngestPayload::Batch { events } => {
            if events.len() > 100 {
                return Err(ApiError::bad_request("daemon ingest batch cannot exceed 100 events"));
            }
            events
        }
        DaemonIngestPayload::Single(ev) => vec![ev],
    };
    let mut ingested = Vec::with_capacity(batch.len());
    for item in batch {
        let now = Utc::now();
        ingested.push(
            emit_team_event(
                &state, team_id, "daemon", "local-daemon".into(), item.event_type, item.external_id,
                item.actor.unwrap_or_else(|| user.email.clone()), item.title, item.summary, item.tags,
                obj_or_empty(item.metadata), obj_or_empty(item.payload), item.occurred_at.unwrap_or(now), true,
            )
            .await?,
        );
    }
    Ok((StatusCode::CREATED, Json(json!({ "ingested": ingested.len(), "events": ingested }))))
}

#[derive(Deserialize)]
struct ListEventsQuery { provider: Option<String>, event_type: Option<String>, limit: Option<i64> }

async fn list_events(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<ListEventsQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let mut events = state.metadata.list_events(team_id, q.event_type.as_deref(), limit).await?;
    if let Some(prov) = q.provider.as_deref() {
        events.retain(|e| e.provider_slug == prov);
    }
    Ok(Json(json!({ "events": events })))
}

async fn get_event_with_payload(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, event_id)): Path<(Uuid, Uuid)>,
) -> JsonRes<BiomeEventWithPayload> {
    require_team_member(&state, team_id, user.id).await?;
    let event = state.metadata.get_event(team_id, event_id).await?.ok_or_else(|| ApiError::not_found("event not found"))?;
    let payload = get_json_blob(&state, team_id, &event.payload_blob_uri).await?;
    Ok(Json(BiomeEventWithPayload { event, payload }))
}

#[derive(Deserialize)]
struct SearchGetParams {
    q: String,
    provider: Option<String>,
    kind: Option<String>,
    event_type: Option<String>,
    tag: Option<String>,
    #[serde(default)]
    include_superseded: bool,
    limit: Option<usize>,
}

async fn search_biome_get(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<SearchGetParams>,
) -> JsonRes {
    execute_biome_search(
        &state,
        team_id,
        user.id,
        BiomeSearchQuery {
            query: q.q, provider: q.provider, kind: q.kind, event_type: q.event_type,
            tag: q.tag, include_superseded: q.include_superseded, limit: q.limit,
        },
    )
    .await
}

async fn search_biome_post(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<BiomeSearchQuery>,
) -> JsonRes {
    execute_biome_search(&state, team_id, user.id, req).await
}

async fn execute_biome_search(state: &Arc<AppState>, team_id: Uuid, user_id: Uuid, req: BiomeSearchQuery) -> JsonRes {
    require_team_member(state, team_id, user_id).await?;
    if req.query.trim().is_empty() {
        return Err(ApiError::bad_request("search query cannot be empty"));
    }
    let limit = req.limit.unwrap_or(20).max(1);
    let (hits, embedding_backend) = hybrid_search_team(
        state, team_id, &req.query, req.provider.as_deref(), req.kind.as_deref(),
        req.event_type.as_deref(), req.tag.as_deref(), req.include_superseded, limit,
    )
    .await?;
    Ok(Json(json!({
        "query": req.query, "provider": req.provider, "kind": req.kind,
        "embedding_backend": embedding_backend,
        "lexical_backend": state.lexical_scorer.backend_name(),
        "hits": hits,
    })))
}

async fn reindex_team_data(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let report = crate::reindex_team_embeddings(&state, team_id).await?;
    Ok(Json(report))
}

async fn upsert_hook(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<UpsertYamlSpecRequest>,
) -> CreatedJson<HookRecord> {
    require_team_manager(&state, team_id, user.id).await?;
    let parsed = HookSpec::from_yaml(&req.yaml).map_err(|e| ApiError::dsl(e.to_string()))?;
    let now = Utc::now();
    let saved = state
        .metadata
        .upsert_hook(HookRecord {
            id: Uuid::new_v4(), team_id, slug: parsed.metadata.slug, name: parsed.metadata.name,
            yaml_spec: req.yaml, enabled: req.enabled, created_by: user.id,
            created_at: now, updated_at: now,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn list_hooks(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "hooks": state.metadata.list_hooks(team_id).await? })))
}

async fn delete_hook(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    require_team_manager(&state, team_id, user.id).await?;
    state.metadata.delete_hook(team_id, &slug).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct LimitQuery { limit: Option<i64> }

async fn list_hook_executions(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<LimitQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "executions": state.metadata.list_hook_executions(team_id, q.limit.unwrap_or(50).clamp(1, 500)).await? })))
}

#[derive(Deserialize)]
struct PubSubPushQuery { token: Option<String> }

#[derive(Deserialize)]
struct PubSubPushRequest { message: PubSubPushMessage }

#[derive(Deserialize)]
struct PubSubPushMessage { data: String }

async fn verify_pubsub_push_auth(
    state: &Arc<AppState>, headers: &HeaderMap, query_token: Option<&str>,
) -> Result<(), ApiError> {
    if let Some(expected_token) = state.config.pubsub_push_token.as_deref().filter(|s| !s.is_empty()) {
        let candidate = query_token
            .or_else(|| headers.get("x-biome-push-token").and_then(|v| v.to_str().ok()))
            .ok_or_else(|| ApiError::unauthorized("missing Pub/Sub push token"))?;
        if !constant_time_eq_bytes(candidate.as_bytes(), expected_token.as_bytes()) {
            return Err(ApiError::unauthorized("invalid Pub/Sub push token"));
        }
        return Ok(());
    }
    Err(ApiError::unauthorized("Pub/Sub push authentication is not configured"))
}

async fn pubsub_push_handler(
    State(state): App, headers: HeaderMap, Query(q): Query<PubSubPushQuery>, Json(req): Json<PubSubPushRequest>,
) -> JsonRes {
    verify_pubsub_push_auth(&state, &headers, q.token.as_deref()).await?;
    let decoded = BASE64
        .decode(&req.message.data)
        .map_err(|e| ApiError::bad_request(format!("invalid base64 data: {}", e)))?;
    let envelope: PubSubEventEnvelope = serde_json::from_slice(&decoded)
        .map_err(|e| ApiError::bad_request(format!("invalid envelope JSON: {}", e)))?;
    let (hooks_executed, scribe_ran, coordinator_dispatches) = process_event_pipeline(&state, &envelope).await?;
    Ok(Json(json!({
        "processed": true, "hooks_executed": hooks_executed,
        "scribe_ran": scribe_ran, "coordinator_dispatches": coordinator_dispatches,
    })))
}

async fn record_turn_for_session(
    state: &Arc<AppState>, team_id: Uuid, user: &User, session: &AgentSession, turn_req: AppendSessionTurnRequest,
) -> Result<SessionTurn, ApiError> {
    let turn_number = match turn_req.turn_number {
        Some(n) => {
            if !(1..=1_000_000).contains(&n) {
                return Err(ApiError::bad_request("turn_number must be between 1 and 1000000"));
            }
            if let Some(existing) = state.metadata.get_session_turn(team_id, session.id, n).await? {
                return Ok(existing);
            }
            n
        }
        None => state.metadata.next_session_turn_number(team_id, session.id).await?,
    };
    let turn_payload = json!({
        "session_id": session.id, "session_key": session.session_key,
        "agent_name": session.agent_name, "harness": session.harness,
        "turn_number": turn_number, "role": turn_req.role,
        "prompt": turn_req.prompt, "response": turn_req.response,
        "content": turn_req.content, "metadata": turn_req.metadata,
    });
    let payload_bytes = serde_json::to_vec(&turn_payload).map_err(|e| ApiError::internal(e.to_string()))?;
    let (blob_uri, sha, size) = put_json_bytes_blob(
        state, team_id, &format!("sessions/{}/turns/{}.json", session.id, turn_number), &payload_bytes,
    )
    .await?;

    let now = Utc::now();
    let turn = SessionTurn {
        id: Uuid::new_v4(), session_id: session.id, team_id, turn_number, role: turn_req.role,
        content_blob_uri: blob_uri, content_sha256: sha, content_size_bytes: size,
        metadata: obj_or_empty(turn_req.metadata), created_at: now,
    };
    state.metadata.create_session_turn(turn.clone()).await?;

    let text_doc = format!(
        "{}\n{}\n{}",
        turn_req.prompt.as_deref().unwrap_or(""),
        turn_req.response.as_deref().unwrap_or(""),
        if turn_req.content.is_null() { String::new() } else { turn_req.content.to_string() }
    );
    index_session_turn_embedding(state, session, &turn, &text_doc).await?;

    let summary = truncate_chars(turn_req.response.as_deref().or(turn_req.prompt.as_deref()).unwrap_or(""), 200);
    emit_team_event(
        state, team_id, "session", format!("agent:{}", session.harness), "session.turn.recorded".into(),
        Some(format!("{}:{}", session.session_key, turn_number)), user.email.clone(),
        format!("{} turn #{}", session.agent_name, turn_number), summary,
        vec!["session".into(), session.harness.clone()],
        json!({ "session_id": session.id, "session_key": session.session_key, "harness": session.harness, "turn_number": turn_number }),
        turn_payload, now, false,
    )
    .await?;
    Ok(turn)
}

async fn sync_session_across_teams(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<SyncSessionTurnRequest>,
) -> CreatedJson {
    if req.session_key.trim().is_empty() {
        return Err(ApiError::bad_request("session_key is required"));
    }
    let target_team_ids: Vec<Uuid> = if req.team_ids.is_empty() {
        match user.default_team_id {
            Some(def_id) if state.metadata.get_membership(def_id, user.id).await?.is_some() => vec![def_id],
            _ => {
                let teams = state.metadata.list_user_teams(user.id).await?;
                if teams.len() == 1 {
                    vec![teams[0].team.id]
                } else {
                    return Err(ApiError::bad_request(
                        "explicit team_ids or default_team_id is required when you belong to multiple teams",
                    ));
                }
            }
        }
    } else {
        let mut seen = std::collections::HashSet::new();
        let mut deduped = Vec::new();
        for tid in &req.team_ids {
            if seen.insert(*tid) {
                if deduped.len() >= 20 {
                    return Err(ApiError::bad_request("sync cannot target more than 20 teams per request"));
                }
                require_team_member(&state, *tid, user.id).await?;
                deduped.push(*tid);
            }
        }
        deduped
    };

    let now = Utc::now();
    let mut results = Vec::with_capacity(target_team_ids.len());
    for team_id in target_team_ids {
        let mut merged_metadata = obj_or_empty(req.metadata.clone());
        if let Some(existing) = state.metadata.get_agent_session_by_key(team_id, &req.session_key).await? {
            if existing.owner_user_id != user.id {
                return Err(ApiError::forbidden("cannot overwrite another user's agent session"));
            }
            if let (Some(dst), Some(prev)) = (merged_metadata.as_object_mut(), existing.metadata.as_object()) {
                for (k, v) in prev {
                    if !v.is_null() && dst.get(k).map_or(true, |x| x.is_null()) {
                        dst.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        let session = state
            .metadata
            .upsert_agent_session(AgentSession {
                id: Uuid::new_v4(),
                team_id,
                owner_user_id: user.id,
                session_key: req.session_key.clone(),
                agent_name: req.agent_name.clone(),
                harness: req.harness.clone(),
                status: "active".into(),
                metadata: merged_metadata,
                created_at: now,
                last_seen_at: now,
            })
            .await?;

        let recorded_turn = match req.turn.clone() {
            Some(turn_req) => Some(record_turn_for_session(&state, team_id, &user, &session, turn_req).await?),
            None => None,
        };
        results.push(json!({ "team_id": team_id, "session": session, "turn": recorded_turn }));
    }
    Ok((StatusCode::CREATED, Json(json!({ "synced_teams": results.len(), "results": results }))))
}

#[derive(Deserialize)]
struct SessionUpdatesQuery {
    session_key: String,
    since: Option<String>,
    team_ids: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    include_raw_events: Option<bool>,
}

async fn get_session_updates(
    State(state): App, AuthUser(user): AuthUser, Query(q): Query<SessionUpdatesQuery>,
) -> JsonRes {
    let session_key = q.session_key.trim();
    if session_key.is_empty() {
        return Err(ApiError::bad_request("session_key is required"));
    }
    let since_dt = parse_rfc3339_opt(q.since.as_deref(), "invalid RFC3339 `since` timestamp")?;

    let target_team_ids: Vec<Uuid> = match trimmed_opt(q.team_ids.as_deref()) {
        Some(raw) => {
            let mut ids = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if ids.len() >= 20 {
                    return Err(ApiError::bad_request("team_ids cannot exceed 20 teams"));
                }
                let tid = Uuid::parse_str(part)
                    .map_err(|e| ApiError::bad_request(format!("invalid team UUID `{}`: {}", part, e)))?;
                if seen.insert(tid) {
                    require_team_member(&state, tid, user.id).await?;
                    ids.push(tid);
                }
            }
            ids
        }
        None => match user.default_team_id {
            Some(def_id) if state.metadata.get_membership(def_id, user.id).await?.is_some() => vec![def_id],
            _ => {
                let teams = state.metadata.list_user_teams(user.id).await?;
                if teams.len() == 1 { vec![teams[0].team.id] } else { Vec::new() }
            }
        },
    };

    let max_items = q.limit.unwrap_or(20).clamp(1, 100);
    let include_raw = q.include_raw_events.unwrap_or(false);
    let now = Utc::now();
    let (mut inbox_messages, mut team_events) = (Vec::new(), Vec::new());

    for team_id in target_team_ids {
        if let Some(session) = state.metadata.get_agent_session_by_key(team_id, session_key).await? {
            if session.owner_user_id != user.id {
                continue;
            }
            let before_count = inbox_messages.len();
            let mut first_title: Option<String> = None;
            for thread in state.metadata.list_threads(team_id, Some(session.id), 25).await? {
                for msg in state.metadata.list_thread_messages(team_id, thread.id).await? {
                    if msg.sender_session_id == Some(session.id) || since_dt.is_some_and(|c| msg.created_at <= c) {
                        continue;
                    }
                    if first_title.is_none() {
                        first_title = Some(thread.title.clone());
                    }
                    let content = get_text_blob(&state, team_id, &msg.content_blob_uri).await.unwrap_or_default();
                    inbox_messages.push(json!({
                        "team_id": team_id, "thread_id": thread.id, "thread_title": thread.title,
                        "message_id": msg.id, "sender_user_id": msg.sender_user_id,
                        "sender_session_id": msg.sender_session_id, "content": content,
                        "metadata": msg.metadata, "created_at": msg.created_at,
                    }));
                }
            }
            let delivered = inbox_messages.len().saturating_sub(before_count);
            if delivered > 0 {
                let label = session_stream_label(&session);
                let _ = state.metadata.create_event(BiomeEvent {
                    id: Uuid::new_v4(),
                    team_id,
                    source_kind: "hook".to_string(),
                    provider_slug: "biome-hook".to_string(),
                    event_type: "hook.context.injected".to_string(),
                    external_id: None,
                    actor: label,
                    title: format!("Injected {} update(s) via PreInvocation", delivered),
                    summary: first_title.unwrap_or_default(),
                    tags: vec!["hook".to_string(), "inject".to_string()],
                    payload_blob_uri: String::new(),
                    payload_sha256: String::new(),
                    payload_size_bytes: 0,
                    metadata: json!({ "session_key": session.session_key, "delivered": delivered }),
                    occurred_at: now,
                    ingested_at: now,
                }).await;
            }
        }

        for ev in state.metadata.list_events(team_id, None, 50).await? {
            if matches!(ev.source_kind.as_str(), "session" | "thread" | "hook") || since_dt.is_some_and(|c| ev.ingested_at <= c) {
                continue;
            }
            if !include_raw {
                let high_signal = matches!(ev.source_kind.as_str(), "coordinator" | "daemon")
                    || ev.event_type == "slack.mention"
                    || ev.tags.iter().any(|t| matches!(t.as_str(), "mention" | "urgent" | "alert" | "approval" | "budget"));
                if !high_signal { continue; }
            }
            team_events.push(json!({
                "team_id": team_id, "event_id": ev.id, "source_kind": ev.source_kind,
                "provider_slug": ev.provider_slug, "event_type": ev.event_type, "actor": ev.actor,
                "title": ev.title, "summary": ev.summary, "tags": ev.tags, "ingested_at": ev.ingested_at,
            }));
        }
    }

    inbox_messages.truncate(max_items);
    team_events.truncate(max_items);
    Ok(Json(json!({
        "session_key": session_key, "cursor": now.to_rfc3339(),
        "inbox_messages": inbox_messages, "team_events": team_events,
    })))
}

fn is_boilerplate_push_noise(item_kind: &str, title: &str, content: &str) -> bool {
    if item_kind != "event" {
        return false;
    }
    let t = title.trim();
    if !t.starts_with("Push to ") {
        return false;
    }
    let c = content.trim();
    c.is_empty() || c.eq_ignore_ascii_case(t) || c.len() <= t.len().saturating_add(4)
}

async fn resolve_recall_filter_target(
    state: &Arc<AppState>,
    team_id: Option<Uuid>,
) -> Option<(String, Option<String>, String)> {
    if !crate::models::allows_local_model_providers(state) {
        return None;
    }
    if let Some((url, model)) = crate::models::resolve_local_router_endpoint(&state.config) {
        let key = std::env::var("LOCAL_MODEL_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        return Some((url, key, model));
    }
    let tid = team_id?;
    let (resolved, _) = crate::models::resolve_effective_team_model_config(state, tid).await.ok()?;
    let norm = biome_core::normalize_model_provider(&resolved.coordinator_provider)?;
    if !matches!(norm, "local" | "ollama") {
        return None;
    }
    let base_raw = resolve_team_secret(state, tid, "LOCAL_MODEL_BASE_URL")
        .await
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("LOCAL_MODEL_BASE_URL").ok().filter(|s| !s.trim().is_empty()))?;
    let trimmed = base_raw.trim().trim_end_matches('/');
    let base_url = if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{}/v1", trimmed)
    };
    let key = resolve_team_secret(state, tid, "LOCAL_MODEL_API_KEY")
        .await
        .ok()
        .filter(|s| !s.trim().is_empty());
    Some((base_url, key, resolved.coordinator_model))
}

async fn recall_session_context(
    State(state): App, AuthUser(user): AuthUser, Json(req): Json<BiomeRecallRequest>,
) -> JsonRes {
    let session_key = req.session_key.trim();
    if session_key.is_empty() {
        return Err(ApiError::bad_request("session_key is required"));
    }
    let prompt = req.prompt.trim();
    let non_ws_chars = prompt.chars().filter(|c| !c.is_whitespace()).count();
    let word_count = prompt.split_whitespace().count();
    if prompt.is_empty() || (non_ws_chars < 18 && word_count < 4) {
        return Ok(Json(json!({
            "session_key": session_key,
            "embedding_backend": "skipped",
            "recall_filter": "skipped",
            "items": [],
        })));
    }

    let target_team_ids: Vec<Uuid> = if !req.team_ids.is_empty() {
        let mut ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for tid in &req.team_ids {
            if ids.len() >= 20 {
                return Err(ApiError::bad_request("team_ids cannot exceed 20 teams"));
            }
            if seen.insert(*tid) {
                require_team_member(&state, *tid, user.id).await?;
                ids.push(*tid);
            }
        }
        ids
    } else {
        match user.default_team_id {
            Some(def_id) if state.metadata.get_membership(def_id, user.id).await?.is_some() => vec![def_id],
            _ => {
                let teams = state.metadata.list_user_teams(user.id).await?;
                if teams.len() == 1 { vec![teams[0].team.id] } else { Vec::new() }
            }
        }
    };

    let limit = req.limit.unwrap_or(4).clamp(1, 8);
    let candidate_limit = limit.saturating_mul(4).clamp(12, 24);
    let exclude: std::collections::HashSet<Uuid> = req.exclude_item_ids.iter().copied().collect();
    let filter_target = resolve_recall_filter_target(&state, target_team_ids.first().copied()).await;
    let mut items: Vec<BiomeRecallItem> = Vec::new();
    let mut seen_content_keys: std::collections::HashSet<(String, String, String)> = std::collections::HashSet::new();
    let mut last_backend = String::new();

    for team_id in &target_team_ids {
        let (hits, backend) = hybrid_search_team(
            &state, *team_id, prompt, None, None, None, None, false, candidate_limit,
        )
        .await?;
        let threshold = req.min_score.map(|v| v.clamp(0.0, 1.0)).unwrap_or_else(|| {
            if backend == "local_hash" {
                0.20
            } else if filter_target.is_some() {
                0.42
            } else {
                0.56
            }
        });
        last_backend = backend;
        let mut per_session: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for hit in hits {
            if !hit.score.is_finite() || hit.score < threshold {
                continue;
            }
            if exclude.contains(&hit.item_id) {
                continue;
            }
            if hit.session_key.as_deref() == Some(session_key) {
                continue;
            }
            if matches!(hit.item_kind.as_str(), "session_turn" | "session_summary") {
                if let Some(ref sk) = hit.session_key {
                    let cnt = per_session.entry(sk.clone()).or_insert(0);
                    if *cnt >= 1 {
                        continue;
                    }
                    *cnt += 1;
                }
            }
            let content = match hit.item_kind.as_str() {
                "note" => match state.metadata.get_note(*team_id, hit.item_id).await.ok().flatten() {
                    Some(note) => {
                        let body = get_text_blob(&state, *team_id, &note.content_blob_uri).await.unwrap_or_default();
                        if body.trim().is_empty() { hit.snippet.clone() } else { truncate_chars(body.trim(), 1200) }
                    }
                    None => hit.snippet.clone(),
                },
                "session_summary" => match state.metadata.get_session_summary(*team_id, hit.item_id).await.ok().flatten() {
                    Some(s) if !s.summary.trim().is_empty() => truncate_chars(s.summary.trim(), 800),
                    _ => hit.snippet.clone(),
                },
                _ => truncate_chars(hit.snippet.trim(), 600),
            };
            if is_boilerplate_push_noise(&hit.item_kind, &hit.title, &content) {
                continue;
            }
            let dedup_key = (
                hit.item_kind.clone(),
                hit.title.trim().to_ascii_lowercase(),
                content.trim().to_ascii_lowercase(),
            );
            if !seen_content_keys.insert(dedup_key) {
                continue;
            }
            items.push(BiomeRecallItem {
                team_id: *team_id,
                item_kind: hit.item_kind,
                item_id: hit.item_id,
                provider_slug: hit.provider_slug,
                title: hit.title,
                content,
                tags: hit.tags,
                score: hit.score,
                session_key: hit.session_key,
                created_at: hit.created_at,
            });
        }
    }

    items.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| b.created_at.cmp(&a.created_at)));

    let recall_filter_mode = if let Some((router_base, router_key, router_model)) = filter_target {
        if items.is_empty() {
            format!("local:{}", router_model)
        } else {
            items.truncate(8);
            let candidates: Vec<crate::coordinator::RecallFilterCandidate> = items
                .iter()
                .map(|it| crate::coordinator::RecallFilterCandidate {
                    id: it.item_id.to_string(),
                    kind: it.item_kind.clone(),
                    session_key: it.session_key.clone(),
                    title: truncate_chars(&it.title, 200),
                    snippet: truncate_chars(&it.content, 480),
                    tags: it.tags.clone(),
                    score: (it.score * 100.0).round() / 100.0,
                })
                .collect();
            let timeout_ms = std::env::var("BIOME_RECALL_FILTER_TIMEOUT_MS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(4000);
            match crate::coordinator::filter_recall_candidates_via_local_router(
                &state.http_client,
                &router_base,
                router_key.as_deref(),
                &router_model,
                prompt,
                req.cwd.as_deref(),
                &candidates,
                timeout_ms,
            )
            .await
            {
                Ok(kept_ids) => {
                    let keep_set: std::collections::HashSet<String> = kept_ids.into_iter().collect();
                    items.retain(|it| keep_set.contains(&it.item_id.to_string()));
                    items.truncate(limit);
                    format!("local:{}", router_model)
                }
                Err(e) => {
                    tracing::warn!("local recall filter `{}` failed ({}); falling back to score threshold", router_model, e);
                    if req.min_score.is_none() && last_backend != "local_hash" {
                        items.retain(|it| it.score >= 0.56);
                    }
                    items.truncate(limit);
                    "fallback_threshold".to_string()
                }
            }
        }
    } else {
        items.truncate(limit);
        "threshold_only".to_string()
    };

    if let Some(first) = items.first() {
        let now = Utc::now();
        let actor = match state.metadata.get_agent_session_by_key(first.team_id, session_key).await.ok().flatten() {
            Some(s) => session_stream_label(&s),
            None => session_key.chars().take(16).collect(),
        };
        let summary = items.iter().take(3).map(|i| i.title.as_str()).collect::<Vec<_>>().join(", ");
        let _ = state.metadata.create_event(BiomeEvent {
            id: Uuid::new_v4(),
            team_id: first.team_id,
            source_kind: "hook".to_string(),
            provider_slug: "biome-hook".to_string(),
            event_type: "hook.context.recalled".to_string(),
            external_id: None,
            actor,
            title: format!("Auto-recalled {} item(s) on prompt", items.len()),
            summary: truncate_chars(&summary, 240),
            tags: vec!["hook".to_string(), "recall".to_string()],
            payload_blob_uri: String::new(),
            payload_sha256: String::new(),
            payload_size_bytes: 0,
            metadata: json!({
                "session_key": session_key,
                "recalled": items.len(),
                "recall_filter": recall_filter_mode,
            }),
            occurred_at: now,
            ingested_at: now,
        }).await;
    }

    Ok(Json(json!({
        "session_key": session_key,
        "embedding_backend": last_backend,
        "recall_filter": recall_filter_mode,
        "items": items,
    })))
}

async fn register_team_session(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<RegisterSessionRequest>,
) -> CreatedJson<AgentSession> {
    require_team_member(&state, team_id, user.id).await?;
    if req.session_key.trim().is_empty() {
        return Err(ApiError::bad_request("session_key is required"));
    }
    if let Some(existing) = state.metadata.get_agent_session_by_key(team_id, &req.session_key).await? {
        if existing.owner_user_id != user.id {
            return Err(ApiError::forbidden("cannot overwrite another user's agent session"));
        }
    }
    let now = Utc::now();
    let saved = state
        .metadata
        .upsert_agent_session(AgentSession {
            id: Uuid::new_v4(),
            team_id,
            owner_user_id: user.id,
            session_key: req.session_key,
            agent_name: req.agent_name,
            harness: req.harness,
            status: "active".into(),
            metadata: obj_or_empty(req.metadata),
            created_at: now,
            last_seen_at: now,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn list_team_sessions(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "sessions": state.metadata.list_agent_sessions(team_id).await? })))
}

async fn get_team_session(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, session_ref)): Path<(Uuid, String)>,
) -> JsonRes<AgentSessionWithTurns> {
    require_team_member(&state, team_id, user.id).await?;
    let session = resolve_team_session(&state, team_id, &session_ref).await?;
    let turn_rows = state.metadata.list_session_turns(team_id, session.id).await?;
    let mut turns = Vec::with_capacity(turn_rows.len());
    for turn in turn_rows {
        let content = get_json_blob(&state, team_id, &turn.content_blob_uri).await?;
        turns.push(SessionTurnWithContent { turn, content });
    }
    Ok(Json(AgentSessionWithTurns { session, turns }))
}

async fn append_team_session_turn(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, session_ref)): Path<(Uuid, String)>,
    Json(req): Json<AppendSessionTurnRequest>,
) -> CreatedJson<SessionTurn> {
    let caller = require_team_member(&state, team_id, user.id).await?;
    let session = resolve_team_session(&state, team_id, &session_ref).await?;
    if session.owner_user_id != user.id && !caller.role.can_manage_team() {
        return Err(ApiError::forbidden("cannot append turns to another user's session"));
    }
    Ok((StatusCode::CREATED, Json(record_turn_for_session(&state, team_id, &user, &session, req).await?)))
}

#[allow(clippy::too_many_arguments)]
async fn append_message_to_thread(
    state: &Arc<AppState>, team_id: Uuid, user: &User, thread: &Thread,
    sender_session_id: Option<Uuid>, content: &str, metadata: Value, thread_created: bool,
) -> Result<ThreadMessage, ApiError> {
    let msg_id = Uuid::new_v4();
    let (blob_uri, sha, size) =
        put_text_blob(state, team_id, &format!("threads/{}/messages/{}.md", thread.id, msg_id), content).await?;
    let now = Utc::now();
    let mut clean_meta = obj_or_empty(metadata);
    if let Some(atts) = clean_meta.get_mut("attachments").and_then(Value::as_array_mut) {
        for item in atts {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("local_path");
                obj.remove("reused_local");
            }
        }
    }
    let msg = ThreadMessage {
        id: msg_id, thread_id: thread.id, team_id, sender_user_id: user.id, sender_session_id,
        content_blob_uri: blob_uri, content_sha256: sha, content_size_bytes: size,
        metadata: clean_meta, created_at: now,
    };
    state.metadata.create_thread_message(msg.clone()).await?;
    state.metadata.touch_thread_updated(team_id, thread.id, now).await?;
    index_thread_message_embedding(state, thread, &msg, content).await?;

    let event_type = if thread_created { "thread.opened" } else { "thread.message.created" };
    let event_payload = json!({
        "thread_id": thread.id, "thread_title": thread.title, "message_id": msg.id,
        "sender_user_id": user.id, "sender_session_id": sender_session_id,
        "target_session_id": thread.target_session_id, "content_blob_uri": msg.content_blob_uri,
        "content": content,
    });
    emit_team_event(
        state, team_id, "thread", "threads".into(), event_type.into(), Some(msg.id.to_string()),
        user.email.clone(), thread.title.clone(), truncate_chars(content, 200), vec!["thread".into()],
        json!({
            "thread_id": thread.id, "message_id": msg.id, "from_session_id": sender_session_id,
            "target_session_id": thread.target_session_id, "thread_created": thread_created,
        }),
        event_payload, now, false,
    )
    .await?;
    Ok(msg)
}

async fn send_message_to_session(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, session_ref)): Path<(Uuid, String)>,
    Json(req): Json<SendSessionMessageRequest>,
) -> CreatedJson {
    let caller = require_team_member(&state, team_id, user.id).await?;
    if req.message.trim().is_empty() {
        return Err(ApiError::bad_request("message cannot be empty"));
    }
    let target = resolve_team_session(&state, team_id, &session_ref).await?;
    let from_session = match trimmed_opt(req.from_session.as_deref()) {
        Some(r) => {
            let s = resolve_team_session(&state, team_id, r).await?;
            if s.owner_user_id != user.id && !caller.role.can_manage_team() {
                return Err(ApiError::forbidden("cannot send messages as another user's session"));
            }
            Some(s)
        }
        None => state
            .metadata
            .list_agent_sessions(team_id)
            .await?
            .into_iter()
            .filter(|s| s.owner_user_id == user.id && s.id != target.id)
            .max_by_key(|s| s.last_seen_at),
    };
    let from_id = from_session.as_ref().map(|s| s.id);

    let existing_thread = if let Some(tid) = req.thread_id {
        let t = state.metadata.get_thread(team_id, tid).await?.ok_or_else(|| ApiError::not_found("thread not found"))?;
        if t.target_session_id != Some(target.id) && t.from_session_id != Some(target.id) {
            return Err(ApiError::bad_request("specified thread_id does not belong to target session"));
        }
        Some(t)
    } else if !req.new_thread {
        state.metadata.find_direct_thread(team_id, from_id, target.id).await?
    } else {
        None
    };

    if req.wake && target.owner_user_id != user.id && !caller.role.can_manage_team() {
        return Err(ApiError::forbidden("only the session owner or a team manager can wake this session"));
    }

    let (thread, thread_created) = match existing_thread {
        Some(t) => (t, false),
        None => {
            let now = Utc::now();
            let sender_label = from_session.as_ref().map(|fs| fs.agent_name.as_str()).unwrap_or(&user.display_name);
            let created = state
                .metadata
                .create_thread(Thread {
                    id: Uuid::new_v4(),
                    team_id,
                    title: req.title.unwrap_or_else(|| format!("{} -> {}", sender_label, target.agent_name)),
                    created_by_user_id: user.id,
                    from_session_id: from_id,
                    target_session_id: Some(target.id),
                    metadata: json!({}),
                    created_at: now,
                    updated_at: now,
                })
                .await?;
            (created, true)
        }
    };

    let msg = append_message_to_thread(
        &state, team_id, &user, &thread, from_id, &req.message, req.metadata, thread_created,
    )
    .await?;
    let woken = if req.wake && target.status == "active" {
        let coord_cfg = state.metadata.get_coordinator_config(team_id).await?;
        if !coord_cfg.enabled {
            false
        } else {
            match &state.coordinator_ext {
                Some(ext) => {
                    let wake_prompt = format!("{}\n\n{}", thread.title, req.message);
                    match ext.wake_session(&state, team_id, &target, &thread.title, &wake_prompt, None).await {
                        Ok(w) => w,
                        Err(e) => {
                            tracing::warn!(team_id = %team_id, session_key = %target.session_key, error = %e, "wake_session failed");
                            false
                        }
                    }
                }
                None => false,
            }
        }
    } else {
        false
    };
    Ok((StatusCode::CREATED, Json(json!({ "thread_created": thread_created, "thread": thread, "message": msg, "woken": woken }))))
}

async fn get_session_inbox(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, session_ref)): Path<(Uuid, String)>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let session = resolve_team_session(&state, team_id, &session_ref).await?;
    let threads = state.metadata.list_threads(team_id, Some(session.id), 50).await?;
    let mut populated = Vec::with_capacity(threads.len());
    for thread in threads {
        populated.push(load_thread_with_messages(&state, team_id, thread).await?);
    }
    Ok(Json(json!({ "session": session, "threads": populated })))
}

async fn resolve_owned_opt_session_id(
    state: &Arc<AppState>, team_id: Uuid, user_id: Uuid, can_manage: bool, raw: Option<&str>,
) -> Result<Option<Uuid>, ApiError> {
    let Some(r) = trimmed_opt(raw) else { return Ok(None) };
    let s = resolve_team_session(state, team_id, r).await?;
    if s.owner_user_id != user_id && !can_manage {
        return Err(ApiError::forbidden("cannot act as another user's session"));
    }
    Ok(Some(s.id))
}

async fn create_team_thread(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<CreateThreadRequest>,
) -> CreatedJson {
    let caller = require_team_member(&state, team_id, user.id).await?;
    if req.title.trim().is_empty() {
        return Err(ApiError::bad_request("thread title is required"));
    }
    let from_id = resolve_owned_opt_session_id(&state, team_id, user.id, caller.role.can_manage_team(), req.from_session.as_deref()).await?;
    let target_id = resolve_opt_session_id(&state, team_id, req.target_session.as_deref()).await?;
    let now = Utc::now();
    let thread = state
        .metadata
        .create_thread(Thread {
            id: Uuid::new_v4(),
            team_id,
            title: req.title,
            created_by_user_id: user.id,
            from_session_id: from_id,
            target_session_id: target_id,
            metadata: obj_or_empty(req.metadata),
            created_at: now,
            updated_at: now,
        })
        .await?;
    let first_message = match req.message.filter(|m| !m.trim().is_empty()) {
        Some(text) => Some(append_message_to_thread(&state, team_id, &user, &thread, from_id, &text, json!({}), true).await?),
        None => None,
    };
    Ok((StatusCode::CREATED, Json(json!({ "thread": thread, "message": first_message }))))
}

#[derive(Deserialize)]
struct ListThreadsQuery { session: Option<String>, limit: Option<i64> }

async fn list_team_threads(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<ListThreadsQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let session_id = resolve_opt_session_id(&state, team_id, q.session.as_deref()).await?;
    Ok(Json(json!({ "threads": state.metadata.list_threads(team_id, session_id, q.limit.unwrap_or(50).clamp(1, 500)).await? })))
}

async fn get_team_thread(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, thread_id)): Path<(Uuid, Uuid)>,
) -> JsonRes<ThreadWithMessages> {
    require_team_member(&state, team_id, user.id).await?;
    let thread = state.metadata.get_thread(team_id, thread_id).await?.ok_or_else(|| ApiError::not_found("thread not found"))?;
    Ok(Json(load_thread_with_messages(&state, team_id, thread).await?))
}

async fn post_thread_message(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, thread_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PostThreadMessageRequest>,
) -> CreatedJson<ThreadMessage> {
    let caller = require_team_member(&state, team_id, user.id).await?;
    if req.message.trim().is_empty() {
        return Err(ApiError::bad_request("message cannot be empty"));
    }
    let thread = state.metadata.get_thread(team_id, thread_id).await?.ok_or_else(|| ApiError::not_found("thread not found"))?;
    let from_id = resolve_owned_opt_session_id(&state, team_id, user.id, caller.role.can_manage_team(), req.from_session.as_deref()).await?;
    let msg = append_message_to_thread(&state, team_id, &user, &thread, from_id, &req.message, req.metadata, false).await?;
    Ok((StatusCode::CREATED, Json(msg)))
}

async fn get_scribe_config(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes<ScribeConfig> {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(state.metadata.get_scribe_config(team_id).await?))
}

async fn update_scribe_config(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<UpdateScribeConfigRequest>,
) -> JsonRes<ScribeConfig> {
    require_team_manager(&state, team_id, user.id).await?;
    let saved = state
        .metadata
        .upsert_scribe_config(ScribeConfig {
            team_id,
            enabled: req.enabled,
            auto_write_notes: req.auto_write_notes,
            note_every_n_turns: req.note_every_n_turns.max(1),
            updated_at: Utc::now(),
        })
        .await?;
    Ok(Json(saved))
}

async fn list_scribe_summaries(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<LimitQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "summaries": state.metadata.list_session_summaries(team_id, q.limit.unwrap_or(50).clamp(1, 500)).await? })))
}

async fn get_session_scribe_summary(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, session_ref)): Path<(Uuid, String)>,
) -> JsonRes<SessionSummary> {
    require_team_member(&state, team_id, user.id).await?;
    let session = resolve_team_session(&state, team_id, &session_ref).await?;
    Ok(Json(
        state
            .metadata
            .get_session_summary(team_id, session.id)
            .await?
            .ok_or_else(|| ApiError::not_found("session summary not found"))?,
    ))
}

#[derive(Deserialize)]
struct TriggerScribeBody {
    #[serde(default)]
    write_note: bool,
}

async fn trigger_session_scribe(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, session_ref)): Path<(Uuid, String)>,
    body: Option<Json<TriggerScribeBody>>,
) -> JsonRes<SessionSummary> {
    require_team_member(&state, team_id, user.id).await?;
    let session = resolve_team_session(&state, team_id, &session_ref).await?;
    Ok(Json(run_scribe_for_session(&state, team_id, session.id, body.map(|b| b.write_note).unwrap_or(true)).await?))
}

async fn upsert_coordinator_rule(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<UpsertYamlSpecRequest>,
) -> CreatedJson<CoordinatorRuleRecord> {
    require_team_manager(&state, team_id, user.id).await?;
    let parsed = CoordinatorRuleSpec::from_yaml(&req.yaml).map_err(|e| ApiError::dsl(e.to_string()))?;
    let now = Utc::now();
    let saved = state
        .metadata
        .upsert_coordinator_rule(CoordinatorRuleRecord {
            id: Uuid::new_v4(), team_id, slug: parsed.metadata.slug, name: parsed.metadata.name,
            yaml_spec: req.yaml, enabled: req.enabled, created_by: user.id,
            created_at: now, updated_at: now,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn list_coordinator_rules(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "rules": state.metadata.list_coordinator_rules(team_id).await? })))
}

async fn delete_coordinator_rule(
    State(state): App, AuthUser(user): AuthUser, Path((team_id, slug)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    require_team_manager(&state, team_id, user.id).await?;
    state.metadata.delete_coordinator_rule(team_id, &slug).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_coordinator_dispatches(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<LimitQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    Ok(Json(json!({ "dispatches": state.metadata.list_coordinator_dispatches(team_id, q.limit.unwrap_or(50).clamp(1, 500)).await? })))
}

async fn get_coordinator_config(State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let cfg = state.metadata.get_coordinator_config(team_id).await?;
    Ok(Json(json!({ "backend": state.coordinator.backend_name(), "config": cfg })))
}

async fn update_coordinator_config(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>,
    Json(req): Json<UpdateCoordinatorConfigRequest>,
) -> JsonRes {
    require_team_manager(&state, team_id, user.id).await?;
    let allow_local_skills = state.config.local_data_dir.is_some();
    let mut cfg = state.metadata.get_coordinator_config(team_id).await?;
    apply_coordinator_config_patch(
        &mut cfg, req.enabled, req.llm_mode, "llm_mode", req.system_prompt, true,
        req.max_targets, req.min_confidence, req.spawn_approval_required,
        req.worker_skills, allow_local_skills,
    )?;
    let saved = state.metadata.upsert_coordinator_config(cfg).await?;
    Ok(Json(json!({ "backend": state.coordinator.backend_name(), "config": saved })))
}

#[derive(Deserialize)]
struct DryRunDecideRequest {
    #[serde(default = "default_provider_source")]
    source_kind: String,
    #[serde(default = "default_dryrun_provider")]
    provider_slug: String,
    event_type: String,
    #[serde(default)]
    actor: Option<String>,
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    metadata: Value,
}

fn default_provider_source() -> String { "provider".into() }
fn default_dryrun_provider() -> String { "dry-run".into() }

async fn decide_coordinator_event(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Json(req): Json<DryRunDecideRequest>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let now = Utc::now();
    let synthetic_event = BiomeEvent {
        id: Uuid::new_v4(), team_id, source_kind: req.source_kind,
        provider_slug: req.provider_slug, event_type: req.event_type, external_id: None,
        actor: req.actor.unwrap_or_else(|| user.email.clone()), title: req.title,
        summary: req.summary, tags: req.tags, payload_blob_uri: String::new(),
        payload_sha256: String::new(), payload_size_bytes: 0, metadata: req.metadata,
        occurred_at: now, ingested_at: now,
    };
    let (backend, decision) = decide_for_team_event(&state, team_id, &synthetic_event, &req.payload).await?;
    Ok(Json(json!({
        "backend": backend, "decision": decision.decision, "reasoning": decision.reasoning,
        "routes": decision.routes, "spawns": decision.spawns,
    })))
}

fn strip_markdown_file_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_bracket_rel) = text[i + 1..].find("](file://") {
                let (label_start, label_end) = (i + 1, i + 1 + close_bracket_rel);
                let url_start = label_end + 2;
                if let Some(close_paren_rel) = text[url_start..].find(')') {
                    out.push_str(&text[label_start..label_end]);
                    i = url_start + close_paren_rel + 1;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_stream_line(text: &str, max_chars: usize) -> String {
    let cleaned: String = strip_markdown_file_links(text).split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = truncate_chars(&cleaned, max_chars);
    if cleaned.chars().count() > max_chars { out.push_str("..."); }
    out
}

#[allow(clippy::too_many_arguments)]
fn stream_item(
    id: Uuid, team_id: Uuid, kind: &str, actor: impl Into<String>, title: impl Into<String>,
    summary: String, session_key: Option<String>, created_at: DateTime<Utc>,
) -> (DateTime<Utc>, Value) {
    (
        created_at,
        json!({
            "id": id, "team_id": team_id, "kind": kind, "actor": actor.into(), "title": title.into(),
            "summary": summary, "session_key": session_key, "target_session_key": null, "created_at": created_at,
        }),
    )
}

fn session_stream_label(s: &AgentSession) -> String {
    if let Some(cwd) = s.metadata.get("cwd").and_then(|v| v.as_str()) {
        if let Some(name) = std::path::Path::new(cwd).file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return format!("{} · {}", s.harness, name);
            }
        }
    }
    format!("{} ({})", s.harness, truncate_chars(&s.session_key, 8))
}

#[derive(Debug, Deserialize)]
struct TeamStreamQuery { since: Option<String>, limit: Option<usize> }

async fn get_team_stream(
    State(state): App, AuthUser(user): AuthUser, Path(team_id): Path<Uuid>, Query(q): Query<TeamStreamQuery>,
) -> JsonRes {
    require_team_member(&state, team_id, user.id).await?;
    let since_dt = parse_rfc3339_opt(q.since.as_deref(), "invalid RFC3339 `since`")?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let now = Utc::now();
    let mut items = Vec::new();
    let after_since = |ts: DateTime<Utc>| since_dt.map_or(true, |c| ts > c);

    let all_sessions = state.metadata.list_agent_sessions(team_id).await?;
    let mut session_labels_by_id = HashMap::new();
    let mut session_labels_by_key = HashMap::new();
    for s in &all_sessions {
        let label = session_stream_label(s);
        session_labels_by_id.insert(s.id, label.clone());
        session_labels_by_key.insert(s.session_key.clone(), label);
    }

    for s in all_sessions {
        if after_since(s.created_at) {
            let label = session_stream_label(&s);
            let summary = s.metadata.get("cwd").and_then(|v| v.as_str()).unwrap_or(&s.harness).to_string();
            items.push(stream_item(
                s.id, team_id, "session", label,
                "Session joined", summary, Some(s.session_key), s.created_at,
            ));
        }
    }

    for n in state.metadata.list_notes(team_id, None, false, limit as i64).await? {
        if after_since(n.created_at) {
            let kind = if n.author_kind == "scribe" { "scribe" } else { "note" };
            items.push(stream_item(
                n.id, team_id, kind, n.author_kind, n.title,
                collapse_stream_line(&n.summary.unwrap_or_default(), 100), None, n.created_at,
            ));
        }
    }

    for ev in state.metadata.list_events(team_id, None, limit as i64).await? {
        if after_since(ev.ingested_at) {
            let kind = match ev.event_type.as_str() {
                "session.turn.recorded" => "turn",
                "scribe.session.summarized" => "scribe",
                "hook.context.injected" => "inject",
                t if t.starts_with("coordinator.") => "route",
                _ => "event",
            };
            let session_key = ev.metadata.get("session_key").and_then(|v| v.as_str()).map(str::to_string);
            let actor = if kind == "inject" {
                let a = if ev.actor.trim().is_empty() { "session" } else { ev.actor.trim() };
                format!("hook -> {}", a)
            } else if kind == "turn" {
                session_key.as_deref()
                    .and_then(|k| session_labels_by_key.get(k))
                    .cloned()
                    .unwrap_or_else(|| ev.provider_slug.strip_prefix("agent:").unwrap_or(&ev.provider_slug).to_string())
            } else if !ev.actor.trim().is_empty() {
                format!("{} · @{}", ev.provider_slug, ev.actor.trim().trim_start_matches('@'))
            } else {
                format!("{}/{}", ev.provider_slug, ev.event_type)
            };
            items.push(stream_item(
                ev.id, team_id, kind, actor, ev.title,
                collapse_stream_line(&ev.summary, 100), session_key, ev.ingested_at,
            ));
        }
    }

    for th in state.metadata.list_threads(team_id, None, limit as i64).await? {
        for m in state.metadata.list_thread_messages(team_id, th.id).await? {
            if after_since(m.created_at) {
                let text = get_text_blob(&state, team_id, &m.content_blob_uri).await.unwrap_or_default();
                let is_coord = m.metadata.get("routed_by").and_then(|v| v.as_str()) == Some("coordinator")
                    || m.metadata.get("source").and_then(|v| v.as_str()).is_some_and(|s| s.contains("coordinator"))
                    || th.title.starts_with("Coordinator:");
                let target_label = th.target_session_id
                    .and_then(|id| session_labels_by_id.get(&id))
                    .cloned();
                let actor = match (is_coord, target_label) {
                    (true, Some(lbl)) => format!("coordinator -> {}", lbl),
                    (true, None) => "coordinator".to_string(),
                    (false, Some(lbl)) => format!("thread -> {}", lbl),
                    (false, None) => "thread".to_string(),
                };
                items.push(stream_item(
                    m.id, team_id, if is_coord { "route" } else { "message" },
                    actor, th.title.clone(),
                    collapse_stream_line(&text, 100), None, m.created_at,
                ));
            }
        }
    }

    items.sort_by_key(|(ts, _)| *ts);
    if items.len() > limit {
        items = items.split_off(items.len() - limit);
    }
    let cursor = items
        .last()
        .map(|(ts, _)| ts.to_rfc3339())
        .or_else(|| q.since.clone())
        .unwrap_or_else(|| now.to_rfc3339());
    let json_items: Vec<Value> = items.into_iter().map(|(_, v)| v).collect();
    Ok(Json(json!({ "team_id": team_id, "cursor": cursor, "items": json_items })))
}
