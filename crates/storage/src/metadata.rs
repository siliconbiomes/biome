use crate::embeddings::{cosine_similarity, format_pgvector_literal};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use biome_core::{
    has_keep_tag, AgentAnalysis, AgentSession, ApiTokenRecord, BiomeEmbeddingRecord, BiomeError,
    BiomeEvent, BiomeResult, BiomeSearchHit, CliAuthSessionRecord, CompactionOutcome,
    CompactionPlan, CompactionReport, CoordinatorConfig, CoordinatorDispatch,
    CoordinatorRuleRecord, HookExecution, HookRecord, Note, NoteAttachment, OnlineTeamMember,
    ProviderRecord, ScribeConfig, SessionSummary, SessionTurn, Team, TeamInvite, TeamMemberInfo,
    TeamMembership, TeamModelConfig, TeamRole, TeamSecretMetadata, TeamSecretRecord, TeamWithRole,
    Thread, ThreadMessage, User, KEEP_TAG,
};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

#[async_trait]
pub trait MetadataStore: Send + Sync {
    async fn upsert_google_user(&self, google_sub: &str, email: &str, display_name: &str, avatar_url: Option<&str>, hosted_domain: Option<&str>) -> BiomeResult<User>;
    async fn get_user_by_id(&self, id: Uuid) -> BiomeResult<Option<User>>;
    async fn get_user_by_email(&self, email: &str) -> BiomeResult<Option<User>>;
    async fn set_user_default_team(&self, user_id: Uuid, team_id: Option<Uuid>) -> BiomeResult<User>;
    async fn set_user_preferred_harness(&self, user_id: Uuid, preferred_harness: Option<&str>) -> BiomeResult<User>;
    async fn record_user_presence(&self, user_id: Uuid, preferred_harness: Option<&str>, available_harnesses: &[String], hostname: Option<&str>, workspace_paths: &[String]) -> BiomeResult<User>;
    async fn list_online_team_members(&self, team_id: Uuid, online_since: DateTime<Utc>) -> BiomeResult<Vec<OnlineTeamMember>>;

    async fn create_api_token(&self, record: ApiTokenRecord) -> BiomeResult<ApiTokenRecord>;
    async fn find_user_by_token_hash(&self, token_hash: &str) -> BiomeResult<Option<User>>;

    async fn create_team(&self, team: Team) -> BiomeResult<Team>;
    async fn get_team_by_id(&self, team_id: Uuid) -> BiomeResult<Option<Team>>;
    async fn update_team_auto_join_domain(&self, team_id: Uuid, domain: Option<String>) -> BiomeResult<Team>;
    async fn find_teams_by_auto_join_domain(&self, domain: &str) -> BiomeResult<Vec<Team>>;
    async fn create_team_invite(&self, invite: TeamInvite) -> BiomeResult<TeamInvite>;
    async fn list_team_invites(&self, team_id: Uuid) -> BiomeResult<Vec<TeamInvite>>;
    async fn revoke_team_invite(&self, team_id: Uuid, code: &str) -> BiomeResult<bool>;
    async fn redeem_team_invite(&self, code: &str, user_id: Uuid) -> BiomeResult<(Team, TeamRole)>;
    async fn upsert_membership(&self, membership: TeamMembership) -> BiomeResult<TeamMembership>;
    async fn remove_membership(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<()>;
    async fn is_member_removed(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<bool>;
    async fn get_membership(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<Option<TeamMembership>>;
    async fn list_user_teams(&self, user_id: Uuid) -> BiomeResult<Vec<TeamWithRole>>;
    async fn list_team_members(&self, team_id: Uuid) -> BiomeResult<Vec<TeamMemberInfo>>;

    async fn create_note(&self, note: Note) -> BiomeResult<Note>;
    async fn get_note(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Option<Note>>;
    async fn delete_note(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Option<Vec<String>>>;
    async fn list_notes(&self, team_id: Uuid, tag: Option<&str>, include_superseded: bool, limit: i64) -> BiomeResult<Vec<Note>>;
    async fn mark_note_superseded(&self, team_id: Uuid, old_note_id: Uuid, new_note_id: Uuid, superseded_at: DateTime<Utc>) -> BiomeResult<()>;
    async fn create_attachment(&self, att: NoteAttachment) -> BiomeResult<NoteAttachment>;
    async fn list_attachments(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Vec<NoteAttachment>>;
    async fn get_attachment(&self, team_id: Uuid, note_id: Uuid, attachment_id: Uuid) -> BiomeResult<Option<NoteAttachment>>;

    async fn upsert_provider(&self, provider: ProviderRecord) -> BiomeResult<ProviderRecord>;
    async fn get_provider_by_slug(&self, team_id: Uuid, slug: &str) -> BiomeResult<Option<ProviderRecord>>;
    async fn list_providers(&self, team_id: Uuid) -> BiomeResult<Vec<ProviderRecord>>;
    async fn list_all_poll_providers(&self) -> BiomeResult<Vec<ProviderRecord>>;
    async fn delete_provider(&self, team_id: Uuid, slug: &str) -> BiomeResult<()>;

    async fn upsert_hook(&self, hook: HookRecord) -> BiomeResult<HookRecord>;
    async fn list_hooks(&self, team_id: Uuid) -> BiomeResult<Vec<HookRecord>>;
    async fn delete_hook(&self, team_id: Uuid, slug: &str) -> BiomeResult<()>;

    async fn create_event(&self, event: BiomeEvent) -> BiomeResult<BiomeEvent>;
    async fn find_duplicate_event(&self, team_id: Uuid, provider_slug: &str, event_type: &str, external_id: Option<&str>, payload_sha256: &str) -> BiomeResult<Option<BiomeEvent>>;
    async fn get_event(&self, team_id: Uuid, event_id: Uuid) -> BiomeResult<Option<BiomeEvent>>;
    async fn list_events(&self, team_id: Uuid, event_type: Option<&str>, limit: i64) -> BiomeResult<Vec<BiomeEvent>>;
    async fn list_provider_events_for_thread(&self, team_id: Uuid, provider_slug: &str, channel: &str, thread_ts: &str, limit: i64) -> BiomeResult<Vec<BiomeEvent>>;
    async fn record_hook_execution(&self, exec: HookExecution) -> BiomeResult<HookExecution>;
    async fn list_hook_executions(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<HookExecution>>;

    async fn upsert_embedding(&self, record: BiomeEmbeddingRecord) -> BiomeResult<()>;
    async fn purge_expired_embeddings(&self, team_id: Option<Uuid>, now: chrono::DateTime<Utc>) -> BiomeResult<u64>;
    async fn search_embeddings(&self, team_id: Uuid, query_embedding: &[f64], provider: Option<&str>, kind: Option<&str>, event_type: Option<&str>, tag: Option<&str>, include_superseded: bool, limit: usize) -> BiomeResult<Vec<BiomeSearchHit>>;

    async fn upsert_agent_session(&self, session: AgentSession) -> BiomeResult<AgentSession>;
    async fn get_agent_session_by_id(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Option<AgentSession>>;
    async fn get_agent_session_by_key(&self, team_id: Uuid, session_key: &str) -> BiomeResult<Option<AgentSession>>;
    async fn list_agent_sessions(&self, team_id: Uuid) -> BiomeResult<Vec<AgentSession>>;
    async fn next_session_turn_number(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<i32>;
    async fn create_session_turn(&self, turn: SessionTurn) -> BiomeResult<SessionTurn>;
    async fn list_session_turns(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Vec<SessionTurn>>;
    async fn get_session_turn(&self, team_id: Uuid, session_id: Uuid, turn_number: i32) -> BiomeResult<Option<SessionTurn>>;

    async fn create_thread(&self, thread: Thread) -> BiomeResult<Thread>;
    async fn get_thread(&self, team_id: Uuid, thread_id: Uuid) -> BiomeResult<Option<Thread>>;
    async fn find_direct_thread(&self, team_id: Uuid, from_session_id: Option<Uuid>, target_session_id: Uuid) -> BiomeResult<Option<Thread>>;
    async fn touch_thread_updated(&self, team_id: Uuid, thread_id: Uuid, updated_at: DateTime<Utc>) -> BiomeResult<()>;
    async fn list_threads(&self, team_id: Uuid, session_id: Option<Uuid>, limit: i64) -> BiomeResult<Vec<Thread>>;
    async fn create_thread_message(&self, msg: ThreadMessage) -> BiomeResult<ThreadMessage>;
    async fn list_thread_messages(&self, team_id: Uuid, thread_id: Uuid) -> BiomeResult<Vec<ThreadMessage>>;

    async fn get_scribe_config(&self, team_id: Uuid) -> BiomeResult<ScribeConfig>;
    async fn upsert_scribe_config(&self, cfg: ScribeConfig) -> BiomeResult<ScribeConfig>;
    async fn upsert_session_summary(&self, summary: SessionSummary) -> BiomeResult<SessionSummary>;
    async fn get_session_summary(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Option<SessionSummary>>;
    async fn list_session_summaries(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<SessionSummary>>;

    async fn get_coordinator_config(&self, team_id: Uuid) -> BiomeResult<CoordinatorConfig>;
    async fn upsert_coordinator_config(&self, cfg: CoordinatorConfig) -> BiomeResult<CoordinatorConfig>;
    async fn get_team_model_config(&self, team_id: Uuid) -> BiomeResult<Option<TeamModelConfig>>;
    async fn upsert_team_model_config(&self, cfg: TeamModelConfig) -> BiomeResult<TeamModelConfig>;
    async fn upsert_coordinator_rule(&self, rule: CoordinatorRuleRecord) -> BiomeResult<CoordinatorRuleRecord>;
    async fn list_coordinator_rules(&self, team_id: Uuid) -> BiomeResult<Vec<CoordinatorRuleRecord>>;
    async fn delete_coordinator_rule(&self, team_id: Uuid, slug: &str) -> BiomeResult<()>;
    async fn record_coordinator_dispatch(&self, dispatch: CoordinatorDispatch) -> BiomeResult<CoordinatorDispatch>;
    async fn list_coordinator_dispatches(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<CoordinatorDispatch>>;

    async fn upsert_team_secret(&self, secret: TeamSecretRecord) -> BiomeResult<TeamSecretMetadata>;
    async fn get_team_secret(&self, team_id: Uuid, name: &str) -> BiomeResult<Option<TeamSecretRecord>>;
    async fn list_team_secrets(&self, team_id: Uuid) -> BiomeResult<Vec<TeamSecretMetadata>>;
    async fn delete_team_secret(&self, team_id: Uuid, name: &str) -> BiomeResult<()>;

    async fn create_cli_auth_session(&self, session: CliAuthSessionRecord) -> BiomeResult<()>;
    async fn is_cli_auth_session_pending(&self, session_id: Uuid) -> BiomeResult<bool>;
    async fn complete_cli_auth_session(&self, session_id: Uuid, auth_token: &str, user: &User) -> BiomeResult<bool>;
    async fn poll_cli_auth_session(&self, session_id: Uuid, poll_token_hash: &str) -> BiomeResult<Option<CliAuthSessionRecord>>;

    async fn list_all_team_ids(&self) -> BiomeResult<Vec<Uuid>>;
    async fn set_note_keep(&self, team_id: Uuid, note_id: Uuid, keep: bool) -> BiomeResult<Note>;
    async fn compact_team(&self, team_id: Uuid, plan: &CompactionPlan) -> BiomeResult<CompactionOutcome>;
}

enum EventCompactionDecision { KeepByProvider, KeepRecent, Prune }
enum NoteCompactionDecision { KeepActive, KeepByTag, Prune }

fn safe_duration_secs(secs: i64) -> chrono::Duration {
    let clamped = secs.clamp(0, biome_core::MAX_RETENTION_SECONDS);
    chrono::Duration::try_seconds(clamped).unwrap_or(chrono::Duration::zero())
}

fn apply_keep_tag(tags: &mut Vec<String>, keep: bool) {
    tags.retain(|t| !t.trim().eq_ignore_ascii_case(KEEP_TAG));
    if keep {
        tags.push(KEEP_TAG.to_string());
    }
}

fn event_compaction_decision(provider_slug: &str, ingested_at: DateTime<Utc>, plan: &CompactionPlan) -> EventCompactionDecision {
    let ttl_seconds = match plan.provider_retention_days.get(provider_slug) {
        Some(&0) => return EventCompactionDecision::KeepByProvider,
        Some(&days) if !plan.override_provider_retention => (days as i64).saturating_mul(86_400),
        _ => plan.event_retention_seconds.max(0),
    };
    let expired = ingested_at
        .checked_add_signed(safe_duration_secs(ttl_seconds))
        .is_some_and(|exp| exp <= plan.now);
    if expired {
        EventCompactionDecision::Prune
    } else {
        EventCompactionDecision::KeepRecent
    }
}

fn note_compaction_decision(note: &Note, plan: &CompactionPlan) -> NoteCompactionDecision {
    let is_bundle = note.metadata.get("message_attachment_bundle").and_then(|v| v.as_bool()) == Some(true);
    let grace = safe_duration_secs(plan.note_grace_seconds);
    let bundle_ttl = safe_duration_secs(plan.attachment_bundle_retention_seconds);
    let expired_valid_until = note.valid_until.is_some_and(|v| v.checked_add_signed(grace).is_some_and(|e| e <= plan.now));
    let expired_superseded = note.superseded_by_note_id.is_some()
        && note.updated_at.checked_add_signed(grace).is_some_and(|e| e <= plan.now);
    let expired_bundle = is_bundle && note.created_at.checked_add_signed(bundle_ttl).is_some_and(|e| e <= plan.now);
    if expired_valid_until || expired_superseded || expired_bundle {
        if has_keep_tag(&note.tags) { NoteCompactionDecision::KeepByTag } else { NoteCompactionDecision::Prune }
    } else {
        NoteCompactionDecision::KeepActive
    }
}

const USER_COLS: &str = "id, google_sub, email, display_name, avatar_url, default_team_id, preferred_harness, hosted_domain, last_online_at, created_at";
const USER_COLS_U: &str = "u.id, u.google_sub, u.email, u.display_name, u.avatar_url, u.default_team_id, u.preferred_harness, u.hosted_domain, u.last_online_at, u.created_at";
const TEAM_COLS: &str = "id, slug, name, description, auto_join_domain, created_by, created_at";
const INVITE_COLS: &str = "id, team_id, code, role, max_uses, uses_count, created_by, expires_at, revoked_at, created_at";
const NOTE_COLS: &str = "id, team_id, author_id, author_kind, title, summary, tags, content_blob_uri, content_sha256, content_size_bytes, parent_note_id, supersedes_note_id, superseded_by_note_id, valid_until, metadata, created_at, updated_at";
const ATT_COLS: &str = "id, note_id, team_id, filename, content_type, blob_uri, sha256, size_bytes, uploaded_by, created_at";
const PROV_COLS: &str = "id, team_id, slug, name, source_type, yaml_spec, enabled, created_by, created_at, updated_at";
const HOOK_COLS: &str = "id, team_id, slug, name, yaml_spec, enabled, created_by, created_at, updated_at";
const HOOK_EXEC_COLS: &str = "id, hook_id, hook_slug, team_id, event_id, status, actions_run, error, executed_at";
const EVENT_COLS: &str = "id, team_id, source_kind, provider_slug, event_type, external_id, actor, title, summary, tags, payload_blob_uri, payload_sha256, payload_size_bytes, metadata, occurred_at, ingested_at";
const SESS_COLS: &str = "id, team_id, owner_user_id, session_key, agent_name, harness, status, metadata, created_at, last_seen_at";
const TURN_COLS: &str = "id, session_id, team_id, turn_number, role, content_blob_uri, content_sha256, content_size_bytes, metadata, created_at";
const THREAD_COLS: &str = "id, team_id, title, created_by_user_id, from_session_id, target_session_id, metadata, created_at, updated_at";
const MSG_COLS: &str = "id, thread_id, team_id, sender_user_id, sender_session_id, content_blob_uri, content_sha256, content_size_bytes, metadata, created_at";
const SCRIBE_CFG_COLS: &str = "team_id, enabled, auto_write_notes, note_every_n_turns, updated_at";
const SUM_COLS: &str = "id, session_id, team_id, session_key, agent_name, harness, last_turn_number, summary, analysis, summary_blob_uri, last_note_id, updated_at";
const RULE_COLS: &str = "id, team_id, slug, name, yaml_spec, enabled, created_by, created_at, updated_at";
const COORD_CFG_COLS: &str = "team_id, enabled, llm_mode, system_prompt, max_targets, min_confidence, spawn_approval_required, worker_skills, updated_at";
const MODEL_CFG_COLS: &str = "team_id, coordinator_provider, coordinator_model, scribe_provider, scribe_model, embedding_provider, embedding_model, updated_at";
const DISP_COLS: &str = "id, rule_id, rule_slug, decider_kind, reasoning, team_id, event_id, status, targets, error, dispatched_at";
const SEC_META_COLS: &str = "id, team_id, name, description, created_by, created_at, updated_at";
const CLI_AUTH_COLS: &str = "id, poll_token_hash, status, auth_token, user_json, created_at, expires_at";

macro_rules! row_mapper {
    ($fn_name:ident => $ty:ident { $($field:ident),+ }) => {
        fn $fn_name(r: &PgRow) -> $ty { $ty { $($field: r.get(stringify!($field)),)+ } }
    };
}

macro_rules! pg_q {
    ($pool:expr, $method:ident, $sql:expr $(, $arg:expr)*) => {
        sqlx::query($sql)$(.bind($arg))*.$method($pool).await.map_err(pg_err)?
    };
}

row_mapper!(row_to_user => User { id, google_sub, email, display_name, avatar_url, default_team_id, preferred_harness, hosted_domain, last_online_at, created_at });
row_mapper!(row_to_team => Team { id, slug, name, description, auto_join_domain, created_by, created_at });
row_mapper!(row_to_note => Note { id, team_id, author_id, author_kind, title, summary, tags, content_blob_uri, content_sha256, content_size_bytes, parent_note_id, supersedes_note_id, superseded_by_note_id, valid_until, metadata, created_at, updated_at });
row_mapper!(row_to_attachment => NoteAttachment { id, note_id, team_id, filename, content_type, blob_uri, sha256, size_bytes, uploaded_by, created_at });
row_mapper!(row_to_provider => ProviderRecord { id, team_id, slug, name, source_type, yaml_spec, enabled, created_by, created_at, updated_at });
row_mapper!(row_to_hook => HookRecord { id, team_id, slug, name, yaml_spec, enabled, created_by, created_at, updated_at });
row_mapper!(row_to_event => BiomeEvent { id, team_id, source_kind, provider_slug, event_type, external_id, actor, title, summary, tags, payload_blob_uri, payload_sha256, payload_size_bytes, metadata, occurred_at, ingested_at });
row_mapper!(row_to_session => AgentSession { id, team_id, owner_user_id, session_key, agent_name, harness, status, metadata, created_at, last_seen_at });
row_mapper!(row_to_turn => SessionTurn { id, session_id, team_id, turn_number, role, content_blob_uri, content_sha256, content_size_bytes, metadata, created_at });
row_mapper!(row_to_thread => Thread { id, team_id, title, created_by_user_id, from_session_id, target_session_id, metadata, created_at, updated_at });
row_mapper!(row_to_thread_message => ThreadMessage { id, thread_id, team_id, sender_user_id, sender_session_id, content_blob_uri, content_sha256, content_size_bytes, metadata, created_at });
row_mapper!(row_to_coordinator_rule => CoordinatorRuleRecord { id, team_id, slug, name, yaml_spec, enabled, created_by, created_at, updated_at });
row_mapper!(row_to_team_secret => TeamSecretRecord { id, team_id, name, description, encrypted_value, created_by, created_at, updated_at });
row_mapper!(row_to_team_secret_metadata => TeamSecretMetadata { id, team_id, name, description, created_by, created_at, updated_at });
row_mapper!(row_to_search_hit => BiomeSearchHit { item_kind, item_id, provider_slug, event_type, title, snippet, tags, score, session_key, valid_until, created_at });
row_mapper!(row_to_scribe_config => ScribeConfig { team_id, enabled, auto_write_notes, note_every_n_turns, updated_at });
fn row_to_coordinator_config(r: &PgRow) -> CoordinatorConfig {
    let worker_skills_val: serde_json::Value = r.get("worker_skills");
    CoordinatorConfig {
        team_id: r.get("team_id"),
        enabled: r.get("enabled"),
        llm_mode: r.get("llm_mode"),
        system_prompt: r.get("system_prompt"),
        max_targets: r.get("max_targets"),
        min_confidence: r.get("min_confidence"),
        spawn_approval_required: r.get("spawn_approval_required"),
        worker_skills: serde_json::from_value(worker_skills_val).unwrap_or_default(),
        updated_at: r.get("updated_at"),
    }
}
row_mapper!(row_to_team_model_config => TeamModelConfig { team_id, coordinator_provider, coordinator_model, scribe_provider, scribe_model, embedding_provider, embedding_model, updated_at });

fn row_to_invite(r: &PgRow) -> BiomeResult<TeamInvite> {
    let role: String = r.get("role");
    Ok(TeamInvite {
        id: r.get("id"), team_id: r.get("team_id"), code: r.get("code"),
        role: TeamRole::from_str_checked(&role)?, max_uses: r.get("max_uses"),
        uses_count: r.get("uses_count"), created_by: r.get("created_by"),
        expires_at: r.get("expires_at"), revoked_at: r.get("revoked_at"), created_at: r.get("created_at"),
    })
}

fn row_to_session_summary(r: &PgRow) -> SessionSummary {
    let analysis_val: serde_json::Value = r.get("analysis");
    let analysis = serde_json::from_value(analysis_val).unwrap_or(AgentAnalysis {
        health_status: "unknown".to_string(), turn_count: 0, topics: vec![],
        key_actions: vec![], blockers: vec![], recent_focus: String::new(),
    });
    SessionSummary {
        id: r.get("id"), session_id: r.get("session_id"), team_id: r.get("team_id"),
        session_key: r.get("session_key"), agent_name: r.get("agent_name"), harness: r.get("harness"),
        last_turn_number: r.get("last_turn_number"), summary: r.get("summary"), analysis,
        summary_blob_uri: r.get("summary_blob_uri"), last_note_id: r.get("last_note_id"),
        updated_at: r.get("updated_at"),
    }
}

fn row_to_hook_execution(r: &PgRow) -> HookExecution {
    let actions_val: serde_json::Value = r.get("actions_run");
    HookExecution {
        id: r.get("id"), hook_id: r.get("hook_id"), hook_slug: r.get("hook_slug"),
        team_id: r.get("team_id"), event_id: r.get("event_id"), status: r.get("status"),
        actions_run: serde_json::from_value(actions_val).unwrap_or_default(),
        error: r.get("error"), executed_at: r.get("executed_at"),
    }
}

fn row_to_coordinator_dispatch(r: &PgRow) -> CoordinatorDispatch {
    let targets_val: serde_json::Value = r.get("targets");
    CoordinatorDispatch {
        id: r.get("id"), rule_id: r.get("rule_id"), rule_slug: r.get("rule_slug"),
        decider_kind: r.get("decider_kind"), reasoning: r.get("reasoning"), team_id: r.get("team_id"),
        event_id: r.get("event_id"), status: r.get("status"),
        targets: serde_json::from_value(targets_val).unwrap_or_default(),
        error: r.get("error"), dispatched_at: r.get("dispatched_at"),
    }
}

fn default_scribe_config(team_id: Uuid) -> ScribeConfig {
    ScribeConfig { team_id, enabled: true, auto_write_notes: true, note_every_n_turns: 2, updated_at: Utc::now() }
}

fn pg_err(e: sqlx::Error) -> BiomeError {
    if let sqlx::Error::Database(db_err) = &e {
        if db_err.code().as_deref() == Some("23505") {
            return BiomeError::Conflict(db_err.message().to_string());
        }
    }
    BiomeError::Storage(format!("postgres error: {}", e))
}

pub struct PostgresMetadataStore {
    pool: PgPool,
}

impl PostgresMetadataStore {
    pub async fn connect_and_migrate(database_url: &str) -> BiomeResult<Self> {
        let pool = PgPool::connect(database_url).await.map_err(|e| BiomeError::Storage(format!("postgres connect failed: {}", e)))?;
        sqlx::migrate!("./migrations").run(&pool).await.map_err(|e| BiomeError::Storage(format!("postgres migration failed: {}", e)))?;
        Ok(Self { pool })
    }
}

#[async_trait]
impl MetadataStore for PostgresMetadataStore {
    async fn upsert_google_user(&self, google_sub: &str, email: &str, display_name: &str, avatar_url: Option<&str>, hosted_domain: Option<&str>) -> BiomeResult<User> {
        let norm_email = email.trim().to_ascii_lowercase();
        let norm_hd = hosted_domain.map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty());
        let row = pg_q!(&self.pool, fetch_one, &format!(
            "INSERT INTO users (id, google_sub, email, display_name, avatar_url, hosted_domain) VALUES ($1,$2,$3,$4,$5,$6) \
             ON CONFLICT (google_sub) DO UPDATE SET email = EXCLUDED.email, display_name = EXCLUDED.display_name, \
             avatar_url = COALESCE(EXCLUDED.avatar_url, users.avatar_url), hosted_domain = EXCLUDED.hosted_domain RETURNING {USER_COLS}"
        ), Uuid::new_v4(), google_sub, &norm_email, display_name, avatar_url, &norm_hd);
        Ok(row_to_user(&row))
    }

    async fn get_user_by_id(&self, id: Uuid) -> BiomeResult<Option<User>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {USER_COLS} FROM users WHERE id = $1"), id).as_ref().map(row_to_user))
    }

    async fn get_user_by_email(&self, email: &str) -> BiomeResult<Option<User>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {USER_COLS} FROM users WHERE LOWER(email) = LOWER($1)"), email).as_ref().map(row_to_user))
    }

    async fn set_user_default_team(&self, user_id: Uuid, team_id: Option<Uuid>) -> BiomeResult<User> {
        let row = pg_q!(&self.pool, fetch_optional, &format!("UPDATE users SET default_team_id = $2 WHERE id = $1 RETURNING {USER_COLS}"), user_id, team_id)
            .ok_or_else(|| BiomeError::NotFound("user not found".into()))?;
        Ok(row_to_user(&row))
    }

    async fn set_user_preferred_harness(&self, user_id: Uuid, preferred_harness: Option<&str>) -> BiomeResult<User> {
        let row = pg_q!(&self.pool, fetch_optional, &format!("UPDATE users SET preferred_harness = $2 WHERE id = $1 RETURNING {USER_COLS}"), user_id, preferred_harness)
            .ok_or_else(|| BiomeError::NotFound("user not found".into()))?;
        Ok(row_to_user(&row))
    }

    async fn record_user_presence(&self, user_id: Uuid, preferred_harness: Option<&str>, available_harnesses: &[String], hostname: Option<&str>, workspace_paths: &[String]) -> BiomeResult<User> {
        let meta = serde_json::json!({ "available_harnesses": available_harnesses, "hostname": hostname, "workspace_paths": workspace_paths });
        let auto_fallback = available_harnesses.first().map(String::as_str);
        let row = pg_q!(&self.pool, fetch_optional, &format!(
            "UPDATE users SET last_online_at = NOW(), online_metadata = $2, \
             preferred_harness = COALESCE($3, preferred_harness, $4) WHERE id = $1 RETURNING {USER_COLS}"
        ), user_id, meta, preferred_harness, auto_fallback).ok_or_else(|| BiomeError::NotFound("user not found".into()))?;
        Ok(row_to_user(&row))
    }

    async fn list_online_team_members(&self, team_id: Uuid, online_since: DateTime<Utc>) -> BiomeResult<Vec<OnlineTeamMember>> {
        let rows = pg_q!(&self.pool, fetch_all,
            "SELECT u.id, u.email, u.display_name, u.preferred_harness, u.last_online_at, u.online_metadata \
             FROM team_memberships m JOIN users u ON u.id = m.user_id \
             WHERE m.team_id = $1 AND u.last_online_at IS NOT NULL AND u.last_online_at >= $2 ORDER BY u.last_online_at DESC",
            team_id, online_since
        );
        Ok(rows.iter().map(|r| {
            let meta: serde_json::Value = r.get("online_metadata");
            let extract = |k: &str| -> Vec<String> { meta.get(k).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default() };
            OnlineTeamMember {
                user_id: r.get("id"), email: r.get("email"), display_name: r.get("display_name"),
                preferred_harness: r.get("preferred_harness"), available_harnesses: extract("available_harnesses"),
                last_online_at: r.get("last_online_at"), workspace_paths: extract("workspace_paths"),
            }
        }).collect())
    }

    async fn create_api_token(&self, record: ApiTokenRecord) -> BiomeResult<ApiTokenRecord> {
        pg_q!(&self.pool, execute,
            "INSERT INTO api_tokens (id, user_id, name, token_hash, created_at, expires_at) VALUES ($1,$2,$3,$4,$5,$6)",
            record.id, record.user_id, &record.name, &record.token_hash, record.created_at, record.expires_at
        );
        Ok(record)
    }

    async fn find_user_by_token_hash(&self, token_hash: &str) -> BiomeResult<Option<User>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!(
            "SELECT {USER_COLS_U} FROM api_tokens t JOIN users u ON u.id = t.user_id \
             WHERE t.token_hash = $1 AND (t.expires_at IS NULL OR t.expires_at > NOW())"
        ), token_hash).as_ref().map(row_to_user))
    }

    async fn create_team(&self, team: Team) -> BiomeResult<Team> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO teams ({TEAM_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7)"),
            team.id, &team.slug, &team.name, &team.description, &team.auto_join_domain, team.created_by, team.created_at);
        Ok(team)
    }

    async fn get_team_by_id(&self, team_id: Uuid) -> BiomeResult<Option<Team>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {TEAM_COLS} FROM teams WHERE id = $1"), team_id).as_ref().map(row_to_team))
    }

    async fn update_team_auto_join_domain(&self, team_id: Uuid, domain: Option<String>) -> BiomeResult<Team> {
        let row = pg_q!(&self.pool, fetch_optional, &format!("UPDATE teams SET auto_join_domain = $2 WHERE id = $1 RETURNING {TEAM_COLS}"), team_id, &domain)
            .ok_or_else(|| BiomeError::NotFound("team not found".into()))?;
        Ok(row_to_team(&row))
    }

    async fn find_teams_by_auto_join_domain(&self, domain: &str) -> BiomeResult<Vec<Team>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {TEAM_COLS} FROM teams WHERE LOWER(auto_join_domain) = LOWER($1) ORDER BY created_at ASC"), domain).iter().map(row_to_team).collect())
    }

    async fn create_team_invite(&self, invite: TeamInvite) -> BiomeResult<TeamInvite> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO team_invites ({INVITE_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"),
            invite.id, invite.team_id, &invite.code, invite.role.as_str(), invite.max_uses,
            invite.uses_count, invite.created_by, invite.expires_at, invite.revoked_at, invite.created_at);
        Ok(invite)
    }

    async fn list_team_invites(&self, team_id: Uuid) -> BiomeResult<Vec<TeamInvite>> {
        pg_q!(&self.pool, fetch_all, &format!("SELECT {INVITE_COLS} FROM team_invites WHERE team_id = $1 ORDER BY created_at DESC"), team_id).iter().map(row_to_invite).collect()
    }

    async fn revoke_team_invite(&self, team_id: Uuid, code: &str) -> BiomeResult<bool> {
        Ok(pg_q!(&self.pool, execute, "UPDATE team_invites SET revoked_at = NOW() WHERE team_id = $1 AND code = $2 AND revoked_at IS NULL", team_id, code).rows_affected() > 0)
    }

    async fn redeem_team_invite(&self, code: &str, user_id: Uuid) -> BiomeResult<(Team, TeamRole)> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        let invite_row = pg_q!(
            &mut *tx, fetch_optional,
            &format!("SELECT {INVITE_COLS}, (expires_at IS NOT NULL AND expires_at <= NOW()) AS is_expired FROM team_invites WHERE code = $1 FOR UPDATE"),
            code
        )
        .ok_or_else(|| BiomeError::NotFound(format!("invite code `{}` not found", code)))?;
        let is_expired: bool = invite_row.get("is_expired");
        let invite = row_to_invite(&invite_row)?;
        if invite.revoked_at.is_some() {
            return Err(BiomeError::BadRequest("invite code has been revoked".into()));
        }
        if is_expired {
            return Err(BiomeError::BadRequest("invite code has expired".into()));
        }
        let team_row = pg_q!(
            &mut *tx, fetch_optional,
            &format!("SELECT {TEAM_COLS} FROM teams WHERE id = $1"),
            invite.team_id
        )
        .ok_or_else(|| BiomeError::NotFound("team not found".into()))?;
        let team = row_to_team(&team_row);
        if let Some(existing_row) = pg_q!(
            &mut *tx, fetch_optional,
            "SELECT role FROM team_memberships WHERE team_id = $1 AND user_id = $2",
            invite.team_id, user_id
        ) {
            let role_str: String = existing_row.get("role");
            let role = TeamRole::from_str_checked(&role_str)?;
            tx.commit().await.map_err(pg_err)?;
            return Ok((team, role));
        }
        if invite.max_uses.is_some_and(|max_u| invite.uses_count >= max_u) {
            return Err(BiomeError::BadRequest("invite code has reached its usage limit or expired".into()));
        }
        let now = Utc::now();
        let inserted = pg_q!(
            &mut *tx, execute,
            "INSERT INTO team_memberships (team_id, user_id, role, joined_at) VALUES ($1,$2,$3,$4) \
             ON CONFLICT (team_id, user_id) DO NOTHING",
            invite.team_id, user_id, invite.role.as_str(), now
        );
        if inserted.rows_affected() == 0 {
            let existing_row = pg_q!(
                &mut *tx, fetch_optional,
                "SELECT role FROM team_memberships WHERE team_id = $1 AND user_id = $2",
                invite.team_id, user_id
            )
            .ok_or_else(|| BiomeError::Internal("membership conflict without existing row".into()))?;
            let role_str: String = existing_row.get("role");
            let role = TeamRole::from_str_checked(&role_str)?;
            tx.commit().await.map_err(pg_err)?;
            return Ok((team, role));
        }
        let updated = pg_q!(
            &mut *tx, execute,
            "UPDATE team_invites SET uses_count = uses_count + 1 WHERE id = $1 AND revoked_at IS NULL \
             AND (expires_at IS NULL OR expires_at > NOW()) AND (max_uses IS NULL OR uses_count < max_uses)",
            invite.id
        );
        if updated.rows_affected() == 0 {
            return Err(BiomeError::BadRequest("invite code has reached its usage limit or expired".into()));
        }
        pg_q!(
            &mut *tx, execute,
            "DELETE FROM team_member_removals WHERE team_id = $1 AND user_id = $2",
            invite.team_id, user_id
        );
        pg_q!(
            &mut *tx, execute,
            "UPDATE users SET default_team_id = $2 WHERE id = $1 AND default_team_id IS NULL",
            user_id, invite.team_id
        );
        tx.commit().await.map_err(pg_err)?;
        Ok((team, invite.role))
    }

    async fn upsert_membership(&self, membership: TeamMembership) -> BiomeResult<TeamMembership> {
        pg_q!(&self.pool, execute,
            "INSERT INTO team_memberships (team_id, user_id, role, joined_at) VALUES ($1,$2,$3,$4) \
             ON CONFLICT (team_id, user_id) DO UPDATE SET role = EXCLUDED.role",
            membership.team_id, membership.user_id, membership.role.as_str(), membership.joined_at);
        pg_q!(&self.pool, execute, "DELETE FROM team_member_removals WHERE team_id = $1 AND user_id = $2", membership.team_id, membership.user_id);
        pg_q!(&self.pool, execute, "UPDATE users SET default_team_id = $2 WHERE id = $1 AND default_team_id IS NULL", membership.user_id, membership.team_id);
        Ok(membership)
    }

    async fn remove_membership(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<()> {
        pg_q!(&self.pool, execute, "DELETE FROM team_memberships WHERE team_id = $1 AND user_id = $2", team_id, user_id);
        pg_q!(&self.pool, execute,
            "INSERT INTO team_member_removals (team_id, user_id, removed_at) VALUES ($1, $2, NOW()) \
             ON CONFLICT (team_id, user_id) DO UPDATE SET removed_at = NOW()",
            team_id, user_id);
        pg_q!(&self.pool, execute,
            "UPDATE users SET default_team_id = (SELECT team_id FROM team_memberships WHERE user_id = $1 ORDER BY joined_at ASC LIMIT 1) \
             WHERE id = $1 AND default_team_id = $2",
            user_id, team_id);
        Ok(())
    }

    async fn is_member_removed(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<bool> {
        Ok(pg_q!(&self.pool, fetch_optional,
            "SELECT 1 FROM team_member_removals WHERE team_id = $1 AND user_id = $2",
            team_id, user_id
        ).is_some())
    }

    async fn get_membership(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<Option<TeamMembership>> {
        pg_q!(&self.pool, fetch_optional,
            "SELECT team_id, user_id, role, joined_at FROM team_memberships WHERE team_id = $1 AND user_id = $2",
            team_id, user_id
        ).map(|r| {
            let role: String = r.get("role");
            Ok(TeamMembership { team_id: r.get("team_id"), user_id: r.get("user_id"), role: TeamRole::from_str_checked(&role)?, joined_at: r.get("joined_at") })
        }).transpose()
    }

    async fn list_user_teams(&self, user_id: Uuid) -> BiomeResult<Vec<TeamWithRole>> {
        pg_q!(&self.pool, fetch_all,
            "SELECT t.id, t.slug, t.name, t.description, t.auto_join_domain, t.created_by, t.created_at, m.role \
             FROM teams t JOIN team_memberships m ON m.team_id = t.id WHERE m.user_id = $1 ORDER BY t.created_at ASC",
            user_id
        ).iter().map(|r| {
            let role: String = r.get("role");
            Ok(TeamWithRole { team: row_to_team(r), role: TeamRole::from_str_checked(&role)? })
        }).collect()
    }

    async fn list_team_members(&self, team_id: Uuid) -> BiomeResult<Vec<TeamMemberInfo>> {
        pg_q!(&self.pool, fetch_all, &format!(
            "SELECT {USER_COLS_U}, m.role, m.joined_at FROM team_memberships m \
             JOIN users u ON u.id = m.user_id WHERE m.team_id = $1 ORDER BY m.joined_at ASC"
        ), team_id).iter().map(|r| {
            let role: String = r.get("role");
            Ok(TeamMemberInfo { user: row_to_user(r), role: TeamRole::from_str_checked(&role)?, joined_at: r.get("joined_at") })
        }).collect()
    }

    async fn create_note(&self, note: Note) -> BiomeResult<Note> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO notes ({NOTE_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)"),
            note.id, note.team_id, note.author_id, &note.author_kind, &note.title, &note.summary, &note.tags,
            &note.content_blob_uri, &note.content_sha256, note.content_size_bytes, note.parent_note_id,
            note.supersedes_note_id, note.superseded_by_note_id, note.valid_until, &note.metadata, note.created_at, note.updated_at);
        Ok(note)
    }

    async fn get_note(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Option<Note>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {NOTE_COLS} FROM notes WHERE team_id = $1 AND id = $2"), team_id, note_id).as_ref().map(row_to_note))
    }

    async fn delete_note(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Option<Vec<String>>> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        let Some(existing) = sqlx::query("SELECT content_blob_uri FROM notes WHERE team_id = $1 AND id = $2 FOR UPDATE")
            .bind(team_id).bind(note_id).fetch_optional(&mut *tx).await.map_err(pg_err)? else {
            return Ok(None);
        };
        let mut uris = Vec::new();
        let note_uri: String = existing.get("content_blob_uri");
        if !note_uri.is_empty() {
            uris.push(note_uri);
        }
        let att_rows = sqlx::query("SELECT id, blob_uri FROM note_attachments WHERE team_id = $1 AND note_id = $2")
            .bind(team_id).bind(note_id).fetch_all(&mut *tx).await.map_err(pg_err)?;
        let mut att_ids = Vec::with_capacity(att_rows.len());
        for r in att_rows {
            let aid: Uuid = r.get("id");
            let uri: String = r.get("blob_uri");
            att_ids.push(aid);
            if !uri.is_empty() {
                uris.push(uri);
            }
        }
        sqlx::query("UPDATE notes SET superseded_by_note_id = NULL WHERE team_id = $1 AND superseded_by_note_id = $2")
            .bind(team_id).bind(note_id).execute(&mut *tx).await.map_err(pg_err)?;
        sqlx::query("UPDATE notes SET parent_note_id = NULL WHERE team_id = $1 AND parent_note_id = $2")
            .bind(team_id).bind(note_id).execute(&mut *tx).await.map_err(pg_err)?;
        sqlx::query("DELETE FROM biome_embeddings WHERE team_id = $1 AND item_kind = 'note' AND item_id = $2")
            .bind(team_id).bind(note_id).execute(&mut *tx).await.map_err(pg_err)?;
        if !att_ids.is_empty() {
            sqlx::query("DELETE FROM biome_embeddings WHERE team_id = $1 AND item_kind = 'attachment' AND item_id = ANY($2)")
                .bind(team_id).bind(&att_ids).execute(&mut *tx).await.map_err(pg_err)?;
        }
        sqlx::query("DELETE FROM note_attachments WHERE team_id = $1 AND note_id = $2")
            .bind(team_id).bind(note_id).execute(&mut *tx).await.map_err(pg_err)?;
        sqlx::query("DELETE FROM notes WHERE team_id = $1 AND id = $2")
            .bind(team_id).bind(note_id).execute(&mut *tx).await.map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;
        Ok(Some(uris))
    }

    async fn list_notes(&self, team_id: Uuid, tag: Option<&str>, include_superseded: bool, limit: i64) -> BiomeResult<Vec<Note>> {
        let clamped = limit.clamp(0, 1000);
        Ok(pg_q!(&self.pool, fetch_all, &format!(
            "SELECT {NOTE_COLS} FROM notes WHERE team_id = $1 AND ($2::text IS NULL OR $2 = ANY(tags)) \
             AND ($3::bool = TRUE OR (superseded_by_note_id IS NULL AND (valid_until IS NULL OR valid_until > NOW()))) \
             ORDER BY created_at DESC LIMIT $4"
        ), team_id, tag, include_superseded, clamped).iter().map(row_to_note).collect())
    }

    async fn mark_note_superseded(&self, team_id: Uuid, old_note_id: Uuid, new_note_id: Uuid, superseded_at: DateTime<Utc>) -> BiomeResult<()> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        sqlx::query("UPDATE notes SET superseded_by_note_id = $1, valid_until = $2, updated_at = $2 WHERE team_id = $3 AND id = $4")
            .bind(new_note_id).bind(superseded_at).bind(team_id).bind(old_note_id)
            .execute(&mut *tx).await.map_err(pg_err)?;
        sqlx::query("UPDATE biome_embeddings SET valid_until = $1 WHERE team_id = $2 AND item_kind = 'note' AND item_id = $3")
            .bind(superseded_at).bind(team_id).bind(old_note_id)
            .execute(&mut *tx).await.map_err(pg_err)?;
        sqlx::query(
            "UPDATE biome_embeddings SET valid_until = $1 WHERE team_id = $2 AND item_kind = 'attachment' \
             AND item_id IN (SELECT id FROM note_attachments WHERE team_id = $2 AND note_id = $3)"
        )
            .bind(superseded_at).bind(team_id).bind(old_note_id)
            .execute(&mut *tx).await.map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;
        Ok(())
    }

    async fn create_attachment(&self, att: NoteAttachment) -> BiomeResult<NoteAttachment> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO note_attachments ({ATT_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"),
            att.id, att.note_id, att.team_id, &att.filename, &att.content_type, &att.blob_uri, &att.sha256, att.size_bytes, att.uploaded_by, att.created_at);
        Ok(att)
    }

    async fn list_attachments(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Vec<NoteAttachment>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {ATT_COLS} FROM note_attachments WHERE team_id = $1 AND note_id = $2 ORDER BY created_at ASC"), team_id, note_id).iter().map(row_to_attachment).collect())
    }

    async fn get_attachment(&self, team_id: Uuid, note_id: Uuid, attachment_id: Uuid) -> BiomeResult<Option<NoteAttachment>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {ATT_COLS} FROM note_attachments WHERE team_id = $1 AND note_id = $2 AND id = $3"), team_id, note_id, attachment_id).as_ref().map(row_to_attachment))
    }

    async fn upsert_provider(&self, provider: ProviderRecord) -> BiomeResult<ProviderRecord> {
        let row = pg_q!(&self.pool, fetch_one, &format!(
            "INSERT INTO providers ({PROV_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
             ON CONFLICT (team_id, slug) DO UPDATE SET name = EXCLUDED.name, source_type = EXCLUDED.source_type, \
             yaml_spec = EXCLUDED.yaml_spec, enabled = EXCLUDED.enabled, updated_at = EXCLUDED.updated_at RETURNING {PROV_COLS}"
        ), provider.id, provider.team_id, &provider.slug, &provider.name, &provider.source_type,
            &provider.yaml_spec, provider.enabled, provider.created_by, provider.created_at, provider.updated_at);
        Ok(row_to_provider(&row))
    }

    async fn get_provider_by_slug(&self, team_id: Uuid, slug: &str) -> BiomeResult<Option<ProviderRecord>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {PROV_COLS} FROM providers WHERE team_id = $1 AND slug = $2"), team_id, slug).as_ref().map(row_to_provider))
    }

    async fn list_providers(&self, team_id: Uuid) -> BiomeResult<Vec<ProviderRecord>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {PROV_COLS} FROM providers WHERE team_id = $1 ORDER BY slug ASC"), team_id).iter().map(row_to_provider).collect())
    }

    async fn list_all_poll_providers(&self) -> BiomeResult<Vec<ProviderRecord>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {PROV_COLS} FROM providers WHERE enabled = TRUE AND source_type = 'poll'")).iter().map(row_to_provider).collect())
    }

    async fn delete_provider(&self, team_id: Uuid, slug: &str) -> BiomeResult<()> {
        pg_q!(&self.pool, execute, "DELETE FROM providers WHERE team_id = $1 AND slug = $2", team_id, slug);
        Ok(())
    }

    async fn upsert_hook(&self, hook: HookRecord) -> BiomeResult<HookRecord> {
        let row = pg_q!(&self.pool, fetch_one, &format!(
            "INSERT INTO hooks ({HOOK_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (team_id, slug) DO UPDATE SET name = EXCLUDED.name, yaml_spec = EXCLUDED.yaml_spec, \
             enabled = EXCLUDED.enabled, updated_at = EXCLUDED.updated_at RETURNING {HOOK_COLS}"
        ), hook.id, hook.team_id, &hook.slug, &hook.name, &hook.yaml_spec, hook.enabled, hook.created_by, hook.created_at, hook.updated_at);
        Ok(row_to_hook(&row))
    }

    async fn list_hooks(&self, team_id: Uuid) -> BiomeResult<Vec<HookRecord>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {HOOK_COLS} FROM hooks WHERE team_id = $1 ORDER BY slug ASC"), team_id).iter().map(row_to_hook).collect())
    }

    async fn delete_hook(&self, team_id: Uuid, slug: &str) -> BiomeResult<()> {
        pg_q!(&self.pool, execute, "DELETE FROM hooks WHERE team_id = $1 AND slug = $2", team_id, slug);
        Ok(())
    }

    async fn create_event(&self, event: BiomeEvent) -> BiomeResult<BiomeEvent> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO events ({EVENT_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)"),
            event.id, event.team_id, &event.source_kind, &event.provider_slug, &event.event_type, &event.external_id,
            &event.actor, &event.title, &event.summary, &event.tags, &event.payload_blob_uri, &event.payload_sha256,
            event.payload_size_bytes, &event.metadata, event.occurred_at, event.ingested_at);
        Ok(event)
    }

    async fn find_duplicate_event(&self, team_id: Uuid, provider_slug: &str, event_type: &str, external_id: Option<&str>, payload_sha256: &str) -> BiomeResult<Option<BiomeEvent>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!(
            "SELECT {EVENT_COLS} FROM events WHERE team_id = $1 AND provider_slug = $2 AND event_type = $3 \
             AND external_id IS NOT DISTINCT FROM $4 AND payload_sha256 = $5 ORDER BY ingested_at ASC LIMIT 1"
        ), team_id, provider_slug, event_type, external_id, payload_sha256).as_ref().map(row_to_event))
    }

    async fn get_event(&self, team_id: Uuid, event_id: Uuid) -> BiomeResult<Option<BiomeEvent>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {EVENT_COLS} FROM events WHERE team_id = $1 AND id = $2"), team_id, event_id).as_ref().map(row_to_event))
    }

    async fn list_events(&self, team_id: Uuid, event_type: Option<&str>, limit: i64) -> BiomeResult<Vec<BiomeEvent>> {
        let clamped = limit.clamp(0, 1000);
        Ok(pg_q!(&self.pool, fetch_all, &format!(
            "SELECT {EVENT_COLS} FROM events WHERE team_id = $1 AND ($2::text IS NULL OR event_type = $2) ORDER BY ingested_at DESC LIMIT $3"
        ), team_id, event_type, clamped).iter().map(row_to_event).collect())
    }

    async fn list_provider_events_for_thread(&self, team_id: Uuid, provider_slug: &str, channel: &str, thread_ts: &str, limit: i64) -> BiomeResult<Vec<BiomeEvent>> {
        let clamped = limit.clamp(1, 500);
        Ok(pg_q!(&self.pool, fetch_all, &format!(
            "SELECT {EVENT_COLS} FROM events WHERE team_id = $1 AND provider_slug = $2 \
             AND (metadata ->> 'channel') = $3 AND COALESCE(metadata ->> 'thread_ts', metadata ->> 'ts') = $4 \
             ORDER BY ingested_at ASC LIMIT $5"
        ), team_id, provider_slug, channel, thread_ts, clamped).iter().map(row_to_event).collect())
    }

    async fn record_hook_execution(&self, exec: HookExecution) -> BiomeResult<HookExecution> {
        let actions_json = serde_json::to_value(&exec.actions_run).map_err(|e| BiomeError::Internal(e.to_string()))?;
        pg_q!(&self.pool, execute, &format!("INSERT INTO hook_executions ({HOOK_EXEC_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)"),
            exec.id, exec.hook_id, &exec.hook_slug, exec.team_id, exec.event_id, &exec.status, actions_json, &exec.error, exec.executed_at);
        Ok(exec)
    }

    async fn list_hook_executions(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<HookExecution>> {
        let clamped = limit.clamp(0, 1000);
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {HOOK_EXEC_COLS} FROM hook_executions WHERE team_id = $1 ORDER BY executed_at DESC LIMIT $2"), team_id, clamped).iter().map(row_to_hook_execution).collect())
    }

    async fn upsert_embedding(&self, record: BiomeEmbeddingRecord) -> BiomeResult<()> {
        if record.embedding.is_empty() || record.embedding.len() > 16_000 {
            return Err(BiomeError::BadRequest("embedding vector must have 1..=16000 dimensions".into()));
        }
        let vec_literal = format_pgvector_literal(&record.embedding);
        let res = pg_q!(&self.pool, execute,
            "INSERT INTO biome_embeddings (id, team_id, item_kind, item_id, provider_slug, event_type, \
             title, snippet, tags, embedding, embedding_vec, valid_until, created_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11::vector,$12,$13) \
             ON CONFLICT (item_kind, item_id) DO UPDATE SET provider_slug = EXCLUDED.provider_slug, \
             event_type = EXCLUDED.event_type, title = EXCLUDED.title, snippet = EXCLUDED.snippet, \
             tags = EXCLUDED.tags, embedding = EXCLUDED.embedding, embedding_vec = EXCLUDED.embedding_vec, valid_until = EXCLUDED.valid_until \
             WHERE biome_embeddings.team_id = EXCLUDED.team_id",
            record.id, record.team_id, &record.item_kind, record.item_id, &record.provider_slug, &record.event_type,
            &record.title, &record.snippet, &record.tags, &record.embedding, &vec_literal, record.valid_until, record.created_at);
        if res.rows_affected() == 0 {
            return Err(BiomeError::Forbidden("embedding item belongs to a different team".into()));
        }
        Ok(())
    }

    async fn purge_expired_embeddings(&self, team_id: Option<Uuid>, now: chrono::DateTime<Utc>) -> BiomeResult<u64> {
        Ok(pg_q!(&self.pool, execute,
            "DELETE FROM biome_embeddings WHERE ($1::uuid IS NULL OR team_id = $1) \
             AND valid_until IS NOT NULL AND valid_until <= $2 \
             AND NOT EXISTS (SELECT 1 FROM unnest(tags) AS t WHERE LOWER(BTRIM(t)) = 'keep')",
            team_id, now
        ).rows_affected())
    }

    async fn search_embeddings(&self, team_id: Uuid, query_embedding: &[f64], provider: Option<&str>, kind: Option<&str>, event_type: Option<&str>, tag: Option<&str>, include_superseded: bool, limit: usize) -> BiomeResult<Vec<BiomeSearchHit>> {
        if query_embedding.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let clamped_limit = limit.min(500) as i64;
        let query_vec_literal = format_pgvector_literal(query_embedding);
        let dims = query_embedding.len();
        let (dist_expr, order_suffix) = match dims {
            768 | 1536 => (format!("(embedding_vec::vector({dims})) <=> $2::vector({dims})"), ""),
            _ => ("embedding_vec <=> $2::vector".to_string(), ", created_at DESC"),
        };
        let rows = pg_q!(&self.pool, fetch_all, &format!(
            "WITH top_hits AS ( \
               SELECT item_kind, item_id, provider_slug, event_type, title, snippet, tags, \
                 CASE WHEN ({dist_expr}) = 'NaN'::double precision THEN 0.0 ELSE (1.0 - ({dist_expr}))::double precision END AS score, \
                 valid_until, created_at \
               FROM biome_embeddings \
               WHERE team_id = $1 AND embedding_vec IS NOT NULL AND vector_dims(embedding_vec) = {dims} \
                 AND ($3::text IS NULL OR provider_slug = $3) AND ($4::text IS NULL OR item_kind = $4) \
                 AND ($5::text IS NULL OR event_type = $5) AND ($6::text IS NULL OR $6 = ANY(tags)) \
                 AND ($7::bool = TRUE OR valid_until IS NULL OR valid_until > NOW()) \
               ORDER BY {dist_expr} ASC{order_suffix} LIMIT $8 \
             ) \
             SELECT h.item_kind, h.item_id, h.provider_slug, h.event_type, h.title, h.snippet, h.tags, \
               h.score, COALESCE(st_sess.session_key, ss_sess.session_key) AS session_key, \
               h.valid_until, h.created_at \
             FROM top_hits h \
             LEFT JOIN session_turns st ON h.item_kind = 'session_turn' AND st.id = h.item_id AND st.team_id = $1 \
             LEFT JOIN agent_sessions st_sess ON st_sess.id = st.session_id AND st_sess.team_id = $1 \
             LEFT JOIN agent_sessions ss_sess ON h.item_kind = 'session_summary' AND ss_sess.id = h.item_id AND ss_sess.team_id = $1 \
             ORDER BY h.score DESC, h.created_at DESC"
        ), team_id, &query_vec_literal, provider, kind, event_type, tag, include_superseded, clamped_limit);
        Ok(rows.iter().map(row_to_search_hit).collect())
    }

    async fn upsert_agent_session(&self, session: AgentSession) -> BiomeResult<AgentSession> {
        let row = pg_q!(&self.pool, fetch_optional, &format!(
            "INSERT INTO agent_sessions ({SESS_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
             ON CONFLICT (team_id, session_key) DO UPDATE SET agent_name = EXCLUDED.agent_name, \
             harness = EXCLUDED.harness, status = EXCLUDED.status, metadata = EXCLUDED.metadata, \
             last_seen_at = EXCLUDED.last_seen_at WHERE agent_sessions.owner_user_id = EXCLUDED.owner_user_id \
             RETURNING {SESS_COLS}"
        ), session.id, session.team_id, session.owner_user_id, &session.session_key, &session.agent_name,
            &session.harness, &session.status, &session.metadata, session.created_at, session.last_seen_at)
            .ok_or_else(|| BiomeError::Forbidden("cannot modify another user's agent session".into()))?;
        Ok(row_to_session(&row))
    }

    async fn get_agent_session_by_id(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Option<AgentSession>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {SESS_COLS} FROM agent_sessions WHERE team_id = $1 AND id = $2"), team_id, session_id).as_ref().map(row_to_session))
    }

    async fn get_agent_session_by_key(&self, team_id: Uuid, session_key: &str) -> BiomeResult<Option<AgentSession>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {SESS_COLS} FROM agent_sessions WHERE team_id = $1 AND session_key = $2"), team_id, session_key).as_ref().map(row_to_session))
    }

    async fn list_agent_sessions(&self, team_id: Uuid) -> BiomeResult<Vec<AgentSession>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {SESS_COLS} FROM agent_sessions WHERE team_id = $1 ORDER BY last_seen_at DESC"), team_id).iter().map(row_to_session).collect())
    }

    async fn next_session_turn_number(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<i32> {
        Ok(pg_q!(&self.pool, fetch_one, "SELECT COALESCE(MAX(turn_number), 0) + 1 AS next_turn FROM session_turns WHERE team_id = $1 AND session_id = $2", team_id, session_id).get("next_turn"))
    }

    async fn create_session_turn(&self, turn: SessionTurn) -> BiomeResult<SessionTurn> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO session_turns ({TURN_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"),
            turn.id, turn.session_id, turn.team_id, turn.turn_number, &turn.role, &turn.content_blob_uri,
            &turn.content_sha256, turn.content_size_bytes, &turn.metadata, turn.created_at);
        Ok(turn)
    }

    async fn list_session_turns(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Vec<SessionTurn>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {TURN_COLS} FROM session_turns WHERE team_id = $1 AND session_id = $2 ORDER BY turn_number ASC"), team_id, session_id).iter().map(row_to_turn).collect())
    }

    async fn get_session_turn(&self, team_id: Uuid, session_id: Uuid, turn_number: i32) -> BiomeResult<Option<SessionTurn>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {TURN_COLS} FROM session_turns WHERE team_id = $1 AND session_id = $2 AND turn_number = $3"), team_id, session_id, turn_number).as_ref().map(row_to_turn))
    }

    async fn create_thread(&self, thread: Thread) -> BiomeResult<Thread> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO threads ({THREAD_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)"),
            thread.id, thread.team_id, &thread.title, thread.created_by_user_id, thread.from_session_id,
            thread.target_session_id, &thread.metadata, thread.created_at, thread.updated_at);
        Ok(thread)
    }

    async fn get_thread(&self, team_id: Uuid, thread_id: Uuid) -> BiomeResult<Option<Thread>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {THREAD_COLS} FROM threads WHERE team_id = $1 AND id = $2"), team_id, thread_id).as_ref().map(row_to_thread))
    }

    async fn find_direct_thread(&self, team_id: Uuid, from_session_id: Option<Uuid>, target_session_id: Uuid) -> BiomeResult<Option<Thread>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!(
            "SELECT {THREAD_COLS} FROM threads WHERE team_id = $1 AND (\
             ($2::uuid IS NULL AND from_session_id IS NULL AND target_session_id = $3) OR \
             ($2::uuid IS NOT NULL AND ((from_session_id = $2 AND target_session_id = $3) \
               OR (from_session_id = $3 AND target_session_id = $2)))) ORDER BY updated_at DESC LIMIT 1"
        ), team_id, from_session_id, target_session_id).as_ref().map(row_to_thread))
    }

    async fn touch_thread_updated(&self, team_id: Uuid, thread_id: Uuid, updated_at: DateTime<Utc>) -> BiomeResult<()> {
        pg_q!(&self.pool, execute, "UPDATE threads SET updated_at = $1 WHERE team_id = $2 AND id = $3", updated_at, team_id, thread_id);
        Ok(())
    }

    async fn list_threads(&self, team_id: Uuid, session_id: Option<Uuid>, limit: i64) -> BiomeResult<Vec<Thread>> {
        let clamped = limit.clamp(0, 1000);
        Ok(pg_q!(&self.pool, fetch_all, &format!(
            "SELECT {THREAD_COLS} FROM threads WHERE team_id = $1 \
             AND ($2::uuid IS NULL OR from_session_id = $2 OR target_session_id = $2) ORDER BY updated_at DESC LIMIT $3"
        ), team_id, session_id, clamped).iter().map(row_to_thread).collect())
    }

    async fn create_thread_message(&self, msg: ThreadMessage) -> BiomeResult<ThreadMessage> {
        pg_q!(&self.pool, execute, &format!("INSERT INTO thread_messages ({MSG_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"),
            msg.id, msg.thread_id, msg.team_id, msg.sender_user_id, msg.sender_session_id,
            &msg.content_blob_uri, &msg.content_sha256, msg.content_size_bytes, &msg.metadata, msg.created_at);
        Ok(msg)
    }

    async fn list_thread_messages(&self, team_id: Uuid, thread_id: Uuid) -> BiomeResult<Vec<ThreadMessage>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {MSG_COLS} FROM thread_messages WHERE team_id = $1 AND thread_id = $2 ORDER BY created_at ASC"), team_id, thread_id).iter().map(row_to_thread_message).collect())
    }

    async fn get_scribe_config(&self, team_id: Uuid) -> BiomeResult<ScribeConfig> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {SCRIBE_CFG_COLS} FROM scribe_configs WHERE team_id = $1"), team_id)
            .as_ref().map(row_to_scribe_config).unwrap_or_else(|| default_scribe_config(team_id)))
    }

    async fn upsert_scribe_config(&self, cfg: ScribeConfig) -> BiomeResult<ScribeConfig> {
        pg_q!(&self.pool, execute, &format!(
            "INSERT INTO scribe_configs ({SCRIBE_CFG_COLS}) VALUES ($1,$2,$3,$4,$5) \
             ON CONFLICT (team_id) DO UPDATE SET enabled = EXCLUDED.enabled, auto_write_notes = EXCLUDED.auto_write_notes, \
             note_every_n_turns = EXCLUDED.note_every_n_turns, updated_at = EXCLUDED.updated_at"
        ), cfg.team_id, cfg.enabled, cfg.auto_write_notes, cfg.note_every_n_turns, cfg.updated_at);
        Ok(cfg)
    }

    async fn upsert_session_summary(&self, summary: SessionSummary) -> BiomeResult<SessionSummary> {
        let analysis_val = serde_json::to_value(&summary.analysis).map_err(|e| BiomeError::Internal(e.to_string()))?;
        let Some(row) = pg_q!(&self.pool, fetch_optional, &format!(
            "INSERT INTO session_summaries ({SUM_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) \
             ON CONFLICT (session_id) DO UPDATE SET last_turn_number = EXCLUDED.last_turn_number, summary = EXCLUDED.summary, \
             analysis = EXCLUDED.analysis, summary_blob_uri = EXCLUDED.summary_blob_uri, last_note_id = EXCLUDED.last_note_id, \
             updated_at = EXCLUDED.updated_at WHERE session_summaries.team_id = EXCLUDED.team_id RETURNING {SUM_COLS}"
        ), summary.id, summary.session_id, summary.team_id, &summary.session_key, &summary.agent_name,
            &summary.harness, summary.last_turn_number, &summary.summary, analysis_val,
            &summary.summary_blob_uri, summary.last_note_id, summary.updated_at) else {
            return Err(BiomeError::Forbidden("session summary belongs to a different team".into()));
        };
        Ok(row_to_session_summary(&row))
    }

    async fn get_session_summary(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Option<SessionSummary>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {SUM_COLS} FROM session_summaries WHERE team_id = $1 AND session_id = $2"), team_id, session_id).as_ref().map(row_to_session_summary))
    }

    async fn list_session_summaries(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<SessionSummary>> {
        let clamped = limit.clamp(0, 1000);
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {SUM_COLS} FROM session_summaries WHERE team_id = $1 ORDER BY updated_at DESC LIMIT $2"), team_id, clamped).iter().map(row_to_session_summary).collect())
    }

    async fn upsert_coordinator_rule(&self, rule: CoordinatorRuleRecord) -> BiomeResult<CoordinatorRuleRecord> {
        let row = pg_q!(&self.pool, fetch_one, &format!(
            "INSERT INTO coordinator_rules ({RULE_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (team_id, slug) DO UPDATE SET name = EXCLUDED.name, yaml_spec = EXCLUDED.yaml_spec, \
             enabled = EXCLUDED.enabled, updated_at = EXCLUDED.updated_at RETURNING {RULE_COLS}"
        ), rule.id, rule.team_id, &rule.slug, &rule.name, &rule.yaml_spec, rule.enabled, rule.created_by, rule.created_at, rule.updated_at);
        Ok(row_to_coordinator_rule(&row))
    }

    async fn list_coordinator_rules(&self, team_id: Uuid) -> BiomeResult<Vec<CoordinatorRuleRecord>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {RULE_COLS} FROM coordinator_rules WHERE team_id = $1 ORDER BY slug ASC"), team_id).iter().map(row_to_coordinator_rule).collect())
    }

    async fn delete_coordinator_rule(&self, team_id: Uuid, slug: &str) -> BiomeResult<()> {
        pg_q!(&self.pool, execute, "DELETE FROM coordinator_rules WHERE team_id = $1 AND slug = $2", team_id, slug);
        Ok(())
    }

    async fn get_coordinator_config(&self, team_id: Uuid) -> BiomeResult<CoordinatorConfig> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {COORD_CFG_COLS} FROM coordinator_configs WHERE team_id = $1"), team_id)
            .as_ref().map(row_to_coordinator_config).unwrap_or_else(|| CoordinatorConfig::default_for_team(team_id)))
    }

    async fn upsert_coordinator_config(&self, cfg: CoordinatorConfig) -> BiomeResult<CoordinatorConfig> {
        let worker_skills_val = serde_json::to_value(&cfg.worker_skills).map_err(|e| BiomeError::Internal(e.to_string()))?;
        pg_q!(&self.pool, execute, &format!(
            "INSERT INTO coordinator_configs ({COORD_CFG_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (team_id) DO UPDATE SET enabled = EXCLUDED.enabled, llm_mode = EXCLUDED.llm_mode, \
             system_prompt = EXCLUDED.system_prompt, max_targets = EXCLUDED.max_targets, \
             min_confidence = EXCLUDED.min_confidence, spawn_approval_required = EXCLUDED.spawn_approval_required, \
             worker_skills = EXCLUDED.worker_skills, updated_at = EXCLUDED.updated_at"
        ), cfg.team_id, cfg.enabled, &cfg.llm_mode, &cfg.system_prompt, cfg.max_targets, cfg.min_confidence, cfg.spawn_approval_required, worker_skills_val, cfg.updated_at);
        Ok(cfg)
    }

    async fn get_team_model_config(&self, team_id: Uuid) -> BiomeResult<Option<TeamModelConfig>> {
        Ok(pg_q!(&self.pool, fetch_optional, &format!("SELECT {MODEL_CFG_COLS} FROM team_model_configs WHERE team_id = $1"), team_id).as_ref().map(row_to_team_model_config))
    }

    async fn upsert_team_model_config(&self, cfg: TeamModelConfig) -> BiomeResult<TeamModelConfig> {
        pg_q!(&self.pool, execute, &format!(
            "INSERT INTO team_model_configs ({MODEL_CFG_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
             ON CONFLICT (team_id) DO UPDATE SET coordinator_provider = EXCLUDED.coordinator_provider, \
             coordinator_model = EXCLUDED.coordinator_model, scribe_provider = EXCLUDED.scribe_provider, \
             scribe_model = EXCLUDED.scribe_model, embedding_provider = EXCLUDED.embedding_provider, \
             embedding_model = EXCLUDED.embedding_model, updated_at = EXCLUDED.updated_at"
        ), cfg.team_id, &cfg.coordinator_provider, &cfg.coordinator_model, &cfg.scribe_provider,
            &cfg.scribe_model, &cfg.embedding_provider, &cfg.embedding_model, cfg.updated_at);
        Ok(cfg)
    }

    async fn record_coordinator_dispatch(&self, dispatch: CoordinatorDispatch) -> BiomeResult<CoordinatorDispatch> {
        let targets_val = serde_json::to_value(&dispatch.targets).map_err(|e| BiomeError::Internal(e.to_string()))?;
        pg_q!(&self.pool, execute, &format!("INSERT INTO coordinator_dispatches ({DISP_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"),
            dispatch.id, dispatch.rule_id, &dispatch.rule_slug, &dispatch.decider_kind, &dispatch.reasoning,
            dispatch.team_id, dispatch.event_id, &dispatch.status, targets_val, &dispatch.error, dispatch.dispatched_at);
        Ok(dispatch)
    }

    async fn list_coordinator_dispatches(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<CoordinatorDispatch>> {
        let clamped = limit.clamp(0, 1000);
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {DISP_COLS} FROM coordinator_dispatches WHERE team_id = $1 ORDER BY dispatched_at DESC LIMIT $2"), team_id, clamped).iter().map(row_to_coordinator_dispatch).collect())
    }

    async fn upsert_team_secret(&self, secret: TeamSecretRecord) -> BiomeResult<TeamSecretMetadata> {
        let row = pg_q!(&self.pool, fetch_one, &format!(
            "INSERT INTO team_secrets (id, team_id, name, description, encrypted_value, created_by, created_at, updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (team_id, name) DO UPDATE SET \
             description = EXCLUDED.description, encrypted_value = EXCLUDED.encrypted_value, \
             updated_at = EXCLUDED.updated_at RETURNING {SEC_META_COLS}"
        ), secret.id, secret.team_id, &secret.name, &secret.description, &secret.encrypted_value, secret.created_by, secret.created_at, secret.updated_at);
        Ok(row_to_team_secret_metadata(&row))
    }

    async fn get_team_secret(&self, team_id: Uuid, name: &str) -> BiomeResult<Option<TeamSecretRecord>> {
        Ok(pg_q!(&self.pool, fetch_optional,
            "SELECT id, team_id, name, description, encrypted_value, created_by, created_at, updated_at \
             FROM team_secrets WHERE team_id = $1 AND name = $2",
            team_id, name
        ).as_ref().map(row_to_team_secret))
    }

    async fn list_team_secrets(&self, team_id: Uuid) -> BiomeResult<Vec<TeamSecretMetadata>> {
        Ok(pg_q!(&self.pool, fetch_all, &format!("SELECT {SEC_META_COLS} FROM team_secrets WHERE team_id = $1 ORDER BY name ASC"), team_id).iter().map(row_to_team_secret_metadata).collect())
    }

    async fn delete_team_secret(&self, team_id: Uuid, name: &str) -> BiomeResult<()> {
        pg_q!(&self.pool, execute, "DELETE FROM team_secrets WHERE team_id = $1 AND name = $2", team_id, name);
        Ok(())
    }

    async fn create_cli_auth_session(&self, session: CliAuthSessionRecord) -> BiomeResult<()> {
        let _ = sqlx::query("DELETE FROM cli_auth_sessions WHERE expires_at <= NOW() OR status = 'consumed'")
            .execute(&self.pool).await;
        let user_json = session.user.as_ref().map(serde_json::to_value).transpose().map_err(|e| BiomeError::Internal(e.to_string()))?;
        pg_q!(&self.pool, execute, &format!("INSERT INTO cli_auth_sessions ({CLI_AUTH_COLS}) VALUES ($1,$2,$3,$4,$5,$6,$7)"),
            session.id, &session.poll_token_hash, &session.status, &session.auth_token, user_json, session.created_at, session.expires_at);
        Ok(())
    }

    async fn is_cli_auth_session_pending(&self, session_id: Uuid) -> BiomeResult<bool> {
        let row = pg_q!(
            &self.pool, fetch_optional,
            "SELECT id FROM cli_auth_sessions WHERE id = $1 AND status = 'pending' AND expires_at > NOW()",
            session_id
        );
        Ok(row.is_some())
    }

    async fn complete_cli_auth_session(&self, session_id: Uuid, auth_token: &str, user: &User) -> BiomeResult<bool> {
        let user_json = serde_json::to_value(user).map_err(|e| BiomeError::Internal(e.to_string()))?;
        Ok(pg_q!(&self.pool, execute,
            "UPDATE cli_auth_sessions SET status = 'completed', auth_token = $2, user_json = $3 \
             WHERE id = $1 AND status = 'pending' AND expires_at > NOW()",
            session_id, auth_token, user_json
        ).rows_affected() > 0)
    }

    async fn poll_cli_auth_session(&self, session_id: Uuid, poll_token_hash: &str) -> BiomeResult<Option<CliAuthSessionRecord>> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        let Some(r) = sqlx::query(&format!("SELECT {CLI_AUTH_COLS} FROM cli_auth_sessions WHERE id = $1 AND poll_token_hash = $2 FOR UPDATE"))
            .bind(session_id).bind(poll_token_hash).fetch_optional(&mut *tx).await.map_err(pg_err)? else {
            return Ok(None);
        };
        let status: String = r.get("status");
        let expires_at: DateTime<Utc> = r.get("expires_at");
        let expired = expires_at <= Utc::now();
        let user_json: Option<serde_json::Value> = r.get("user_json");
        let user = if expired {
            None
        } else {
            user_json.map(serde_json::from_value).transpose().map_err(|e| BiomeError::Internal(e.to_string()))?
        };
        let record = CliAuthSessionRecord {
            id: r.get("id"),
            poll_token_hash: r.get("poll_token_hash"),
            status: if expired { "expired".to_string() } else { status.clone() },
            auth_token: if expired { None } else { r.get("auth_token") },
            user,
            created_at: r.get("created_at"),
            expires_at,
        };
        if expired || status == "completed" {
            sqlx::query("UPDATE cli_auth_sessions SET status = CASE WHEN $2 THEN 'expired' ELSE 'consumed' END, auth_token = NULL, user_json = NULL WHERE id = $1")
                .bind(session_id).bind(expired).execute(&mut *tx).await.map_err(pg_err)?;
        }
        tx.commit().await.map_err(pg_err)?;
        Ok(Some(record))
    }

    async fn list_all_team_ids(&self) -> BiomeResult<Vec<Uuid>> {
        let rows = pg_q!(&self.pool, fetch_all, "SELECT id FROM teams ORDER BY created_at ASC");
        Ok(rows.into_iter().map(|r| r.get("id")).collect())
    }

    async fn set_note_keep(&self, team_id: Uuid, note_id: Uuid, keep: bool) -> BiomeResult<Note> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        let Some(existing_row) = sqlx::query(&format!("SELECT {NOTE_COLS} FROM notes WHERE team_id = $1 AND id = $2 FOR UPDATE"))
            .bind(team_id).bind(note_id).fetch_optional(&mut *tx).await.map_err(pg_err)? else {
            return Err(BiomeError::NotFound("note not found".into()));
        };
        let mut note = row_to_note(&existing_row);
        apply_keep_tag(&mut note.tags, keep);
        let now = Utc::now();
        let row = sqlx::query(&format!("UPDATE notes SET tags = $3, updated_at = $4 WHERE team_id = $1 AND id = $2 RETURNING {NOTE_COLS}"))
            .bind(team_id).bind(note_id).bind(&note.tags).bind(now).fetch_one(&mut *tx).await.map_err(pg_err)?;
        sqlx::query("UPDATE biome_embeddings SET tags = $3 WHERE team_id = $1 AND item_kind = 'note' AND item_id = $2")
            .bind(team_id).bind(note_id).bind(&note.tags).execute(&mut *tx).await.map_err(pg_err)?;
        sqlx::query(
            "UPDATE biome_embeddings SET tags = $3 WHERE team_id = $1 AND item_kind = 'attachment' \
             AND item_id IN (SELECT id FROM note_attachments WHERE team_id = $1 AND note_id = $2)"
        ).bind(team_id).bind(note_id).bind(&note.tags).execute(&mut *tx).await.map_err(pg_err)?;
        tx.commit().await.map_err(pg_err)?;
        Ok(row_to_note(&row))
    }

    async fn compact_team(&self, team_id: Uuid, plan: &CompactionPlan) -> BiomeResult<CompactionOutcome> {
        let mut tx = self.pool.begin().await.map_err(pg_err)?;
        let mut report = CompactionReport { team_id, dry_run: plan.dry_run, compacted_at: plan.now, ..Default::default() };
        let mut blob_uris = Vec::new();
        let mut seen_uris = HashSet::new();
        let mut push_uri = |uri: String| {
            if !uri.is_empty() && seen_uris.insert(uri.clone()) {
                blob_uris.push(uri);
            }
        };

        let event_rows = sqlx::query("SELECT id, provider_slug, payload_blob_uri, ingested_at FROM events WHERE team_id = $1")
            .bind(team_id).fetch_all(&mut *tx).await.map_err(pg_err)?;
        let mut prune_event_ids = Vec::new();
        let mut prune_event_set = HashSet::new();
        for r in event_rows {
            let id: Uuid = r.get("id");
            let prov: String = r.get("provider_slug");
            let uri: String = r.get("payload_blob_uri");
            let ingested_at: DateTime<Utc> = r.get("ingested_at");
            match event_compaction_decision(&prov, ingested_at, plan) {
                EventCompactionDecision::KeepByProvider => report.events_kept_by_provider += 1,
                EventCompactionDecision::KeepRecent => {}
                EventCompactionDecision::Prune => {
                    prune_event_ids.push(id);
                    prune_event_set.insert(id);
                    push_uri(uri);
                }
            }
        }
        report.events_removed = prune_event_ids.len() as u64;

        let log_cutoff = plan.now.checked_sub_signed(safe_duration_secs(plan.log_retention_seconds)).unwrap_or(DateTime::<Utc>::MIN_UTC);
        let hook_rows = sqlx::query("SELECT id, event_id, executed_at FROM hook_executions WHERE team_id = $1 ORDER BY executed_at DESC")
            .bind(team_id).fetch_all(&mut *tx).await.map_err(pg_err)?;
        let mut prune_hook_exec_ids = Vec::new();
        let mut kept_hooks = 0usize;
        for r in hook_rows {
            let id: Uuid = r.get("id");
            let eid: Uuid = r.get("event_id");
            let ts: DateTime<Utc> = r.get("executed_at");
            if prune_event_set.contains(&eid) || ts <= log_cutoff || kept_hooks >= plan.max_log_entries {
                prune_hook_exec_ids.push(id);
            } else {
                kept_hooks += 1;
            }
        }
        report.hook_executions_removed = prune_hook_exec_ids.len() as u64;

        let disp_rows = sqlx::query("SELECT id, event_id, dispatched_at FROM coordinator_dispatches WHERE team_id = $1 ORDER BY dispatched_at DESC")
            .bind(team_id).fetch_all(&mut *tx).await.map_err(pg_err)?;
        let mut prune_disp_ids = Vec::new();
        let mut kept_disps = 0usize;
        for r in disp_rows {
            let id: Uuid = r.get("id");
            let eid: Uuid = r.get("event_id");
            let ts: DateTime<Utc> = r.get("dispatched_at");
            if prune_event_set.contains(&eid) || ts <= log_cutoff || kept_disps >= plan.max_log_entries {
                prune_disp_ids.push(id);
            } else {
                kept_disps += 1;
            }
        }
        report.coordinator_dispatches_removed = prune_disp_ids.len() as u64;

        let turn_cutoff = plan.now.checked_sub_signed(safe_duration_secs(plan.turn_retention_seconds)).unwrap_or(DateTime::<Utc>::MIN_UTC);
        let turn_rows = sqlx::query("SELECT id, content_blob_uri FROM session_turns WHERE team_id = $1 AND created_at <= $2")
            .bind(team_id).bind(turn_cutoff).fetch_all(&mut *tx).await.map_err(pg_err)?;
        let mut prune_turn_ids = Vec::new();
        for r in turn_rows {
            prune_turn_ids.push(r.get::<Uuid, _>("id"));
            push_uri(r.get("content_blob_uri"));
        }
        report.session_turns_removed = prune_turn_ids.len() as u64;

        let note_lock = if plan.dry_run { "" } else { " FOR UPDATE" };
        let note_rows = sqlx::query(&format!(
            "SELECT {NOTE_COLS} FROM notes WHERE team_id = $1 \
             AND (valid_until IS NOT NULL OR superseded_by_note_id IS NOT NULL \
             OR metadata->'message_attachment_bundle' = 'true'::jsonb){note_lock}"
        )).bind(team_id).fetch_all(&mut *tx).await.map_err(pg_err)?;
        let mut prune_note_ids = Vec::new();
        for r in note_rows {
            let note = row_to_note(&r);
            match note_compaction_decision(&note, plan) {
                NoteCompactionDecision::KeepActive => {}
                NoteCompactionDecision::KeepByTag => report.notes_kept_by_tag += 1,
                NoteCompactionDecision::Prune => {
                    prune_note_ids.push(note.id);
                    push_uri(note.content_blob_uri);
                }
            }
        }
        report.notes_removed = prune_note_ids.len() as u64;

        let mut prune_att_ids = Vec::new();
        if !prune_note_ids.is_empty() {
            let att_rows = sqlx::query("SELECT id, blob_uri FROM note_attachments WHERE team_id = $1 AND note_id = ANY($2)")
                .bind(team_id).bind(&prune_note_ids).fetch_all(&mut *tx).await.map_err(pg_err)?;
            for r in att_rows {
                prune_att_ids.push(r.get::<Uuid, _>("id"));
                push_uri(r.get("blob_uri"));
            }
        }
        report.attachments_removed = prune_att_ids.len() as u64;

        let mut emb_item_kinds: Vec<String> = Vec::new();
        let mut emb_item_ids: Vec<Uuid> = Vec::new();
        for id in &prune_event_ids { emb_item_kinds.push("event".into()); emb_item_ids.push(*id); }
        for id in &prune_turn_ids { emb_item_kinds.push("session_turn".into()); emb_item_ids.push(*id); }
        for id in &prune_note_ids { emb_item_kinds.push("note".into()); emb_item_ids.push(*id); }
        for id in &prune_att_ids { emb_item_kinds.push("attachment".into()); emb_item_ids.push(*id); }

        if plan.dry_run {
            let emb_row = sqlx::query(
                "SELECT COUNT(*)::bigint AS cnt FROM biome_embeddings WHERE team_id = $1 \
                 AND ((valid_until IS NOT NULL AND valid_until <= $2 \
                 AND NOT EXISTS (SELECT 1 FROM unnest(tags) AS t WHERE LOWER(BTRIM(t)) = 'keep')) \
                 OR (item_kind, item_id) IN (SELECT * FROM UNNEST($3::text[], $4::uuid[])))"
            ).bind(team_id).bind(plan.now).bind(&emb_item_kinds).bind(&emb_item_ids).fetch_one(&mut *tx).await.map_err(pg_err)?;
            report.embeddings_removed = emb_row.get::<i64, _>("cnt").max(0) as u64;
            report.blobs_removed = blob_uris.len() as u64;
            tx.rollback().await.map_err(pg_err)?;
        } else {
            if !prune_hook_exec_ids.is_empty() {
                sqlx::query("DELETE FROM hook_executions WHERE team_id = $1 AND id = ANY($2)")
                    .bind(team_id).bind(&prune_hook_exec_ids).execute(&mut *tx).await.map_err(pg_err)?;
            }
            if !prune_disp_ids.is_empty() {
                sqlx::query("DELETE FROM coordinator_dispatches WHERE team_id = $1 AND id = ANY($2)")
                    .bind(team_id).bind(&prune_disp_ids).execute(&mut *tx).await.map_err(pg_err)?;
            }
            if !prune_event_ids.is_empty() {
                sqlx::query("DELETE FROM events WHERE team_id = $1 AND id = ANY($2)")
                    .bind(team_id).bind(&prune_event_ids).execute(&mut *tx).await.map_err(pg_err)?;
            }
            if !prune_turn_ids.is_empty() {
                sqlx::query("DELETE FROM session_turns WHERE team_id = $1 AND id = ANY($2)")
                    .bind(team_id).bind(&prune_turn_ids).execute(&mut *tx).await.map_err(pg_err)?;
            }
            if !prune_note_ids.is_empty() {
                sqlx::query("DELETE FROM notes WHERE team_id = $1 AND id = ANY($2)")
                    .bind(team_id).bind(&prune_note_ids).execute(&mut *tx).await.map_err(pg_err)?;
            }
            report.embeddings_removed = sqlx::query(
                "DELETE FROM biome_embeddings WHERE team_id = $1 \
                 AND ((valid_until IS NOT NULL AND valid_until <= $2 \
                 AND NOT EXISTS (SELECT 1 FROM unnest(tags) AS t WHERE LOWER(BTRIM(t)) = 'keep')) \
                 OR (item_kind, item_id) IN (SELECT * FROM UNNEST($3::text[], $4::uuid[])))"
            ).bind(team_id).bind(plan.now).bind(&emb_item_kinds).bind(&emb_item_ids).execute(&mut *tx).await.map_err(pg_err)?.rows_affected();
            tx.commit().await.map_err(pg_err)?;
        }

        Ok(CompactionOutcome { report, blob_uris_to_delete: blob_uris })
    }
}

#[derive(Default)]
pub struct MemoryMetadataStore {
    state: Arc<RwLock<MemState>>,
    persist_path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct StoredTeamSecretRecord {
    id: Uuid,
    team_id: Uuid,
    name: String,
    description: Option<String>,
    encrypted_value: String,
    created_by: Uuid,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

mod map_as_vec {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;
    use std::hash::Hash;

    pub fn serialize<K: Serialize, V: Serialize, S: Serializer>(map: &HashMap<K, V>, s: S) -> Result<S::Ok, S::Error> {
        let entries: Vec<(&K, &V)> = map.iter().collect();
        entries.serialize(s)
    }

    pub fn deserialize<'de, K: Deserialize<'de> + Eq + Hash, V: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<HashMap<K, V>, D::Error> {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}

mod secret_map {
    use super::{StoredTeamSecretRecord, TeamSecretRecord};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;
    use uuid::Uuid;

    pub fn serialize<S: Serializer>(map: &HashMap<(Uuid, String), TeamSecretRecord>, s: S) -> Result<S::Ok, S::Error> {
        let items: Vec<StoredTeamSecretRecord> = map.values().map(|r| StoredTeamSecretRecord {
            id: r.id, team_id: r.team_id, name: r.name.clone(), description: r.description.clone(),
            encrypted_value: r.encrypted_value.clone(), created_by: r.created_by, created_at: r.created_at, updated_at: r.updated_at,
        }).collect();
        items.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<HashMap<(Uuid, String), TeamSecretRecord>, D::Error> {
        Ok(Vec::<StoredTeamSecretRecord>::deserialize(d)?.into_iter().map(|r| {
            let rec = TeamSecretRecord {
                id: r.id, team_id: r.team_id, name: r.name, description: r.description,
                encrypted_value: r.encrypted_value, created_by: r.created_by, created_at: r.created_at, updated_at: r.updated_at,
            };
            ((rec.team_id, rec.name.clone()), rec)
        }).collect())
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct MemState {
    users: HashMap<Uuid, User>,
    api_tokens: HashMap<String, ApiTokenRecord>,
    teams: HashMap<Uuid, Team>,
    #[serde(default, with = "map_as_vec")]
    memberships: HashMap<(Uuid, Uuid), TeamMembership>,
    #[serde(default)]
    removed_members: HashSet<(Uuid, Uuid)>,
    notes: HashMap<Uuid, Note>,
    attachments: HashMap<Uuid, NoteAttachment>,
    #[serde(default, with = "map_as_vec")]
    providers: HashMap<(Uuid, String), ProviderRecord>,
    #[serde(default, with = "map_as_vec")]
    hooks: HashMap<(Uuid, String), HookRecord>,
    events: HashMap<Uuid, BiomeEvent>,
    hook_executions: Vec<HookExecution>,
    #[serde(default, with = "map_as_vec")]
    embeddings: HashMap<(String, Uuid), BiomeEmbeddingRecord>,
    sessions: HashMap<Uuid, AgentSession>,
    session_turns: Vec<SessionTurn>,
    threads: HashMap<Uuid, Thread>,
    thread_messages: Vec<ThreadMessage>,
    scribe_configs: HashMap<Uuid, ScribeConfig>,
    session_summaries: HashMap<Uuid, SessionSummary>,
    coordinator_configs: HashMap<Uuid, CoordinatorConfig>,
    team_model_configs: HashMap<Uuid, TeamModelConfig>,
    team_invites: HashMap<String, TeamInvite>,
    #[serde(default, with = "map_as_vec")]
    coordinator_rules: HashMap<(Uuid, String), CoordinatorRuleRecord>,
    coordinator_dispatches: Vec<CoordinatorDispatch>,
    #[serde(default, with = "secret_map")]
    team_secrets: HashMap<(Uuid, String), TeamSecretRecord>,
    cli_auth_sessions: HashMap<Uuid, CliAuthSessionRecord>,
    user_online_metadata: HashMap<Uuid, (Vec<String>, Option<String>, Vec<String>)>,
}

fn write_atomic_bytes(path: &Path, data: &[u8]) -> BiomeResult<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        if let Ok(meta) = std::fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() {
                return Err(BiomeError::Storage(format!("refusing to write local metadata into symlinked directory `{}`", parent.display())));
            }
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent).map_err(|e| BiomeError::Storage(format!("failed creating local metadata dir `{}`: {}", parent.display(), e)))?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(BiomeError::Storage(format!("failed persisting local metadata `{}`: {}", path.display(), e)));
    }
    Ok(())
}

fn persist_mem_state(path: &Path, st: &MemState) -> BiomeResult<()> {
    let data = serde_json::to_vec(st).map_err(|e| BiomeError::Storage(format!("failed serializing local metadata: {}", e)))?;
    write_atomic_bytes(path, &data)
}

fn collect_sorted_by<T>(iter: impl Iterator<Item = T>, cmp: impl FnMut(&T, &T) -> std::cmp::Ordering) -> Vec<T> {
    let mut out: Vec<T> = iter.collect();
    out.sort_by(cmp);
    out
}

fn collect_desc_limit<T, K: Ord>(iter: impl Iterator<Item = T>, key: impl Fn(&T) -> K, limit: i64) -> Vec<T> {
    let mut out: Vec<T> = iter.collect();
    out.sort_by(|a, b| key(b).cmp(&key(a)));
    out.truncate(limit.max(0) as usize);
    out
}

impl MemoryMetadataStore {
    pub fn new() -> Self { Self::default() }

    pub fn open_file(path: impl Into<PathBuf>) -> BiomeResult<Self> {
        let path = path.into();
        let state = if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(BiomeError::Storage(format!("refusing to read non-regular local metadata file `{}`", path.display())));
            }
            let raw = std::fs::read(&path).map_err(|e| BiomeError::Storage(format!("failed reading local metadata file `{}`: {}", path.display(), e)))?;
            if raw.is_empty() {
                MemState::default()
            } else {
                serde_json::from_slice(&raw).map_err(|e| BiomeError::Storage(format!("failed parsing local metadata file `{}`: {}", path.display(), e)))?
            }
        } else {
            let st = MemState::default();
            persist_mem_state(&path, &st)?;
            st
        };
        Ok(Self { state: Arc::new(RwLock::new(state)), persist_path: Some(path) })
    }

    async fn mutate_state<T>(&self, f: impl FnOnce(&mut MemState) -> BiomeResult<T>) -> BiomeResult<T> {
        let Some(path) = self.persist_path.clone() else {
            let mut guard = self.state.write().await;
            return f(&mut guard);
        };
        let mut guard = self.state.clone().write_owned().await;
        let mut next = guard.clone();
        let out = f(&mut next)?;
        let commit_task = tokio::spawn(async move {
            let persist_res = tokio::task::spawn_blocking(move || -> BiomeResult<MemState> {
                persist_mem_state(&path, &next)?;
                Ok(next)
            })
            .await
            .map_err(|e| BiomeError::Storage(format!("local metadata persist task failed: {}", e)))?;
            let committed = persist_res?;
            *guard = committed;
            Ok::<(), BiomeError>(())
        });
        commit_task
            .await
            .map_err(|e| BiomeError::Storage(format!("local metadata commit join failed: {}", e)))??;
        Ok(out)
    }
}

#[async_trait]
impl MetadataStore for MemoryMetadataStore {
    async fn upsert_google_user(&self, google_sub: &str, email: &str, display_name: &str, avatar_url: Option<&str>, hosted_domain: Option<&str>) -> BiomeResult<User> {
        let norm_email = email.trim().to_ascii_lowercase();
        let norm_hd = hosted_domain.map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty());
        self.mutate_state(|st| {
            if let Some(existing_id) = st.users.values().find(|u| u.google_sub == google_sub).map(|u| u.id) {
                if st.users.values().any(|u| u.id != existing_id && u.email.eq_ignore_ascii_case(&norm_email)) {
                    return Err(BiomeError::Conflict("user email already exists".into()));
                }
                let existing = st.users.get_mut(&existing_id).unwrap();
                existing.email = norm_email;
                existing.display_name = display_name.to_string();
                existing.hosted_domain = norm_hd;
                if let Some(av) = avatar_url {
                    existing.avatar_url = Some(av.to_string());
                }
                return Ok(existing.clone());
            }
            if st.users.values().any(|u| u.email.eq_ignore_ascii_case(&norm_email)) {
                return Err(BiomeError::Conflict("user email already exists".into()));
            }
            let user = User {
                id: Uuid::new_v4(), google_sub: google_sub.to_string(), email: norm_email,
                display_name: display_name.to_string(), avatar_url: avatar_url.map(str::to_string),
                default_team_id: None, preferred_harness: None, hosted_domain: norm_hd, last_online_at: None, created_at: Utc::now(),
            };
            st.users.insert(user.id, user.clone());
            Ok(user)
        }).await
    }

    async fn get_user_by_id(&self, id: Uuid) -> BiomeResult<Option<User>> {
        Ok(self.state.read().await.users.get(&id).cloned())
    }

    async fn get_user_by_email(&self, email: &str) -> BiomeResult<Option<User>> {
        Ok(self.state.read().await.users.values().find(|u| u.email.eq_ignore_ascii_case(email)).cloned())
    }

    async fn set_user_default_team(&self, user_id: Uuid, team_id: Option<Uuid>) -> BiomeResult<User> {
        self.mutate_state(|st| {
            let user = st.users.get_mut(&user_id).ok_or_else(|| BiomeError::NotFound("user not found".into()))?;
            user.default_team_id = team_id;
            Ok(user.clone())
        }).await
    }

    async fn set_user_preferred_harness(&self, user_id: Uuid, preferred_harness: Option<&str>) -> BiomeResult<User> {
        self.mutate_state(|st| {
            let user = st.users.get_mut(&user_id).ok_or_else(|| BiomeError::NotFound("user not found".into()))?;
            user.preferred_harness = preferred_harness.map(str::to_string);
            Ok(user.clone())
        }).await
    }

    async fn record_user_presence(&self, user_id: Uuid, preferred_harness: Option<&str>, available_harnesses: &[String], hostname: Option<&str>, workspace_paths: &[String]) -> BiomeResult<User> {
        self.mutate_state(|st| {
            let user = st.users.get_mut(&user_id).ok_or_else(|| BiomeError::NotFound("user not found".into()))?;
            user.last_online_at = Some(Utc::now());
            if let Some(pref) = preferred_harness {
                user.preferred_harness = Some(pref.to_string());
            } else if user.preferred_harness.is_none() {
                user.preferred_harness = available_harnesses.first().cloned();
            }
            let cloned = user.clone();
            st.user_online_metadata.insert(user_id, (available_harnesses.to_vec(), hostname.map(str::to_string), workspace_paths.to_vec()));
            Ok(cloned)
        }).await
    }

    async fn list_online_team_members(&self, team_id: Uuid, online_since: DateTime<Utc>) -> BiomeResult<Vec<OnlineTeamMember>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(
            st.memberships.values().filter(|m| m.team_id == team_id).filter_map(|m| {
                let u = st.users.get(&m.user_id)?;
                let last_online_at = u.last_online_at.filter(|&ts| ts >= online_since)?;
                let (available_harnesses, workspace_paths) =
                    st.user_online_metadata.get(&u.id).map(|(a, _, w)| (a.clone(), w.clone())).unwrap_or_default();
                Some(OnlineTeamMember {
                    user_id: u.id, email: u.email.clone(), display_name: u.display_name.clone(),
                    preferred_harness: u.preferred_harness.clone(), available_harnesses, last_online_at, workspace_paths,
                })
            }),
            |a, b| b.last_online_at.cmp(&a.last_online_at),
        ))
    }

    async fn create_api_token(&self, record: ApiTokenRecord) -> BiomeResult<ApiTokenRecord> {
        self.mutate_state(|st| {
            if st.api_tokens.contains_key(&record.token_hash)
                || st.api_tokens.values().any(|t| t.id == record.id)
            {
                return Err(BiomeError::Conflict("API token already exists".into()));
            }
            st.api_tokens.insert(record.token_hash.clone(), record.clone());
            Ok(record)
        }).await
    }

    async fn find_user_by_token_hash(&self, token_hash: &str) -> BiomeResult<Option<User>> {
        let st = self.state.read().await;
        let Some(tok) = st.api_tokens.get(token_hash) else { return Ok(None); };
        if tok.expires_at.is_some_and(|exp| exp <= Utc::now()) { return Ok(None); }
        Ok(st.users.get(&tok.user_id).cloned())
    }

    async fn create_team(&self, team: Team) -> BiomeResult<Team> {
        self.mutate_state(|st| {
            if st.teams.values().any(|t| t.slug == team.slug) {
                return Err(BiomeError::Conflict(format!("team slug `{}` already exists", team.slug)));
            }
            st.teams.insert(team.id, team.clone());
            Ok(team)
        }).await
    }

    async fn get_team_by_id(&self, team_id: Uuid) -> BiomeResult<Option<Team>> {
        Ok(self.state.read().await.teams.get(&team_id).cloned())
    }

    async fn update_team_auto_join_domain(&self, team_id: Uuid, domain: Option<String>) -> BiomeResult<Team> {
        self.mutate_state(|st| {
            let team = st.teams.get_mut(&team_id).ok_or_else(|| BiomeError::NotFound("team not found".into()))?;
            team.auto_join_domain = domain;
            Ok(team.clone())
        }).await
    }

    async fn find_teams_by_auto_join_domain(&self, domain: &str) -> BiomeResult<Vec<Team>> {
        let target = domain.trim().to_ascii_lowercase();
        let st = self.state.read().await;
        Ok(collect_sorted_by(
            st.teams.values().filter(|t| t.auto_join_domain.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(&target))).cloned(),
            |a, b| a.created_at.cmp(&b.created_at),
        ))
    }

    async fn create_team_invite(&self, invite: TeamInvite) -> BiomeResult<TeamInvite> {
        self.mutate_state(|st| {
            if st.team_invites.contains_key(&invite.code) {
                return Err(BiomeError::Conflict("invite code already exists".into()));
            }
            st.team_invites.insert(invite.code.clone(), invite.clone());
            Ok(invite)
        }).await
    }

    async fn list_team_invites(&self, team_id: Uuid) -> BiomeResult<Vec<TeamInvite>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.team_invites.values().filter(|i| i.team_id == team_id).cloned(), |a, b| b.created_at.cmp(&a.created_at)))
    }

    async fn revoke_team_invite(&self, team_id: Uuid, code: &str) -> BiomeResult<bool> {
        self.mutate_state(|st| {
            if let Some(inv) = st.team_invites.get_mut(code).filter(|i| i.team_id == team_id && i.revoked_at.is_none()) {
                inv.revoked_at = Some(Utc::now());
                return Ok(true);
            }
            Ok(false)
        }).await
    }

    async fn redeem_team_invite(&self, code: &str, user_id: Uuid) -> BiomeResult<(Team, TeamRole)> {
        self.mutate_state(|st| {
            let inv = st.team_invites.get(code).cloned().ok_or_else(|| BiomeError::NotFound(format!("invite code `{}` not found", code)))?;
            if inv.revoked_at.is_some() { return Err(BiomeError::BadRequest("invite code has been revoked".into())); }
            if inv.expires_at.is_some_and(|exp| exp <= Utc::now()) { return Err(BiomeError::BadRequest("invite code has expired".into())); }
            let team = st.teams.get(&inv.team_id).cloned().ok_or_else(|| BiomeError::NotFound("team not found".into()))?;
            if let Some(existing) = st.memberships.get(&(inv.team_id, user_id)) {
                return Ok((team, existing.role));
            }
            if inv.max_uses.is_some_and(|max_u| inv.uses_count >= max_u) {
                return Err(BiomeError::BadRequest("invite code has reached its usage limit or expired".into()));
            }
            if let Some(inv_mut) = st.team_invites.get_mut(code) { inv_mut.uses_count += 1; }
            st.memberships.insert((inv.team_id, user_id), TeamMembership { team_id: inv.team_id, user_id, role: inv.role, joined_at: Utc::now() });
            st.removed_members.remove(&(inv.team_id, user_id));
            if let Some(u) = st.users.get_mut(&user_id).filter(|u| u.default_team_id.is_none()) {
                u.default_team_id = Some(inv.team_id);
            }
            Ok((team, inv.role))
        }).await
    }

    async fn upsert_membership(&self, membership: TeamMembership) -> BiomeResult<TeamMembership> {
        self.mutate_state(|st| {
            st.memberships.insert((membership.team_id, membership.user_id), membership.clone());
            st.removed_members.remove(&(membership.team_id, membership.user_id));
            if let Some(u) = st.users.get_mut(&membership.user_id).filter(|u| u.default_team_id.is_none()) {
                u.default_team_id = Some(membership.team_id);
            }
            Ok(membership)
        }).await
    }

    async fn remove_membership(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<()> {
        self.mutate_state(|st| {
            st.memberships.remove(&(team_id, user_id));
            st.removed_members.insert((team_id, user_id));
            if st.users.get(&user_id).and_then(|u| u.default_team_id) == Some(team_id) {
                let next_team = st.memberships.values().filter(|m| m.user_id == user_id).min_by_key(|m| m.joined_at).map(|m| m.team_id);
                if let Some(u) = st.users.get_mut(&user_id) { u.default_team_id = next_team; }
            }
            Ok(())
        }).await
    }

    async fn is_member_removed(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<bool> {
        Ok(self.state.read().await.removed_members.contains(&(team_id, user_id)))
    }

    async fn get_membership(&self, team_id: Uuid, user_id: Uuid) -> BiomeResult<Option<TeamMembership>> {
        Ok(self.state.read().await.memberships.get(&(team_id, user_id)).cloned())
    }

    async fn list_user_teams(&self, user_id: Uuid) -> BiomeResult<Vec<TeamWithRole>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(
            st.memberships.values().filter(|m| m.user_id == user_id)
                .filter_map(|m| st.teams.get(&m.team_id).map(|t| TeamWithRole { team: t.clone(), role: m.role })),
            |a, b| a.team.created_at.cmp(&b.team.created_at),
        ))
    }

    async fn list_team_members(&self, team_id: Uuid) -> BiomeResult<Vec<TeamMemberInfo>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(
            st.memberships.values().filter(|m| m.team_id == team_id)
                .filter_map(|m| st.users.get(&m.user_id).map(|u| TeamMemberInfo { user: u.clone(), role: m.role, joined_at: m.joined_at })),
            |a, b| a.joined_at.cmp(&b.joined_at),
        ))
    }

    async fn create_note(&self, note: Note) -> BiomeResult<Note> {
        self.mutate_state(|st| {
            st.notes.insert(note.id, note.clone());
            Ok(note)
        }).await
    }

    async fn get_note(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Option<Note>> {
        Ok(self.state.read().await.notes.get(&note_id).filter(|n| n.team_id == team_id).cloned())
    }

    async fn delete_note(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Option<Vec<String>>> {
        self.mutate_state(|st| {
            let Some(existing) = st.notes.get(&note_id).filter(|n| n.team_id == team_id).cloned() else {
                return Ok(None);
            };
            st.notes.remove(&note_id);
            let mut uris = Vec::new();
            if !existing.content_blob_uri.is_empty() {
                uris.push(existing.content_blob_uri);
            }
            for other in st.notes.values_mut().filter(|n| n.team_id == team_id) {
                if other.superseded_by_note_id == Some(note_id) {
                    other.superseded_by_note_id = None;
                }
                if other.parent_note_id == Some(note_id) {
                    other.parent_note_id = None;
                }
            }
            let att_ids: Vec<Uuid> = st.attachments.values()
                .filter(|a| a.team_id == team_id && a.note_id == note_id)
                .map(|a| a.id)
                .collect();
            for aid in att_ids {
                if let Some(att) = st.attachments.remove(&aid) {
                    if !att.blob_uri.is_empty() {
                        uris.push(att.blob_uri);
                    }
                }
                st.embeddings.remove(&("attachment".to_string(), aid));
            }
            st.embeddings.remove(&("note".to_string(), note_id));
            Ok(Some(uris))
        }).await
    }

    async fn list_notes(&self, team_id: Uuid, tag: Option<&str>, include_superseded: bool, limit: i64) -> BiomeResult<Vec<Note>> {
        let (st, now) = (self.state.read().await, Utc::now());
        Ok(collect_desc_limit(
            st.notes.values().filter(|n| {
                n.team_id == team_id
                    && (include_superseded || (n.superseded_by_note_id.is_none() && n.valid_until.map_or(true, |v| v > now)))
                    && tag.map_or(true, |t| n.tags.iter().any(|nt| nt == t))
            }).cloned(),
            |n| n.created_at, limit,
        ))
    }

    async fn mark_note_superseded(&self, team_id: Uuid, old_note_id: Uuid, new_note_id: Uuid, superseded_at: DateTime<Utc>) -> BiomeResult<()> {
        self.mutate_state(|st| {
            if let Some(note) = st.notes.get_mut(&old_note_id).filter(|n| n.team_id == team_id) {
                note.superseded_by_note_id = Some(new_note_id);
                note.valid_until = Some(superseded_at);
                note.updated_at = superseded_at;
            }
            if let Some(emb) = st.embeddings.get_mut(&("note".to_string(), old_note_id)).filter(|e| e.team_id == team_id) {
                emb.valid_until = Some(superseded_at);
            }
            let att_ids: Vec<Uuid> = st.attachments.values()
                .filter(|a| a.team_id == team_id && a.note_id == old_note_id)
                .map(|a| a.id)
                .collect();
            for att_id in att_ids {
                if let Some(emb) = st.embeddings.get_mut(&("attachment".to_string(), att_id)).filter(|e| e.team_id == team_id) {
                    emb.valid_until = Some(superseded_at);
                }
            }
            Ok(())
        }).await
    }

    async fn create_attachment(&self, att: NoteAttachment) -> BiomeResult<NoteAttachment> {
        self.mutate_state(|st| {
            st.attachments.insert(att.id, att.clone());
            Ok(att)
        }).await
    }

    async fn list_attachments(&self, team_id: Uuid, note_id: Uuid) -> BiomeResult<Vec<NoteAttachment>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.attachments.values().filter(|a| a.team_id == team_id && a.note_id == note_id).cloned(), |a, b| a.created_at.cmp(&b.created_at)))
    }

    async fn get_attachment(&self, team_id: Uuid, note_id: Uuid, attachment_id: Uuid) -> BiomeResult<Option<NoteAttachment>> {
        Ok(self.state.read().await.attachments.get(&attachment_id).filter(|a| a.team_id == team_id && a.note_id == note_id).cloned())
    }

    async fn upsert_provider(&self, mut provider: ProviderRecord) -> BiomeResult<ProviderRecord> {
        self.mutate_state(|st| {
            if let Some(e) = st.providers.get(&(provider.team_id, provider.slug.clone())) {
                (provider.id, provider.created_at) = (e.id, e.created_at);
            }
            st.providers.insert((provider.team_id, provider.slug.clone()), provider.clone());
            Ok(provider)
        }).await
    }

    async fn get_provider_by_slug(&self, team_id: Uuid, slug: &str) -> BiomeResult<Option<ProviderRecord>> {
        Ok(self.state.read().await.providers.get(&(team_id, slug.to_string())).cloned())
    }

    async fn list_providers(&self, team_id: Uuid) -> BiomeResult<Vec<ProviderRecord>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.providers.values().filter(|p| p.team_id == team_id).cloned(), |a, b| a.slug.cmp(&b.slug)))
    }

    async fn list_all_poll_providers(&self) -> BiomeResult<Vec<ProviderRecord>> {
        Ok(self.state.read().await.providers.values().filter(|p| p.enabled && p.source_type == "poll").cloned().collect())
    }

    async fn delete_provider(&self, team_id: Uuid, slug: &str) -> BiomeResult<()> {
        self.mutate_state(|st| {
            st.providers.remove(&(team_id, slug.to_string()));
            Ok(())
        }).await
    }

    async fn upsert_hook(&self, mut hook: HookRecord) -> BiomeResult<HookRecord> {
        self.mutate_state(|st| {
            if let Some(e) = st.hooks.get(&(hook.team_id, hook.slug.clone())) {
                (hook.id, hook.created_at) = (e.id, e.created_at);
            }
            st.hooks.insert((hook.team_id, hook.slug.clone()), hook.clone());
            Ok(hook)
        }).await
    }

    async fn list_hooks(&self, team_id: Uuid) -> BiomeResult<Vec<HookRecord>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.hooks.values().filter(|h| h.team_id == team_id).cloned(), |a, b| a.slug.cmp(&b.slug)))
    }

    async fn delete_hook(&self, team_id: Uuid, slug: &str) -> BiomeResult<()> {
        self.mutate_state(|st| {
            if let Some(removed) = st.hooks.remove(&(team_id, slug.to_string())) {
                st.hook_executions.retain(|e| !(e.team_id == team_id && e.hook_id == removed.id));
            }
            Ok(())
        }).await
    }

    async fn create_event(&self, event: BiomeEvent) -> BiomeResult<BiomeEvent> {
        self.mutate_state(|st| {
            st.events.insert(event.id, event.clone());
            Ok(event)
        }).await
    }

    async fn find_duplicate_event(&self, team_id: Uuid, provider_slug: &str, event_type: &str, external_id: Option<&str>, payload_sha256: &str) -> BiomeResult<Option<BiomeEvent>> {
        Ok(self.state.read().await.events.values().find(|e| {
            e.team_id == team_id && e.provider_slug == provider_slug && e.event_type == event_type
                && e.external_id.as_deref() == external_id && e.payload_sha256 == payload_sha256
        }).cloned())
    }

    async fn get_event(&self, team_id: Uuid, event_id: Uuid) -> BiomeResult<Option<BiomeEvent>> {
        Ok(self.state.read().await.events.get(&event_id).filter(|e| e.team_id == team_id).cloned())
    }

    async fn list_events(&self, team_id: Uuid, event_type: Option<&str>, limit: i64) -> BiomeResult<Vec<BiomeEvent>> {
        let st = self.state.read().await;
        Ok(collect_desc_limit(
            st.events.values().filter(|e| e.team_id == team_id && event_type.map_or(true, |et| e.event_type == et)).cloned(),
            |e| e.ingested_at, limit,
        ))
    }

    async fn list_provider_events_for_thread(&self, team_id: Uuid, provider_slug: &str, channel: &str, thread_ts: &str, limit: i64) -> BiomeResult<Vec<BiomeEvent>> {
        let st = self.state.read().await;
        let mut out = collect_sorted_by(
            st.events.values().filter(|e| {
                e.team_id == team_id && e.provider_slug == provider_slug
                    && e.metadata.get("channel").and_then(|v| v.as_str()) == Some(channel)
                    && e.metadata.get("thread_ts").and_then(|v| v.as_str()).or_else(|| e.metadata.get("ts").and_then(|v| v.as_str())) == Some(thread_ts)
            }).cloned(),
            |a, b| a.ingested_at.cmp(&b.ingested_at),
        );
        out.truncate(limit.max(1) as usize);
        Ok(out)
    }

    async fn record_hook_execution(&self, exec: HookExecution) -> BiomeResult<HookExecution> {
        self.mutate_state(|st| {
            st.hook_executions.push(exec.clone());
            Ok(exec)
        }).await
    }

    async fn list_hook_executions(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<HookExecution>> {
        let st = self.state.read().await;
        Ok(collect_desc_limit(st.hook_executions.iter().filter(|e| e.team_id == team_id).cloned(), |e| e.executed_at, limit))
    }

    async fn upsert_embedding(&self, record: BiomeEmbeddingRecord) -> BiomeResult<()> {
        if record.embedding.is_empty() || record.embedding.len() > 16_000 {
            return Err(BiomeError::BadRequest("embedding vector must have 1..=16000 dimensions".into()));
        }
        self.mutate_state(|st| {
            let key = (record.item_kind.clone(), record.item_id);
            if let Some(existing) = st.embeddings.get(&key) {
                if existing.team_id != record.team_id {
                    return Err(BiomeError::Forbidden("embedding item belongs to a different team".into()));
                }
            }
            st.embeddings.insert(key, record);
            Ok(())
        }).await
    }

    async fn purge_expired_embeddings(&self, team_id: Option<Uuid>, now: chrono::DateTime<Utc>) -> BiomeResult<u64> {
        self.mutate_state(|st| {
            let before = st.embeddings.len();
            st.embeddings.retain(|_, rec| {
                !(team_id.map_or(true, |t| rec.team_id == t)
                    && rec.valid_until.is_some_and(|v| v <= now)
                    && !has_keep_tag(&rec.tags))
            });
            Ok((before - st.embeddings.len()) as u64)
        }).await
    }

    async fn search_embeddings(&self, team_id: Uuid, query_embedding: &[f64], provider: Option<&str>, kind: Option<&str>, event_type: Option<&str>, tag: Option<&str>, include_superseded: bool, limit: usize) -> BiomeResult<Vec<BiomeSearchHit>> {
        let (st, now) = (self.state.read().await, Utc::now());
        let mut hits: Vec<BiomeSearchHit> = st.embeddings.values().filter(|e| {
            e.team_id == team_id
                && (include_superseded || e.valid_until.map_or(true, |v| v > now))
                && provider.map_or(true, |p| e.provider_slug == p)
                && kind.map_or(true, |k| e.item_kind == k)
                && event_type.map_or(true, |et| e.event_type.as_deref() == Some(et))
                && tag.map_or(true, |t| e.tags.iter().any(|x| x == t))
        }).map(|e| BiomeSearchHit {
            item_kind: e.item_kind.clone(), item_id: e.item_id, provider_slug: e.provider_slug.clone(),
            event_type: e.event_type.clone(), title: e.title.clone(), snippet: e.snippet.clone(),
            tags: e.tags.clone(), score: cosine_similarity(query_embedding, &e.embedding),
            session_key: None, valid_until: e.valid_until, created_at: e.created_at,
        }).collect();
        hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal).then_with(|| b.created_at.cmp(&a.created_at)));
        hits.truncate(limit);
        for hit in &mut hits {
            hit.session_key = match hit.item_kind.as_str() {
                "session_turn" => st.session_turns.iter()
                    .find(|t| t.team_id == team_id && t.id == hit.item_id)
                    .and_then(|t| st.sessions.get(&t.session_id))
                    .filter(|s| s.team_id == team_id)
                    .map(|s| s.session_key.clone()),
                "session_summary" => st.sessions.get(&hit.item_id)
                    .filter(|s| s.team_id == team_id)
                    .map(|s| s.session_key.clone()),
                _ => None,
            };
        }
        Ok(hits)
    }

    async fn upsert_agent_session(&self, mut session: AgentSession) -> BiomeResult<AgentSession> {
        self.mutate_state(|st| {
            if let Some(existing) = st.sessions.values_mut().find(|s| s.team_id == session.team_id && s.session_key == session.session_key) {
                if existing.owner_user_id != session.owner_user_id {
                    return Err(BiomeError::Forbidden("cannot modify another user's agent session".into()));
                }
                existing.agent_name = session.agent_name;
                existing.harness = session.harness;
                existing.status = session.status;
                existing.metadata = session.metadata;
                existing.last_seen_at = session.last_seen_at;
                return Ok(existing.clone());
            }
            session.last_seen_at = Utc::now();
            st.sessions.insert(session.id, session.clone());
            Ok(session)
        }).await
    }

    async fn get_agent_session_by_id(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Option<AgentSession>> {
        Ok(self.state.read().await.sessions.get(&session_id).filter(|s| s.team_id == team_id).cloned())
    }

    async fn get_agent_session_by_key(&self, team_id: Uuid, session_key: &str) -> BiomeResult<Option<AgentSession>> {
        Ok(self.state.read().await.sessions.values().find(|s| s.team_id == team_id && s.session_key == session_key).cloned())
    }

    async fn list_agent_sessions(&self, team_id: Uuid) -> BiomeResult<Vec<AgentSession>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.sessions.values().filter(|s| s.team_id == team_id).cloned(), |a, b| b.last_seen_at.cmp(&a.last_seen_at)))
    }

    async fn next_session_turn_number(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<i32> {
        let max_turn = self.state.read().await.session_turns.iter()
            .filter(|t| t.team_id == team_id && t.session_id == session_id)
            .map(|t| t.turn_number)
            .max()
            .unwrap_or(0);
        max_turn.checked_add(1).ok_or_else(|| BiomeError::BadRequest("session turn number limit reached".into()))
    }

    async fn create_session_turn(&self, turn: SessionTurn) -> BiomeResult<SessionTurn> {
        self.mutate_state(|st| {
            if st.session_turns.iter().any(|t| t.session_id == turn.session_id && t.turn_number == turn.turn_number) {
                return Err(BiomeError::Conflict("session turn already exists".into()));
            }
            st.session_turns.push(turn.clone());
            Ok(turn)
        }).await
    }

    async fn list_session_turns(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Vec<SessionTurn>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.session_turns.iter().filter(|t| t.team_id == team_id && t.session_id == session_id).cloned(), |a, b| a.turn_number.cmp(&b.turn_number)))
    }

    async fn get_session_turn(&self, team_id: Uuid, session_id: Uuid, turn_number: i32) -> BiomeResult<Option<SessionTurn>> {
        Ok(self.state.read().await.session_turns.iter().find(|t| t.team_id == team_id && t.session_id == session_id && t.turn_number == turn_number).cloned())
    }

    async fn create_thread(&self, thread: Thread) -> BiomeResult<Thread> {
        self.mutate_state(|st| {
            st.threads.insert(thread.id, thread.clone());
            Ok(thread)
        }).await
    }

    async fn get_thread(&self, team_id: Uuid, thread_id: Uuid) -> BiomeResult<Option<Thread>> {
        Ok(self.state.read().await.threads.get(&thread_id).filter(|t| t.team_id == team_id).cloned())
    }

    async fn find_direct_thread(&self, team_id: Uuid, from_session_id: Option<Uuid>, target_session_id: Uuid) -> BiomeResult<Option<Thread>> {
        Ok(self.state.read().await.threads.values().filter(|t| {
            t.team_id == team_id && match from_session_id {
                Some(from_id) => {
                    (t.from_session_id == Some(from_id) && t.target_session_id == Some(target_session_id))
                        || (t.from_session_id == Some(target_session_id) && t.target_session_id == Some(from_id))
                }
                None => t.from_session_id.is_none() && t.target_session_id == Some(target_session_id),
            }
        }).max_by_key(|t| t.updated_at).cloned())
    }

    async fn touch_thread_updated(&self, team_id: Uuid, thread_id: Uuid, updated_at: DateTime<Utc>) -> BiomeResult<()> {
        self.mutate_state(|st| {
            if let Some(t) = st.threads.get_mut(&thread_id).filter(|t| t.team_id == team_id) {
                t.updated_at = updated_at;
            }
            Ok(())
        }).await
    }

    async fn list_threads(&self, team_id: Uuid, session_id: Option<Uuid>, limit: i64) -> BiomeResult<Vec<Thread>> {
        let st = self.state.read().await;
        Ok(collect_desc_limit(
            st.threads.values().filter(|t| {
                t.team_id == team_id && session_id.map_or(true, |sid| t.from_session_id == Some(sid) || t.target_session_id == Some(sid))
            }).cloned(),
            |t| t.updated_at, limit,
        ))
    }

    async fn create_thread_message(&self, msg: ThreadMessage) -> BiomeResult<ThreadMessage> {
        self.mutate_state(|st| {
            st.thread_messages.push(msg.clone());
            Ok(msg)
        }).await
    }

    async fn list_thread_messages(&self, team_id: Uuid, thread_id: Uuid) -> BiomeResult<Vec<ThreadMessage>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.thread_messages.iter().filter(|m| m.team_id == team_id && m.thread_id == thread_id).cloned(), |a, b| a.created_at.cmp(&b.created_at)))
    }

    async fn get_scribe_config(&self, team_id: Uuid) -> BiomeResult<ScribeConfig> {
        Ok(self.state.read().await.scribe_configs.get(&team_id).cloned().unwrap_or_else(|| default_scribe_config(team_id)))
    }

    async fn upsert_scribe_config(&self, cfg: ScribeConfig) -> BiomeResult<ScribeConfig> {
        self.mutate_state(|st| {
            st.scribe_configs.insert(cfg.team_id, cfg.clone());
            Ok(cfg)
        }).await
    }

    async fn upsert_session_summary(&self, mut summary: SessionSummary) -> BiomeResult<SessionSummary> {
        self.mutate_state(|st| {
            if let Some(existing) = st.session_summaries.get(&summary.session_id) {
                if existing.team_id != summary.team_id {
                    return Err(BiomeError::Forbidden("session summary belongs to a different team".into()));
                }
                summary.id = existing.id;
            }
            st.session_summaries.insert(summary.session_id, summary.clone());
            Ok(summary)
        }).await
    }

    async fn get_session_summary(&self, team_id: Uuid, session_id: Uuid) -> BiomeResult<Option<SessionSummary>> {
        Ok(self.state.read().await.session_summaries.get(&session_id).filter(|s| s.team_id == team_id).cloned())
    }

    async fn list_session_summaries(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<SessionSummary>> {
        let st = self.state.read().await;
        Ok(collect_desc_limit(st.session_summaries.values().filter(|s| s.team_id == team_id).cloned(), |s| s.updated_at, limit))
    }

    async fn get_coordinator_config(&self, team_id: Uuid) -> BiomeResult<CoordinatorConfig> {
        Ok(self.state.read().await.coordinator_configs.get(&team_id).cloned().unwrap_or_else(|| CoordinatorConfig::default_for_team(team_id)))
    }

    async fn upsert_coordinator_config(&self, cfg: CoordinatorConfig) -> BiomeResult<CoordinatorConfig> {
        self.mutate_state(|st| {
            st.coordinator_configs.insert(cfg.team_id, cfg.clone());
            Ok(cfg)
        }).await
    }

    async fn get_team_model_config(&self, team_id: Uuid) -> BiomeResult<Option<TeamModelConfig>> {
        Ok(self.state.read().await.team_model_configs.get(&team_id).cloned())
    }

    async fn upsert_team_model_config(&self, cfg: TeamModelConfig) -> BiomeResult<TeamModelConfig> {
        self.mutate_state(|st| {
            st.team_model_configs.insert(cfg.team_id, cfg.clone());
            Ok(cfg)
        }).await
    }

    async fn upsert_coordinator_rule(&self, mut rule: CoordinatorRuleRecord) -> BiomeResult<CoordinatorRuleRecord> {
        self.mutate_state(|st| {
            if let Some(e) = st.coordinator_rules.get(&(rule.team_id, rule.slug.clone())) {
                (rule.id, rule.created_at) = (e.id, e.created_at);
            }
            st.coordinator_rules.insert((rule.team_id, rule.slug.clone()), rule.clone());
            Ok(rule)
        }).await
    }

    async fn list_coordinator_rules(&self, team_id: Uuid) -> BiomeResult<Vec<CoordinatorRuleRecord>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(st.coordinator_rules.values().filter(|r| r.team_id == team_id).cloned(), |a, b| a.slug.cmp(&b.slug)))
    }

    async fn delete_coordinator_rule(&self, team_id: Uuid, slug: &str) -> BiomeResult<()> {
        self.mutate_state(|st| {
            if let Some(removed) = st.coordinator_rules.remove(&(team_id, slug.to_string())) {
                st.coordinator_dispatches.retain(|d| !(d.team_id == team_id && d.rule_id == Some(removed.id)));
            }
            Ok(())
        }).await
    }

    async fn record_coordinator_dispatch(&self, dispatch: CoordinatorDispatch) -> BiomeResult<CoordinatorDispatch> {
        self.mutate_state(|st| {
            st.coordinator_dispatches.push(dispatch.clone());
            Ok(dispatch)
        }).await
    }

    async fn list_coordinator_dispatches(&self, team_id: Uuid, limit: i64) -> BiomeResult<Vec<CoordinatorDispatch>> {
        let st = self.state.read().await;
        Ok(collect_desc_limit(st.coordinator_dispatches.iter().filter(|d| d.team_id == team_id).cloned(), |d| d.dispatched_at, limit))
    }

    async fn upsert_team_secret(&self, mut secret: TeamSecretRecord) -> BiomeResult<TeamSecretMetadata> {
        self.mutate_state(|st| {
            if let Some(e) = st.team_secrets.get(&(secret.team_id, secret.name.clone())) {
                (secret.id, secret.created_at) = (e.id, e.created_at);
            }
            let meta = secret.to_metadata();
            st.team_secrets.insert((secret.team_id, secret.name.clone()), secret);
            Ok(meta)
        }).await
    }

    async fn get_team_secret(&self, team_id: Uuid, name: &str) -> BiomeResult<Option<TeamSecretRecord>> {
        Ok(self.state.read().await.team_secrets.get(&(team_id, name.to_string())).cloned())
    }

    async fn list_team_secrets(&self, team_id: Uuid) -> BiomeResult<Vec<TeamSecretMetadata>> {
        let st = self.state.read().await;
        Ok(collect_sorted_by(
            st.team_secrets.values().filter(|s| s.team_id == team_id).map(TeamSecretRecord::to_metadata),
            |a, b| a.name.cmp(&b.name),
        ))
    }

    async fn delete_team_secret(&self, team_id: Uuid, name: &str) -> BiomeResult<()> {
        self.mutate_state(|st| {
            st.team_secrets.remove(&(team_id, name.to_string()));
            Ok(())
        }).await
    }

    async fn create_cli_auth_session(&self, session: CliAuthSessionRecord) -> BiomeResult<()> {
        self.mutate_state(|st| {
            let now = Utc::now();
            st.cli_auth_sessions.retain(|_, rec| rec.status != "consumed" && rec.expires_at > now);
            st.cli_auth_sessions.insert(session.id, session);
            Ok(())
        }).await
    }

    async fn is_cli_auth_session_pending(&self, session_id: Uuid) -> BiomeResult<bool> {
        let st = self.state.read().await;
        Ok(st
            .cli_auth_sessions
            .get(&session_id)
            .is_some_and(|rec| rec.status == "pending" && rec.expires_at > Utc::now()))
    }

    async fn complete_cli_auth_session(&self, session_id: Uuid, auth_token: &str, user: &User) -> BiomeResult<bool> {
        self.mutate_state(|st| {
            let Some(rec) = st.cli_auth_sessions.get_mut(&session_id) else { return Ok(false); };
            if rec.status != "pending" || rec.expires_at <= Utc::now() { return Ok(false); }
            rec.status = "completed".to_string();
            rec.auth_token = Some(auth_token.to_string());
            rec.user = Some(user.clone());
            Ok(true)
        }).await
    }

    async fn poll_cli_auth_session(&self, session_id: Uuid, poll_token_hash: &str) -> BiomeResult<Option<CliAuthSessionRecord>> {
        let now = Utc::now();
        {
            let st = self.state.read().await;
            let Some(rec) = st.cli_auth_sessions.get(&session_id) else { return Ok(None); };
            if rec.poll_token_hash != poll_token_hash { return Ok(None); }
            if rec.status != "completed" && rec.expires_at > now {
                return Ok(Some(rec.clone()));
            }
        }
        self.mutate_state(|st| {
            let Some(rec) = st.cli_auth_sessions.get_mut(&session_id) else { return Ok(None); };
            if rec.poll_token_hash != poll_token_hash { return Ok(None); }
            if rec.expires_at <= now {
                rec.status = "expired".to_string();
                rec.auth_token = None;
                rec.user = None;
                return Ok(Some(rec.clone()));
            }
            let snapshot = rec.clone();
            if rec.status == "completed" {
                rec.status = "consumed".to_string();
                rec.auth_token = None;
                rec.user = None;
            }
            Ok(Some(snapshot))
        }).await
    }

    async fn list_all_team_ids(&self) -> BiomeResult<Vec<Uuid>> {
        let st = self.state.read().await;
        Ok(st.teams.keys().copied().collect())
    }

    async fn set_note_keep(&self, team_id: Uuid, note_id: Uuid, keep: bool) -> BiomeResult<Note> {
        self.mutate_state(|st| {
            let updated = {
                let note = st.notes.get_mut(&note_id)
                    .filter(|n| n.team_id == team_id)
                    .ok_or_else(|| BiomeError::NotFound("note not found".into()))?;
                apply_keep_tag(&mut note.tags, keep);
                note.updated_at = Utc::now();
                note.clone()
            };
            if let Some(emb) = st.embeddings.get_mut(&("note".to_string(), note_id)) {
                if emb.team_id == team_id {
                    emb.tags = updated.tags.clone();
                }
            }
            let att_ids: Vec<Uuid> = st.attachments.values()
                .filter(|a| a.team_id == team_id && a.note_id == note_id)
                .map(|a| a.id)
                .collect();
            for aid in att_ids {
                if let Some(emb) = st.embeddings.get_mut(&("attachment".to_string(), aid)) {
                    if emb.team_id == team_id {
                        emb.tags = updated.tags.clone();
                    }
                }
            }
            Ok(updated)
        }).await
    }

    async fn compact_team(&self, team_id: Uuid, plan: &CompactionPlan) -> BiomeResult<CompactionOutcome> {
        let compute = |st: &MemState| -> (CompactionReport, Vec<String>, HashSet<Uuid>, HashSet<Uuid>, HashSet<Uuid>, HashSet<Uuid>, HashSet<Uuid>, HashSet<Uuid>) {
            let mut report = CompactionReport { team_id, dry_run: plan.dry_run, compacted_at: plan.now, ..Default::default() };
            let mut blob_uris = Vec::new();
            let mut seen_uris = HashSet::new();
            let mut push_uri = |uri: &str| {
                if !uri.is_empty() && seen_uris.insert(uri.to_string()) {
                    blob_uris.push(uri.to_string());
                }
            };
            let mut prune_events = HashSet::new();
            for ev in st.events.values().filter(|e| e.team_id == team_id) {
                match event_compaction_decision(&ev.provider_slug, ev.ingested_at, plan) {
                    EventCompactionDecision::KeepByProvider => report.events_kept_by_provider += 1,
                    EventCompactionDecision::KeepRecent => {}
                    EventCompactionDecision::Prune => {
                        prune_events.insert(ev.id);
                        push_uri(&ev.payload_blob_uri);
                    }
                }
            }
            let log_cutoff = plan.now.checked_sub_signed(safe_duration_secs(plan.log_retention_seconds)).unwrap_or(DateTime::<Utc>::MIN_UTC);
            let mut team_hooks: Vec<&HookExecution> = st.hook_executions.iter().filter(|h| h.team_id == team_id).collect();
            team_hooks.sort_by(|a, b| b.executed_at.cmp(&a.executed_at));
            let mut prune_hooks = HashSet::new();
            let mut kept_hooks = 0usize;
            for h in team_hooks {
                if prune_events.contains(&h.event_id) || h.executed_at <= log_cutoff || kept_hooks >= plan.max_log_entries {
                    prune_hooks.insert(h.id);
                } else {
                    kept_hooks += 1;
                }
            }
            let mut team_disps: Vec<&CoordinatorDispatch> = st.coordinator_dispatches.iter().filter(|d| d.team_id == team_id).collect();
            team_disps.sort_by(|a, b| b.dispatched_at.cmp(&a.dispatched_at));
            let mut prune_disps = HashSet::new();
            let mut kept_disps = 0usize;
            for d in team_disps {
                if prune_events.contains(&d.event_id) || d.dispatched_at <= log_cutoff || kept_disps >= plan.max_log_entries {
                    prune_disps.insert(d.id);
                } else {
                    kept_disps += 1;
                }
            }
            let turn_cutoff = plan.now.checked_sub_signed(safe_duration_secs(plan.turn_retention_seconds)).unwrap_or(DateTime::<Utc>::MIN_UTC);
            let mut prune_turns = HashSet::new();
            for t in st.session_turns.iter().filter(|t| t.team_id == team_id && t.created_at <= turn_cutoff) {
                prune_turns.insert(t.id);
                push_uri(&t.content_blob_uri);
            }
            let mut prune_notes = HashSet::new();
            for n in st.notes.values().filter(|n| n.team_id == team_id) {
                match note_compaction_decision(n, plan) {
                    NoteCompactionDecision::KeepActive => {}
                    NoteCompactionDecision::KeepByTag => report.notes_kept_by_tag += 1,
                    NoteCompactionDecision::Prune => {
                        prune_notes.insert(n.id);
                        push_uri(&n.content_blob_uri);
                    }
                }
            }
            let mut prune_atts = HashSet::new();
            for a in st.attachments.values().filter(|a| a.team_id == team_id && prune_notes.contains(&a.note_id)) {
                prune_atts.insert(a.id);
                push_uri(&a.blob_uri);
            }
            report.events_removed = prune_events.len() as u64;
            report.hook_executions_removed = prune_hooks.len() as u64;
            report.coordinator_dispatches_removed = prune_disps.len() as u64;
            report.session_turns_removed = prune_turns.len() as u64;
            report.notes_removed = prune_notes.len() as u64;
            report.attachments_removed = prune_atts.len() as u64;
            (report, blob_uris, prune_events, prune_hooks, prune_disps, prune_turns, prune_notes, prune_atts)
        };

        if plan.dry_run {
            let st = self.state.read().await;
            let (mut report, blob_uris, prune_events, _, _, prune_turns, prune_notes, prune_atts) = compute(&st);
            report.embeddings_removed = st.embeddings.values().filter(|rec| {
                if rec.team_id != team_id { return false; }
                let by_item = match rec.item_kind.as_str() {
                    "event" => prune_events.contains(&rec.item_id),
                    "session_turn" => prune_turns.contains(&rec.item_id),
                    "note" => prune_notes.contains(&rec.item_id),
                    "attachment" => prune_atts.contains(&rec.item_id),
                    _ => false,
                };
                by_item || (rec.valid_until.is_some_and(|v| v <= plan.now) && !has_keep_tag(&rec.tags))
            }).count() as u64;
            report.blobs_removed = blob_uris.len() as u64;
            return Ok(CompactionOutcome { report, blob_uris_to_delete: blob_uris });
        }

        self.mutate_state(|st| {
            let (mut report, blob_uris, prune_events, prune_hooks, prune_disps, prune_turns, prune_notes, prune_atts) = compute(st);
            st.events.retain(|id, _| !prune_events.contains(id));
            st.hook_executions.retain(|h| !prune_hooks.contains(&h.id));
            st.coordinator_dispatches.retain(|d| !prune_disps.contains(&d.id));
            st.session_turns.retain(|t| !prune_turns.contains(&t.id));
            st.notes.retain(|id, _| !prune_notes.contains(id));
            st.attachments.retain(|id, _| !prune_atts.contains(id));
            for n in st.notes.values_mut().filter(|n| n.team_id == team_id) {
                if n.parent_note_id.is_some_and(|id| prune_notes.contains(&id)) { n.parent_note_id = None; }
                if n.supersedes_note_id.is_some_and(|id| prune_notes.contains(&id)) { n.supersedes_note_id = None; }
                if n.superseded_by_note_id.is_some_and(|id| prune_notes.contains(&id)) { n.superseded_by_note_id = None; }
            }
            for s in st.session_summaries.values_mut().filter(|s| s.team_id == team_id) {
                if s.last_note_id.is_some_and(|id| prune_notes.contains(&id)) { s.last_note_id = None; }
            }
            let emb_before = st.embeddings.len();
            st.embeddings.retain(|_, rec| {
                if rec.team_id != team_id { return true; }
                let by_item = match rec.item_kind.as_str() {
                    "event" => prune_events.contains(&rec.item_id),
                    "session_turn" => prune_turns.contains(&rec.item_id),
                    "note" => prune_notes.contains(&rec.item_id),
                    "attachment" => prune_atts.contains(&rec.item_id),
                    _ => false,
                };
                !(by_item || (rec.valid_until.is_some_and(|v| v <= plan.now) && !has_keep_tag(&rec.tags)))
            });
            report.embeddings_removed = (emb_before - st.embeddings.len()) as u64;
            Ok(CompactionOutcome { report, blob_uris_to_delete: blob_uris })
        }).await
    }
}
