use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error)]
pub enum BiomeError {
    #[error("not found: {0}")] NotFound(String),
    #[error("unauthorized: {0}")] Unauthorized(String),
    #[error("forbidden: {0}")] Forbidden(String),
    #[error("bad request: {0}")] BadRequest(String),
    #[error("conflict: {0}")] Conflict(String),
    #[error("budget exceeded: {0}")] PaymentRequired(String),
    #[error("dsl error: {0}")] Dsl(String),
    #[error("storage error: {0}")] Storage(String),
    #[error("pubsub error: {0}")] PubSub(String),
    #[error("internal error: {0}")] Internal(String),
}

pub type BiomeResult<T> = Result<T, BiomeError>;

pub const KEEP_TAG: &str = "keep";
pub const DEFAULT_EVENT_RETENTION_DAYS: u32 = 30;
pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 14;
pub const DEFAULT_TURN_RETENTION_DAYS: u32 = 30;
pub const DEFAULT_NOTE_GRACE_DAYS: u32 = 30;
pub const DEFAULT_ATTACHMENT_BUNDLE_DAYS: u32 = 30;
pub const DEFAULT_MAX_LOG_ENTRIES: usize = 500;

pub fn has_keep_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| t.trim().eq_ignore_ascii_case(KEEP_TAG))
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn default_true() -> bool { true }
fn default_turn_role() -> String { "assistant".to_string() }
fn default_harness() -> String { "custom".to_string() }
fn default_note_every_n_turns() -> i32 { 2 }

macro_rules! dto {
    ($($(#[$meta:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(
            #[derive(Debug, Clone, Serialize, Deserialize)]
            $(#[$meta])*
            pub struct $name { $($body)* }
        )*
    };
}

macro_rules! yaml_record {
    ($name:ident $(, $extra:ident : $ety:ty)*) => {
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            pub id: Uuid,
            pub team_id: Uuid,
            pub slug: String,
            pub name: String,
            $(pub $extra: $ety,)*
            pub yaml_spec: String,
            pub enabled: bool,
            pub created_by: Uuid,
            pub created_at: DateTime<Utc>,
            pub updated_at: DateTime<Utc>,
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamRole { Owner, Admin, Member }

impl TeamRole {
    pub fn as_str(&self) -> &'static str {
        match self { Self::Owner => "owner", Self::Admin => "admin", Self::Member => "member" }
    }
    pub fn from_str_checked(s: &str) -> BiomeResult<Self> {
        match s {
            "owner" => Ok(Self::Owner),
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            other => Err(BiomeError::BadRequest(format!("invalid team role: {}", other))),
        }
    }
    pub fn can_manage_team(&self) -> bool { matches!(self, Self::Owner | Self::Admin) }
}

yaml_record!(ProviderRecord, source_type: String);
yaml_record!(HookRecord);
yaml_record!(CoordinatorRuleRecord);

dto! {
    pub struct SetDefaultTeamRequest { pub team_id: Uuid }
    pub struct SetPreferredHarnessRequest { pub preferred_harness: String }
    pub struct SetNoteKeepRequest { pub keep: bool }
    #[derive(Default)] #[serde(default)]
    pub struct CompactionRequest {
        pub dry_run: bool,
        pub as_of: Option<String>,
        pub older_than_seconds: Option<i64>,
        pub event_retention_seconds: Option<i64>,
        pub log_retention_seconds: Option<i64>,
        pub turn_retention_seconds: Option<i64>,
        pub note_grace_seconds: Option<i64>,
        pub attachment_bundle_retention_seconds: Option<i64>,
        pub max_log_entries: Option<usize>,
    }
    pub struct CompactionPlan {
        pub now: DateTime<Utc>,
        pub dry_run: bool,
        pub event_retention_seconds: i64,
        pub provider_retention_days: HashMap<String, u32>,
        pub override_provider_retention: bool,
        pub log_retention_seconds: i64,
        pub max_log_entries: usize,
        pub turn_retention_seconds: i64,
        pub note_grace_seconds: i64,
        pub attachment_bundle_retention_seconds: i64,
    }
    #[derive(Default)]
    pub struct CompactionReport {
        pub team_id: Uuid,
        pub dry_run: bool,
        pub compacted_at: DateTime<Utc>,
        pub events_removed: u64,
        pub hook_executions_removed: u64,
        pub coordinator_dispatches_removed: u64,
        pub session_turns_removed: u64,
        pub notes_removed: u64,
        pub attachments_removed: u64,
        pub embeddings_removed: u64,
        pub blobs_removed: u64,
        pub notes_kept_by_tag: u64,
        pub events_kept_by_provider: u64,
        pub local_runs_removed: u64,
        pub local_inbox_files_removed: u64,
    }
    pub struct CompactionOutcome {
        pub report: CompactionReport,
        pub blob_uris_to_delete: Vec<String>,
    }
    pub struct JoinTeamInviteRequest { pub code: String }
    pub struct CreateApiTokenRequest { pub name: String }
    pub struct AuthInfoResponse { pub google_oauth_enabled: bool, pub dev_auth_enabled: bool }
    pub struct AddTeamMemberRequest { pub email: String, pub role: TeamRole }
    pub struct RoleModelDefault { pub provider: String, pub model: String }
    pub struct PubSubEventEnvelope { pub event: BiomeEvent, pub payload: serde_json::Value }
    pub struct TeamWithRole { #[serde(flatten)] pub team: Team, pub role: TeamRole }
    pub struct NoteWithContent { #[serde(flatten)] pub note: Note, pub content: String, pub attachments: Vec<NoteAttachment> }
    pub struct BiomeEventWithPayload { #[serde(flatten)] pub event: BiomeEvent, pub payload: serde_json::Value }
    pub struct SessionTurnWithContent { #[serde(flatten)] pub turn: SessionTurn, pub content: serde_json::Value }
    pub struct AgentSessionWithTurns { #[serde(flatten)] pub session: AgentSession, pub turns: Vec<SessionTurnWithContent> }
    pub struct ThreadMessageWithContent { #[serde(flatten)] pub message: ThreadMessage, pub content: String }
    pub struct ThreadWithMessages { #[serde(flatten)] pub thread: Thread, pub messages: Vec<ThreadMessageWithContent> }
    pub struct HookActionResult { pub action_type: String, pub status: String, pub detail: serde_json::Value }
    pub struct CreateTeamRequest { pub slug: String, pub name: String, pub description: Option<String> }
    pub struct UpsertYamlSpecRequest { pub yaml: String, #[serde(default = "default_true")] pub enabled: bool }
    pub struct TeamMemberInfo { pub user: User, pub role: TeamRole, pub joined_at: DateTime<Utc> }
    pub struct TeamMembership { pub team_id: Uuid, pub user_id: Uuid, pub role: TeamRole, pub joined_at: DateTime<Utc> }
    pub struct TeamDefaultModels {
        pub coordinator: RoleModelDefault,
        pub scribe: RoleModelDefault,
        #[serde(default)] pub worker: Option<RoleModelDefault>,
        pub embedding: RoleModelDefault,
    }
    pub struct ProviderRoleModels {
        pub coordinator: Option<String>,
        pub scribe: Option<String>,
        #[serde(default)] pub worker: Option<String>,
        pub embedding: Option<String>,
    }
    #[derive(Default)] #[serde(default)]
    pub struct ProviderAvailableModels {
        pub coordinator: Vec<String>,
        pub scribe: Vec<String>,
        pub worker: Vec<String>,
        pub embedding: Vec<String>,
    }
    #[derive(Default)] #[serde(default)]
    pub struct CreateTeamInviteRequest { pub role: Option<String>, pub max_uses: Option<i32>, pub expires_in_hours: Option<i64> }
    pub struct UpdateScribeConfigRequest {
        #[serde(default = "default_true")] pub enabled: bool,
        #[serde(default = "default_true")] pub auto_write_notes: bool,
        #[serde(default = "default_note_every_n_turns")] pub note_every_n_turns: i32,
    }
    pub struct User {
        pub id: Uuid,
        pub google_sub: String,
        pub email: String,
        pub display_name: String,
        pub avatar_url: Option<String>,
        #[serde(default)] pub default_team_id: Option<Uuid>,
        #[serde(default)] pub preferred_harness: Option<String>,
        #[serde(default)] pub hosted_domain: Option<String>,
        #[serde(default)] pub last_online_at: Option<DateTime<Utc>>,
        pub created_at: DateTime<Utc>,
    }
    pub struct PresenceHeartbeatRequest {
        #[serde(default)] pub preferred_harness: Option<String>,
        #[serde(default)] pub available_harnesses: Vec<String>,
        #[serde(default)] pub hostname: Option<String>,
        #[serde(default)] pub workspace_paths: Vec<String>,
    }
    pub struct OnlineTeamMember {
        pub user_id: Uuid,
        pub email: String,
        pub display_name: String,
        #[serde(default)] pub preferred_harness: Option<String>,
        #[serde(default)] pub available_harnesses: Vec<String>,
        pub last_online_at: DateTime<Utc>,
        #[serde(default)] pub workspace_paths: Vec<String>,
    }
    pub struct Team {
        pub id: Uuid,
        pub slug: String,
        pub name: String,
        pub description: Option<String>,
        #[serde(default)] pub auto_join_domain: Option<String>,
        pub created_by: Uuid,
        pub created_at: DateTime<Utc>,
    }
    pub struct TeamInvite {
        pub id: Uuid,
        pub team_id: Uuid,
        pub code: String,
        pub role: TeamRole,
        #[serde(default)] pub max_uses: Option<i32>,
        pub uses_count: i32,
        pub created_by: Uuid,
        #[serde(default)] pub expires_at: Option<DateTime<Utc>>,
        #[serde(default)] pub revoked_at: Option<DateTime<Utc>>,
        pub created_at: DateTime<Utc>,
    }
    pub struct Note {
        pub id: Uuid,
        pub team_id: Uuid,
        pub author_id: Uuid,
        pub author_kind: String,
        pub title: String,
        pub summary: Option<String>,
        pub tags: Vec<String>,
        pub content_blob_uri: String,
        pub content_sha256: String,
        pub content_size_bytes: i64,
        pub parent_note_id: Option<Uuid>,
        pub supersedes_note_id: Option<Uuid>,
        pub superseded_by_note_id: Option<Uuid>,
        pub valid_until: Option<DateTime<Utc>>,
        pub metadata: serde_json::Value,
        pub created_at: DateTime<Utc>,
        pub updated_at: DateTime<Utc>,
    }
    pub struct NoteAttachment {
        pub id: Uuid,
        pub note_id: Uuid,
        pub team_id: Uuid,
        pub filename: String,
        pub content_type: String,
        pub blob_uri: String,
        pub sha256: String,
        pub size_bytes: i64,
        pub uploaded_by: Uuid,
        pub created_at: DateTime<Utc>,
    }
    pub struct BiomeEvent {
        pub id: Uuid,
        pub team_id: Uuid,
        pub source_kind: String,
        pub provider_slug: String,
        pub event_type: String,
        pub external_id: Option<String>,
        pub actor: String,
        pub title: String,
        pub summary: String,
        pub tags: Vec<String>,
        pub payload_blob_uri: String,
        pub payload_sha256: String,
        pub payload_size_bytes: i64,
        pub metadata: serde_json::Value,
        pub occurred_at: DateTime<Utc>,
        pub ingested_at: DateTime<Utc>,
    }
    pub struct HookExecution {
        pub id: Uuid,
        pub hook_id: Uuid,
        pub hook_slug: String,
        pub team_id: Uuid,
        pub event_id: Uuid,
        pub status: String,
        pub actions_run: Vec<HookActionResult>,
        pub error: Option<String>,
        pub executed_at: DateTime<Utc>,
    }
    pub struct SessionClaims {
        pub sub: Uuid,
        pub email: String,
        pub display_name: String,
        pub exp: usize,
        pub iat: usize,
    }
    pub struct DevLoginRequest {
        pub email: String,
        pub display_name: Option<String>,
        pub google_sub: Option<String>,
        #[serde(default)] pub cli_session: Option<Uuid>,
    }
    pub struct CreateNoteRequest {
        pub title: String,
        pub content: String,
        pub summary: Option<String>,
        #[serde(default)] pub tags: Vec<String>,
        pub author_kind: Option<String>,
        pub parent_note_id: Option<Uuid>,
        pub supersedes_note_id: Option<Uuid>,
        pub valid_until: Option<DateTime<Utc>>,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct DaemonEventInput {
        pub event_type: String,
        pub title: String,
        #[serde(default)] pub summary: String,
        pub actor: Option<String>,
        pub external_id: Option<String>,
        #[serde(default)] pub tags: Vec<String>,
        #[serde(default)] pub payload: serde_json::Value,
        #[serde(default)] pub metadata: serde_json::Value,
        pub occurred_at: Option<DateTime<Utc>>,
    }
    pub struct BiomeEmbeddingRecord {
        pub id: Uuid,
        pub team_id: Uuid,
        pub item_kind: String,
        pub item_id: Uuid,
        pub provider_slug: String,
        pub event_type: Option<String>,
        pub title: String,
        pub snippet: String,
        pub tags: Vec<String>,
        pub embedding: Vec<f64>,
        pub valid_until: Option<DateTime<Utc>>,
        pub created_at: DateTime<Utc>,
    }
    pub struct BiomeSearchQuery {
        pub query: String,
        pub provider: Option<String>,
        pub kind: Option<String>,
        pub event_type: Option<String>,
        pub tag: Option<String>,
        #[serde(default)] pub include_superseded: bool,
        pub limit: Option<usize>,
    }
    pub struct BiomeSearchHit {
        pub item_kind: String,
        pub item_id: Uuid,
        pub provider_slug: String,
        pub event_type: Option<String>,
        pub title: String,
        pub snippet: String,
        pub tags: Vec<String>,
        pub score: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_key: Option<String>,
        pub valid_until: Option<DateTime<Utc>>,
        pub created_at: DateTime<Utc>,
    }
    pub struct BiomeRecallRequest {
        #[serde(default)] pub team_ids: Vec<Uuid>,
        pub session_key: String,
        pub prompt: String,
        pub cwd: Option<String>,
        #[serde(default)] pub exclude_item_ids: Vec<Uuid>,
        pub limit: Option<usize>,
        pub min_score: Option<f64>,
    }
    pub struct BiomeRecallItem {
        pub team_id: Uuid,
        pub item_kind: String,
        pub item_id: Uuid,
        pub provider_slug: String,
        pub title: String,
        pub content: String,
        pub tags: Vec<String>,
        pub score: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_key: Option<String>,
        pub created_at: DateTime<Utc>,
    }
    pub struct AgentSession {
        pub id: Uuid,
        pub team_id: Uuid,
        pub owner_user_id: Uuid,
        pub session_key: String,
        pub agent_name: String,
        pub harness: String,
        pub status: String,
        pub metadata: serde_json::Value,
        pub created_at: DateTime<Utc>,
        pub last_seen_at: DateTime<Utc>,
    }
    pub struct SessionTurn {
        pub id: Uuid,
        pub session_id: Uuid,
        pub team_id: Uuid,
        pub turn_number: i32,
        pub role: String,
        pub content_blob_uri: String,
        pub content_sha256: String,
        pub content_size_bytes: i64,
        pub metadata: serde_json::Value,
        pub created_at: DateTime<Utc>,
    }
    pub struct AppendSessionTurnRequest {
        pub turn_number: Option<i32>,
        #[serde(default = "default_turn_role")] pub role: String,
        pub prompt: Option<String>,
        pub response: Option<String>,
        #[serde(default)] pub content: serde_json::Value,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct SyncSessionTurnRequest {
        #[serde(default)] pub team_ids: Vec<Uuid>,
        pub session_key: String,
        pub agent_name: String,
        #[serde(default = "default_harness")] pub harness: String,
        pub turn: Option<AppendSessionTurnRequest>,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct Thread {
        pub id: Uuid,
        pub team_id: Uuid,
        pub title: String,
        pub created_by_user_id: Uuid,
        pub from_session_id: Option<Uuid>,
        pub target_session_id: Option<Uuid>,
        pub metadata: serde_json::Value,
        pub created_at: DateTime<Utc>,
        pub updated_at: DateTime<Utc>,
    }
    pub struct ThreadMessage {
        pub id: Uuid,
        pub thread_id: Uuid,
        pub team_id: Uuid,
        pub sender_user_id: Uuid,
        pub sender_session_id: Option<Uuid>,
        pub content_blob_uri: String,
        pub content_sha256: String,
        pub content_size_bytes: i64,
        pub metadata: serde_json::Value,
        pub created_at: DateTime<Utc>,
    }
    pub struct RegisterSessionRequest {
        pub session_key: String,
        pub agent_name: String,
        #[serde(default = "default_harness")] pub harness: String,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct CreateThreadRequest {
        pub title: String,
        pub message: Option<String>,
        pub from_session: Option<String>,
        pub target_session: Option<String>,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct PostThreadMessageRequest {
        pub message: String,
        pub from_session: Option<String>,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct SendSessionMessageRequest {
        pub message: String,
        pub title: Option<String>,
        pub from_session: Option<String>,
        pub thread_id: Option<Uuid>,
        #[serde(default)] pub new_thread: bool,
        #[serde(default)] pub wake: bool,
        #[serde(default)] pub metadata: serde_json::Value,
    }
    pub struct ScribeConfig {
        pub team_id: Uuid,
        pub enabled: bool,
        pub auto_write_notes: bool,
        pub note_every_n_turns: i32,
        pub updated_at: DateTime<Utc>,
    }
    pub struct AgentAnalysis {
        pub health_status: String,
        pub turn_count: i32,
        pub topics: Vec<String>,
        pub key_actions: Vec<String>,
        pub blockers: Vec<String>,
        pub recent_focus: String,
    }
    pub struct SessionSummary {
        pub id: Uuid,
        pub session_id: Uuid,
        pub team_id: Uuid,
        pub session_key: String,
        pub agent_name: String,
        pub harness: String,
        pub last_turn_number: i32,
        pub summary: String,
        pub analysis: AgentAnalysis,
        pub summary_blob_uri: String,
        pub last_note_id: Option<Uuid>,
        pub updated_at: DateTime<Utc>,
    }
    pub struct CoordinatorDispatchTarget {
        pub session_id: Uuid,
        pub session_key: String,
        pub thread_id: Uuid,
        pub message_id: Uuid,
        pub thread_created: bool,
    }
    #[derive(PartialEq, Eq)]
    pub struct WorkerSkillSource {
        pub kind: String,
        pub source: String,
        #[serde(default)] pub name: Option<String>,
        #[serde(default, rename = "ref", alias = "ref_name")] pub ref_name: Option<String>,
        #[serde(default)] pub subdir: Option<String>,
    }
    pub struct CoordinatorConfig {
        pub team_id: Uuid,
        pub enabled: bool,
        pub llm_mode: String,
        pub system_prompt: Option<String>,
        pub max_targets: i32,
        pub min_confidence: f64,
        #[serde(default = "default_true")] pub spawn_approval_required: bool,
        #[serde(default)] pub worker_skills: Vec<WorkerSkillSource>,
        pub updated_at: DateTime<Utc>,
    }
    pub struct UpdateCoordinatorConfigRequest {
        pub enabled: Option<bool>,
        pub llm_mode: Option<String>,
        pub system_prompt: Option<String>,
        pub max_targets: Option<i32>,
        pub min_confidence: Option<f64>,
        pub spawn_approval_required: Option<bool>,
        pub worker_skills: Option<Vec<WorkerSkillSource>>,
    }
    pub struct CoordinatorDispatch {
        pub id: Uuid,
        pub rule_id: Option<Uuid>,
        pub rule_slug: String,
        pub decider_kind: String,
        pub reasoning: Option<String>,
        pub team_id: Uuid,
        pub event_id: Uuid,
        pub status: String,
        pub targets: Vec<CoordinatorDispatchTarget>,
        pub error: Option<String>,
        pub dispatched_at: DateTime<Utc>,
    }
    pub struct TeamSecretMetadata {
        pub id: Uuid,
        pub team_id: Uuid,
        pub name: String,
        pub description: Option<String>,
        pub created_by: Uuid,
        pub created_at: DateTime<Utc>,
        pub updated_at: DateTime<Utc>,
    }
    #[serde(rename_all = "camelCase")]
    pub struct ProviderModelDefaults {
        pub slug: String,
        pub label: String,
        pub secret_name: String,
        #[serde(default = "default_true")] pub requires_api_key: bool,
        #[serde(default)] pub default_base_url: Option<String>,
        #[serde(default)] pub env_vars: Vec<String>,
        pub models: ProviderRoleModels,
        #[serde(default)] pub available_models: ProviderAvailableModels,
    }
    #[serde(rename_all = "camelCase")]
    pub struct ModelDefaultsCatalog {
        pub api_version: String,
        pub kind: String,
        pub defaults: TeamDefaultModels,
        pub providers: Vec<ProviderModelDefaults>,
    }
    #[derive(Default)] #[serde(rename_all = "camelCase", default)]
    pub struct TeamModelsYamlBody {
        pub coordinator: Option<String>,
        pub scribe: Option<String>,
        pub embedding: Option<String>,
        #[serde(alias = "local_base_url", alias = "baseUrl", alias = "base_url")] pub local_base_url: Option<String>,
        pub providers: BTreeMap<String, CustomModelProviderYaml>,
        #[serde(alias = "auto_join_domain")] pub auto_join_domain: Option<String>,
        #[serde(alias = "coordinator_mode")] pub coordinator_mode: Option<String>,
        #[serde(alias = "coordinator_prompt")] pub coordinator_prompt: Option<String>,
    }
    #[derive(Default)] #[serde(rename_all = "camelCase")]
    pub struct TeamModelsYamlDocument {
        #[serde(default)] pub api_version: Option<String>,
        #[serde(default)] pub kind: Option<String>,
        #[serde(default)] pub spec: Option<TeamModelsYamlBody>,
        #[serde(flatten)] pub flat: TeamModelsYamlBody,
    }
    pub struct TeamModelConfig {
        pub team_id: Uuid,
        pub coordinator_provider: String,
        pub coordinator_model: String,
        pub scribe_provider: String,
        pub scribe_model: String,
        pub embedding_provider: String,
        pub embedding_model: String,
        pub updated_at: DateTime<Utc>,
    }
    #[derive(Default)] #[serde(default)]
    pub struct UpdateTeamModelConfigRequest {
        pub coordinator: Option<String>,
        pub coordinator_provider: Option<String>,
        pub coordinator_model: Option<String>,
        pub scribe: Option<String>,
        pub scribe_provider: Option<String>,
        pub scribe_model: Option<String>,
        pub embedding: Option<String>,
        pub embedding_provider: Option<String>,
        pub embedding_model: Option<String>,
    }
    #[derive(Default)] #[serde(default)]
    pub struct UpdateTeamSettingsRequest {
        pub coordinator: Option<String>,
        pub scribe: Option<String>,
        pub embedding: Option<String>,
        pub coordinator_enabled: Option<bool>,
        pub coordinator_mode: Option<String>,
        pub coordinator_prompt: Option<String>,
        pub max_targets: Option<i32>,
        pub min_confidence: Option<f64>,
        pub spawn_approval_required: Option<bool>,
        pub scribe_enabled: Option<bool>,
        pub scribe_auto_notes: Option<bool>,
        pub scribe_note_every: Option<i32>,
        pub auto_join_domain: Option<String>,
        pub worker_skills: Option<Vec<WorkerSkillSource>>,
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AuthResponse { pub token: String, pub user: User }

impl fmt::Debug for AuthResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthResponse").field("token", &"[REDACTED]").field("user", &self.user).finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct UpsertTeamSecretRequest { pub name: String, pub value: String, pub description: Option<String> }

impl fmt::Debug for UpsertTeamSecretRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertTeamSecretRequest")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .field("description", &self.description)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CliAuthPollResponse { pub status: String, pub token: Option<String>, pub user: Option<User> }

impl fmt::Debug for CliAuthPollResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliAuthPollResponse")
            .field("status", &self.status)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("user", &self.user)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CreateApiTokenResponse { pub id: Uuid, pub name: String, pub token: String, pub created_at: DateTime<Utc> }

impl fmt::Debug for CreateApiTokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateApiTokenResponse")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("token", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CliAuthStartResponse {
    pub session_id: Uuid,
    pub poll_token: String,
    pub login_url: String,
    pub expires_in_seconds: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
}

impl fmt::Debug for CliAuthStartResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliAuthStartResponse")
            .field("session_id", &self.session_id)
            .field("poll_token", &"[REDACTED]")
            .field("login_url", &self.login_url)
            .field("expires_in_seconds", &self.expires_in_seconds)
            .field("user_code", &self.user_code)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ApiTokenRecord {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub token_hash: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
}

impl fmt::Debug for ApiTokenRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiTokenRecord")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("name", &self.name)
            .field("token_hash", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CliAuthSessionRecord {
    pub id: Uuid,
    pub poll_token_hash: String,
    pub status: String,
    pub auth_token: Option<String>,
    pub user: Option<User>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for CliAuthSessionRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliAuthSessionRecord")
            .field("id", &self.id)
            .field("poll_token_hash", &"[REDACTED]")
            .field("status", &self.status)
            .field("auth_token", &self.auth_token.as_ref().map(|_| "[REDACTED]"))
            .field("user", &self.user)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomModelProviderYaml {
    #[serde(alias = "base_url")] pub base_url: Option<String>,
    pub api: Option<String>,
    #[serde(alias = "api_key")] pub api_key: Option<String>,
    pub models: Vec<String>,
}

impl fmt::Debug for CustomModelProviderYaml {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomModelProviderYaml")
            .field("base_url", &self.base_url)
            .field("api", &self.api)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("models", &self.models)
            .finish()
    }
}

#[derive(Clone)]
pub struct TeamSecretRecord {
    pub id: Uuid,
    pub team_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub encrypted_value: String,
    pub created_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl fmt::Debug for TeamSecretRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TeamSecretRecord")
            .field("id", &self.id)
            .field("team_id", &self.team_id)
            .field("name", &self.name)
            .field("description", &self.description)
            .field("encrypted_value", &"[REDACTED]")
            .field("created_by", &self.created_by)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl TeamSecretRecord {
    pub fn to_metadata(&self) -> TeamSecretMetadata {
        TeamSecretMetadata {
            id: self.id, team_id: self.team_id, name: self.name.clone(),
            description: self.description.clone(), created_by: self.created_by,
            created_at: self.created_at, updated_at: self.updated_at,
        }
    }
}

impl CoordinatorConfig {
    pub fn default_for_team(team_id: Uuid) -> Self {
        Self {
            team_id, enabled: true, llm_mode: "fallback".to_string(), system_prompt: None,
            max_targets: 5, min_confidence: 0.25, spawn_approval_required: true,
            worker_skills: Vec::new(), updated_at: Utc::now(),
        }
    }
}

pub fn validate_skill_name(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw != raw.trim()
        || raw.len() > 64
        || raw.starts_with('.')
        || raw.ends_with('.')
        || raw.starts_with('-')
        || raw.contains("..")
        || !raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid skill name `{}`", raw));
    }
    let stem = raw.split('.').next().unwrap_or(raw).to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    ) {
        return Err(format!("reserved skill name `{}`", raw));
    }
    Ok(raw.to_string())
}

pub fn is_personal_email_domain(domain: &str) -> bool {
    const PERSONAL: &[&str] = &[
        "gmail.com", "googlemail.com", "yahoo.com", "ymail.com", "outlook.com", "hotmail.com",
        "live.com", "msn.com", "icloud.com", "me.com", "mac.com", "proton.me", "protonmail.com",
        "pm.me", "fastmail.com", "hey.com", "aol.com", "zoho.com", "gmx.com", "mail.com",
        "localhost", "example.com", "example.org", "example.net",
    ];
    PERSONAL.contains(&domain.trim().to_ascii_lowercase().as_str())
}

pub fn normalize_org_domain(raw: &str) -> Result<String, String> {
    let trimmed_raw = raw.trim();
    if trimmed_raw.is_empty() { return Ok(String::new()); }
    let trimmed = trimmed_raw.strip_prefix('@').unwrap_or(trimmed_raw).to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 || !trimmed.contains('.')
        || trimmed.split('.').any(|lbl| {
            lbl.is_empty() || lbl.len() > 63 || lbl.starts_with('-') || lbl.ends_with('-')
                || !lbl.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        || trimmed.rsplit('.').next().is_none_or(|tld| tld.len() < 2 || tld.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(format!("invalid email domain `{}`", trimmed_raw));
    }
    if is_personal_email_domain(&trimmed) {
        return Err(format!(
            "cannot enable auto-join for personal email domain `{}` (use invite codes instead)",
            trimmed
        ));
    }
    Ok(trimmed)
}

pub fn validate_secret_name(name: &str) -> BiomeResult<()> {
    if name != name.trim() {
        return Err(BiomeError::BadRequest("secret name cannot have leading or trailing whitespace".into()));
    }
    if name.is_empty() || name.len() > 128 {
        return Err(BiomeError::BadRequest("secret name must be between 1 and 128 characters".into()));
    }
    let mut chars = name.chars();
    if !chars.next().unwrap().is_ascii_alphanumeric() {
        return Err(BiomeError::BadRequest("secret name must start with an ASCII letter or digit".into()));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) {
        return Err(BiomeError::BadRequest(
            "secret name may only contain ASCII letters, digits, `_`, `-`, and `.`".into(),
        ));
    }
    Ok(())
}

pub const MAX_RETENTION_SECONDS: i64 = 100 * 365 * 86_400;

pub fn validate_compaction_request(req: &CompactionRequest) -> Result<(), String> {
    for (label, val) in [
        ("older_than_seconds", req.older_than_seconds),
        ("event_retention_seconds", req.event_retention_seconds),
        ("log_retention_seconds", req.log_retention_seconds),
        ("turn_retention_seconds", req.turn_retention_seconds),
        ("note_grace_seconds", req.note_grace_seconds),
        ("attachment_bundle_retention_seconds", req.attachment_bundle_retention_seconds),
    ] {
        if let Some(v) = val {
            if v < 0 {
                return Err(format!("`{}` must be non-negative", label));
            }
        }
    }
    Ok(())
}

pub fn retention_cutoff(now: DateTime<Utc>, max_age_seconds: i64) -> DateTime<Utc> {
    let clamped = max_age_seconds.clamp(0, MAX_RETENTION_SECONDS);
    chrono::Duration::try_seconds(clamped)
        .and_then(|d| now.checked_sub_signed(d))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

pub fn parse_rfc3339_opt(raw: Option<&str>, err_prefix: &str) -> Result<Option<DateTime<Utc>>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => DateTime::parse_from_rfc3339(s)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|e| format!("{}: {}", err_prefix, e)),
        None => Ok(None),
    }
}

pub fn percent_encode_unreserved(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn derive_local_login_secret(raw_key: &str) -> String {
    let key = raw_key.trim();
    if key.is_empty() {
        return String::new();
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(key.as_bytes()) else {
        return String::new();
    };
    mac.update(b"biome-local-login:v1");
    hex::encode(mac.finalize().into_bytes())
}

pub fn derive_local_healthz_proof(local_login_secret: &str, port: u16, pid: u32, nonce: &str) -> String {
    let key = local_login_secret.trim();
    if key.is_empty() || nonce.is_empty() {
        return String::new();
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(key.as_bytes()) else {
        return String::new();
    };
    mac.update(b"biome-local-healthz:v2:");
    mac.update(port.to_string().as_bytes());
    mac.update(b":");
    mac.update(pid.to_string().as_bytes());
    mac.update(b":");
    mac.update(nonce.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn derive_cli_user_code(session_id: Uuid, server_secret: &str) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let key = server_secret.trim();
    if key.is_empty() {
        return String::new();
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(key.as_bytes()) else {
        return String::new();
    };
    mac.update(b"biome-cli-user-code:v1:");
    mac.update(session_id.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut out = String::with_capacity(9);
    for (idx, byte) in digest.iter().take(8).enumerate() {
        if idx == 4 {
            out.push('-');
        }
        out.push(ALPHABET[(*byte as usize) & 31] as char);
    }
    out
}

pub fn normalize_cli_user_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn validate_model_identifier(model: &str) -> Result<(), String> {
    if model.is_empty()
        || model.len() > 128
        || model != model.trim()
        || model.contains("..")
        || model.contains("//")
        || model.contains("::")
        || model.split('/').any(|s| s.is_empty() || s == ".")
        || !model.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !model.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
    {
        return Err(format!("invalid model name `{}`", model));
    }
    if !model.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/')) {
        return Err(format!("model name `{}` contains disallowed characters", model));
    }
    Ok(())
}

pub fn split_thinking_suffix(model: &str) -> (&str, Option<&'static str>) {
    let trimmed = model.trim();
    let model_seg = trimmed.rsplit('/').next().unwrap_or(trimmed).to_ascii_lowercase();
    let is_gemini4 = model_seg.starts_with("gemini-4-")
        || model_seg.starts_with("gemini-4:")
        || model_seg.starts_with("gemini-4.");
    if is_gemini4 {
        for (suffix, level) in [
            ("-xhigh", "xhigh"),
            (":xhigh", "xhigh"),
            ("-high", "high"),
            (":high", "high"),
            ("-medium", "medium"),
            (":medium", "medium"),
            ("-low", "low"),
            (":low", "low"),
            ("-max", "max"),
            (":max", "max"),
        ] {
            if trimmed.len() > suffix.len() {
                let split_at = trimmed.len() - suffix.len();
                if trimmed.is_char_boundary(split_at) && trimmed[split_at..].eq_ignore_ascii_case(suffix) {
                    return (&trimmed[..split_at], Some(level));
                }
            }
        }
    }
    (trimmed, None)
}

pub const DEFAULT_MODELS_YAML: &str = include_str!("../../../examples/models/defaults.yaml");

impl ProviderModelDefaults {
    pub fn model_for_role(&self, role: &str) -> Option<&str> {
        match role {
            "coordinator" => self.models.coordinator.as_deref(),
            "scribe" => self.models.scribe.as_deref(),
            "worker" => self.models.worker.as_deref(),
            "embedding" => self.models.embedding.as_deref(),
            _ => None,
        }
    }

    pub fn available_models_for_role(&self, role: &str) -> Vec<&str> {
        let list: &[String] = match role {
            "coordinator" => &self.available_models.coordinator,
            "scribe" => &self.available_models.scribe,
            "worker" => &self.available_models.worker,
            "embedding" => &self.available_models.embedding,
            _ => &[],
        };
        let mut out: Vec<&str> = list.iter().map(String::as_str).collect();
        if let Some(def) = self.model_for_role(role) {
            if !out.contains(&def) { out.insert(0, def); }
        }
        out
    }
}

static MODEL_DEFAULTS_CATALOG: std::sync::OnceLock<ModelDefaultsCatalog> = std::sync::OnceLock::new();

pub fn model_defaults_catalog() -> &'static ModelDefaultsCatalog {
    MODEL_DEFAULTS_CATALOG.get_or_init(|| {
        std::env::var("BIOME_MODELS_YAML").ok()
            .map(|p| p.trim().to_string()).filter(|p| !p.is_empty())
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_yaml::from_str::<ModelDefaultsCatalog>(&raw).ok())
            .unwrap_or_else(|| {
                serde_yaml::from_str::<ModelDefaultsCatalog>(DEFAULT_MODELS_YAML)
                    .expect("embedded examples/models/defaults.yaml must be valid ModelDefaults YAML")
            })
    })
}

pub fn normalize_model_provider(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => Some("anthropic"),
        "openai" => Some("openai"),
        "gemini" | "google" => Some("gemini"),
        "openrouter" => Some("openrouter"),
        "bedrock" | "aws" | "aws-bedrock" | "aws_bedrock" => Some("bedrock"),
        "vertex" | "vertexai" | "vertex-ai" | "vertex_ai" | "gcp" | "gcp-vertex" => Some("vertex"),
        "cli" | "harness" | "subscription" => Some("cli"),
        "ollama" => Some("ollama"),
        "local" | "lmstudio" | "lm-studio" | "vllm" | "llamacpp" | "llama.cpp" => Some("local"),
        _ => None,
    }
}

pub fn provider_model_defaults(provider: &str) -> Option<&'static ProviderModelDefaults> {
    let norm = normalize_model_provider(provider)?;
    model_defaults_catalog().providers.iter().find(|p| p.slug.eq_ignore_ascii_case(norm))
}

pub fn provider_requires_api_key(provider: &str) -> bool {
    provider_model_defaults(provider).map(|p| p.requires_api_key).unwrap_or(true)
}

pub fn default_base_url_for_model_provider(provider: &str) -> Option<&'static str> {
    provider_model_defaults(provider).and_then(|p| p.default_base_url.as_deref())
}

pub fn required_secret_for_model_provider(provider: &str) -> Option<&'static str> {
    provider_model_defaults(provider).filter(|p| p.requires_api_key).map(|p| p.secret_name.as_str())
}

pub fn default_model_for_role(provider: &str, role: &str) -> Option<&'static str> {
    provider_model_defaults(provider)?.model_for_role(role)
}

impl TeamModelsYamlDocument {
    pub fn into_body(self) -> TeamModelsYamlBody {
        let Some(spec) = self.spec else { return self.flat };
        let mut providers = self.flat.providers;
        providers.extend(spec.providers);
        TeamModelsYamlBody {
            coordinator: spec.coordinator.or(self.flat.coordinator),
            scribe: spec.scribe.or(self.flat.scribe),
            embedding: spec.embedding.or(self.flat.embedding),
            local_base_url: spec.local_base_url.or(self.flat.local_base_url),
            providers,
            auto_join_domain: spec.auto_join_domain.or(self.flat.auto_join_domain),
            coordinator_mode: spec.coordinator_mode.or(self.flat.coordinator_mode),
            coordinator_prompt: spec.coordinator_prompt.or(self.flat.coordinator_prompt),
        }
    }
}

pub fn infer_provider_for_model(model: &str) -> Option<&'static str> {
    let trimmed = model.trim();
    if trimmed.is_empty() { return None; }
    for prov in &model_defaults_catalog().providers {
        let Some(norm_slug) = normalize_model_provider(&prov.slug) else { continue };
        let matched = [
            prov.models.coordinator.as_deref(),
            prov.models.scribe.as_deref(),
            prov.models.worker.as_deref(),
            prov.models.embedding.as_deref(),
        ]
            .into_iter().flatten()
            .chain(prov.available_models.coordinator.iter().map(String::as_str))
            .chain(prov.available_models.scribe.iter().map(String::as_str))
            .chain(prov.available_models.worker.iter().map(String::as_str))
            .chain(prov.available_models.embedding.iter().map(String::as_str))
            .any(|m| m.eq_ignore_ascii_case(trimmed));
        if matched { return Some(norm_slug); }
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("claude-") { Some("anthropic") }
    else if lower.starts_with("gemini-") { Some("gemini") }
    else if ["gpt-", "o3-", "o4-", "text-embedding-"].iter().any(|p| lower.starts_with(p)) { Some("openai") }
    else { None }
}

fn qualify_custom_yaml_model(raw: Option<String>, providers: &BTreeMap<String, CustomModelProviderYaml>) -> Option<String> {
    let val = raw?;
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.eq_ignore_ascii_case("default") {
        return Some(trimmed.to_string());
    }
    for (pname, pcfg) in providers {
        if pcfg.models.iter().any(|m| m.trim().eq_ignore_ascii_case(trimmed)) {
            return Some(format!("{}/{}", normalize_model_provider(pname).unwrap_or("local"), trimmed));
        }
    }
    Some(trimmed.to_string())
}

pub fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn validate_yaml_http_url(label: &str, raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Ok(());
    }
    if raw != raw.trim()
        || !(raw.starts_with("https://") || raw.starts_with("http://"))
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("invalid `{}` URL: must be a trimmed http:// or https:// URL without whitespace", label));
    }
    let after_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return Err(format!("invalid `{}` URL: missing host or disallowed authority characters", label));
    }
    Ok(())
}

struct YamlLimitState {
    nodes: std::cell::Cell<usize>,
    bytes: std::cell::Cell<usize>,
    max_nodes: usize,
    max_bytes: usize,
}

impl YamlLimitState {
    fn charge<E: serde::de::Error>(&self, add_bytes: usize) -> Result<(), E> {
        let n = self.nodes.get().saturating_add(1);
        let b = self.bytes.get().saturating_add(add_bytes);
        if n > self.max_nodes || b > self.max_bytes {
            return Err(E::custom("YAML document exceeds maximum expanded size or node count"));
        }
        self.nodes.set(n);
        self.bytes.set(b);
        Ok(())
    }
}

struct BoundedDe<'a, D> {
    inner: D,
    state: &'a YamlLimitState,
}

struct BoundedSeed<'a, T> {
    inner: T,
    state: &'a YamlLimitState,
}

struct BoundedVisitor<'a, V> {
    inner: V,
    state: &'a YamlLimitState,
}

struct BoundedSeq<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

struct BoundedMap<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

struct BoundedEnum<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

struct BoundedVariant<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

impl<'de, 'a, T: serde::de::DeserializeSeed<'de>> serde::de::DeserializeSeed<'de> for BoundedSeed<'a, T> {
    type Value = T::Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.inner.deserialize(BoundedDe { inner: deserializer, state: self.state })
    }
}

impl<'de, 'a, A: serde::de::SeqAccess<'de>> serde::de::SeqAccess<'de> for BoundedSeq<'a, A> {
    type Error = A::Error;
    fn next_element_seed<T: serde::de::DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        self.inner.next_element_seed(BoundedSeed { inner: seed, state: self.state })
    }
}

impl<'de, 'a, A: serde::de::MapAccess<'de>> serde::de::MapAccess<'de> for BoundedMap<'a, A> {
    type Error = A::Error;
    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        self.inner.next_key_seed(BoundedSeed { inner: seed, state: self.state })
    }
    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        self.inner.next_value_seed(BoundedSeed { inner: seed, state: self.state })
    }
}

impl<'de, 'a, A: serde::de::EnumAccess<'de>> serde::de::EnumAccess<'de> for BoundedEnum<'a, A> {
    type Error = A::Error;
    type Variant = BoundedVariant<'a, A::Variant>;
    fn variant_seed<V: serde::de::DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (v, va) = self.inner.variant_seed(BoundedSeed { inner: seed, state: self.state })?;
        Ok((v, BoundedVariant { inner: va, state: self.state }))
    }
}

impl<'de, 'a, A: serde::de::VariantAccess<'de>> serde::de::VariantAccess<'de> for BoundedVariant<'a, A> {
    type Error = A::Error;
    fn unit_variant(self) -> Result<(), Self::Error> { self.inner.unit_variant() }
    fn newtype_variant_seed<T: serde::de::DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Self::Error> {
        self.inner.newtype_variant_seed(BoundedSeed { inner: seed, state: self.state })
    }
    fn tuple_variant<V: serde::de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.tuple_variant(len, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn struct_variant<V: serde::de::Visitor<'de>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.struct_variant(fields, BoundedVisitor { inner: visitor, state: self.state })
    }
}

impl<'de, 'a, V: serde::de::Visitor<'de>> serde::de::Visitor<'de> for BoundedVisitor<'a, V> {
    type Value = V::Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { self.inner.expecting(f) }
    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_bool(v) }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_i64(v) }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_u64(v) }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_f64(v) }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_str(v) }
    fn visit_borrowed_str<E: serde::de::Error>(self, v: &'de str) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_borrowed_str(v) }
    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_string(v) }
    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_bytes(v) }
    fn visit_borrowed_bytes<E: serde::de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_borrowed_bytes(v) }
    fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_byte_buf(v) }
    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> { self.state.charge(0)?; self.inner.visit_none() }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> { self.inner.visit_some(BoundedDe { inner: d, state: self.state }) }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { self.state.charge(0)?; self.inner.visit_unit() }
    fn visit_newtype_struct<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> { self.inner.visit_newtype_struct(BoundedDe { inner: d, state: self.state }) }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.state.charge(16)?;
        self.inner.visit_seq(BoundedSeq { inner: seq, state: self.state })
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.state.charge(32)?;
        self.inner.visit_map(BoundedMap { inner: map, state: self.state })
    }
    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.state.charge(8)?;
        self.inner.visit_enum(BoundedEnum { inner: data, state: self.state })
    }
}

macro_rules! fwd_bounded_de {
    ($($method:ident),*) => {
        $(
            fn $method<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                self.inner.$method(BoundedVisitor { inner: visitor, state: self.state })
            }
        )*
    };
}

impl<'de, 'a, D: serde::Deserializer<'de>> serde::Deserializer<'de> for BoundedDe<'a, D> {
    type Error = D::Error;
    fwd_bounded_de!(
        deserialize_any, deserialize_bool, deserialize_i8, deserialize_i16, deserialize_i32, deserialize_i64,
        deserialize_u8, deserialize_u16, deserialize_u32, deserialize_u64, deserialize_f32, deserialize_f64,
        deserialize_char, deserialize_str, deserialize_string, deserialize_bytes, deserialize_byte_buf,
        deserialize_option, deserialize_unit, deserialize_seq, deserialize_map, deserialize_identifier,
        deserialize_ignored_any
    );
    fn deserialize_unit_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit_struct(name, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_newtype_struct(name, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_tuple<V: serde::de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_tuple(len, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_tuple_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_tuple_struct(name, len, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_struct(name, fields, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_enum<V: serde::de::Visitor<'de>>(self, name: &'static str, variants: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_enum(name, variants, BoundedVisitor { inner: visitor, state: self.state })
    }
}

pub fn parse_yaml_bounded<T: serde::de::DeserializeOwned>(
    yaml: &str,
    max_input_bytes: usize,
    max_expanded_bytes: usize,
    max_nodes: usize,
) -> Result<T, String> {
    if yaml.len() > max_input_bytes {
        return Err(format!("YAML exceeds {} byte limit", max_input_bytes));
    }
    let state = YamlLimitState {
        nodes: std::cell::Cell::new(0),
        bytes: std::cell::Cell::new(0),
        max_nodes,
        max_bytes: max_expanded_bytes,
    };
    let de = serde_yaml::Deserializer::from_str(yaml);
    T::deserialize(BoundedDe { inner: de, state: &state }).map_err(|e| e.to_string())
}

pub fn parse_team_models_yaml(raw: &str) -> Result<TeamModelsYamlBody, String> {
    let doc: TeamModelsYamlDocument = parse_yaml_bounded(raw, 64 * 1024, 256 * 1024, 4_096)
        .map_err(|e| format!("invalid models YAML: {}", e))?;
    if let Some(ref kind) = doc.kind {
        if !matches!(kind.trim().to_ascii_lowercase().as_str(), "teammodels" | "teamsettings" | "models") {
            return Err(format!("unsupported YAML kind `{}` (expected `TeamModels` or `TeamSettings`)", kind));
        }
    }
    let mut body = doc.into_body();
    if let Some(ref url) = body.local_base_url {
        validate_yaml_http_url("localBaseUrl", url)?;
    }
    for (pname, pcfg) in &body.providers {
        if let Some(ref url) = pcfg.base_url {
            validate_yaml_http_url(&format!("providers.{}.baseUrl", pname), url)?;
        }
        for m in &pcfg.models {
            validate_model_identifier(m.trim())?;
        }
    }
    if let Some(ref dom) = body.auto_join_domain {
        if !dom.trim().is_empty() {
            let norm = normalize_org_domain(dom)?;
            body.auto_join_domain = (!norm.is_empty()).then_some(norm);
        }
    }
    if let Some(ref mode) = body.coordinator_mode {
        if !mode.trim().is_empty() && !matches!(mode.trim().to_ascii_lowercase().as_str(), "fallback" | "always" | "disabled") {
            return Err(format!("invalid `coordinatorMode`: `{}` (expected `fallback`, `always`, or `disabled`)", mode));
        }
    }
    if body.local_base_url.is_none() {
        body.local_base_url = body.providers.values()
            .filter_map(|p| p.base_url.as_deref().map(str::trim).filter(|u| !u.is_empty()))
            .next().map(str::to_string);
    }
    for (role, slot) in [("coordinator", &mut body.coordinator), ("scribe", &mut body.scribe), ("embedding", &mut body.embedding)] {
        *slot = qualify_custom_yaml_model(slot.take(), &body.providers);
        if let Some(ref val) = slot { parse_provider_model_spec(val, role)?; }
    }
    Ok(body)
}

pub fn detect_env_api_key_for_provider(provider: &str) -> Option<(&'static str, String)> {
    let entry = provider_model_defaults(provider)?;
    let names: &'static [String] = if entry.env_vars.is_empty() { std::slice::from_ref(&entry.secret_name) } else { entry.env_vars.as_slice() };
    names.iter().find_map(|n| {
        let v = std::env::var(n).ok()?;
        let t = v.trim();
        (!t.is_empty()).then(|| (n.as_str(), t.to_string()))
    })
}

pub fn format_configured_model_spec(provider: &str, model: &str) -> String {
    let (p, m) = (provider.trim(), model.trim());
    if p.is_empty() || p.eq_ignore_ascii_case("default") { "default".to_string() }
    else if m.is_empty() || m.eq_ignore_ascii_case("default") { format!("{}/default", p) }
    else { format!("{}/{}", p, m) }
}

pub fn parse_provider_model_spec(raw: &str, role: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return Err(format!("empty model specification for role `{}`", role)); }
    if trimmed.eq_ignore_ascii_case("default") { return Ok(("default".to_string(), "default".to_string())); }
    let require_default = |provider: &str| -> Result<(String, String), String> {
        default_model_for_role(provider, role)
            .ok_or_else(|| format!("provider `{}` does not have a default model for role `{}`", provider, role))?;
        Ok((provider.to_string(), "default".to_string()))
    };
    if let Some((prov_raw, model_raw)) = trimmed.split_once('/') {
        let provider = normalize_model_provider(prov_raw).ok_or_else(|| {
            format!("unsupported model provider `{}` (supported: anthropic, gemini, openai, openrouter, bedrock, vertex, cli, ollama, local)", prov_raw)
        })?;
        let model = model_raw.trim();
        return if model.is_empty() || model.eq_ignore_ascii_case("default") {
            require_default(provider)
        } else {
            validate_model_identifier(model)?;
            Ok((provider.to_string(), model.to_string()))
        };
    }
    if let Some(inferred) = infer_provider_for_model(trimmed) {
        validate_model_identifier(trimmed)?;
        return Ok((inferred.to_string(), trimmed.to_string()));
    }
    let provider = normalize_model_provider(trimmed).ok_or_else(|| {
        format!("unknown model `{}` for role `{}`; use `default`, a model name (e.g. `claude-opus-5-5`, `gemini-3.8-flash`, `gpt-6-luna`, `qwen3:8b`), or `<provider>/<model>`", trimmed, role)
    })?;
    require_default(provider)
}

impl TeamModelConfig {
    pub fn all_defaults(team_id: Uuid) -> Self {
        let d = || "default".to_string();
        Self {
            team_id, coordinator_provider: d(), coordinator_model: d(),
            scribe_provider: d(), scribe_model: d(), embedding_provider: d(), embedding_model: d(),
            updated_at: Utc::now(),
        }
    }

    pub fn default_for_team(team_id: Uuid) -> Self {
        let d = &model_defaults_catalog().defaults;
        Self {
            team_id,
            coordinator_provider: d.coordinator.provider.clone(), coordinator_model: d.coordinator.model.clone(),
            scribe_provider: d.scribe.provider.clone(), scribe_model: d.scribe.model.clone(),
            embedding_provider: d.embedding.provider.clone(), embedding_model: d.embedding.model.clone(),
            updated_at: Utc::now(),
        }
    }

    pub fn default_for_single_provider(team_id: Uuid, provider: &str) -> Self {
        let mut cfg = Self::default_for_team(team_id);
        let Some(p) = normalize_model_provider(provider) else { return cfg };
        for (role, ps, ms) in [
            ("coordinator", &mut cfg.coordinator_provider, &mut cfg.coordinator_model),
            ("scribe", &mut cfg.scribe_provider, &mut cfg.scribe_model),
            ("embedding", &mut cfg.embedding_provider, &mut cfg.embedding_model),
        ] {
            if let Some(m) = default_model_for_role(p, role) {
                *ps = p.to_string();
                *ms = m.to_string();
            }
        }
        cfg
    }
}
