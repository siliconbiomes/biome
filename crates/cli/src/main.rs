use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use biome_cli::api::{check_resp, check_resp_ctx, print_json, write_stdout_line, Api};
use biome_cli::config::{normalize_server_url, normalize_user_server_input, CliConfig};
use biome_cli::daemon::{
    default_daemon_socket_path, default_daemon_spool_path, ensure_daemon_running,
    run_daemon_foreground, send_command, DaemonCommand, DaemonConfig, DaemonSpawnOptions,
};
use biome_cli::harness::{
    default_watcher_state_path, inspect_harnesses, load_harnesses, send_presence_heartbeat,
    sync_harnesses_once, test_harness_on_transcript,
};
use biome_cli::local::{
    default_local_data_dir, ensure_local_server_running, local_server_status,
    maybe_autostart_local_server, read_local_login_secret, run_local_server_foreground,
    stop_local_server, DEFAULT_LOCAL_PORT,
};
use biome_cli::notify::{
    configure_notify_channel, disable_notify, generate_ntfy_topic, get_notify_status,
    send_test_notification, validate_notify_url, validate_ntfy_topic,
};
use biome_cli::plugin::{auto_download_message_attachments, install_plugin, is_loopback_server, local_hostname, run_plugin_hook};
use biome_cli::router::{
    pull_router_model, router_status, start_local_router, stop_local_router, DEFAULT_ROUTER_PORT,
};
use biome_cli::setup::{
    browser_google_login, browser_openrouter_login, build_slack_app_manifest_url,
    build_slack_app_manifest_yaml, run_setup_command, slugify_team_name as setup_slugify_team_name,
    try_open_browser, SetupOptions,
};
use biome_core::{
    AddTeamMemberRequest, AuthResponse, BiomeSearchQuery, CompactionReport, CompactionRequest,
    CreateApiTokenRequest, CreateNoteRequest, CreateTeamInviteRequest, CreateTeamRequest,
    CreateThreadRequest, DaemonEventInput, DevLoginRequest, JoinTeamInviteRequest, Note,
    NoteAttachment, PostThreadMessageRequest, SendSessionMessageRequest, SetDefaultTeamRequest,
    SetNoteKeepRequest, SetPreferredHarnessRequest, Team, TeamRole, TeamWithRole,
    UpdateTeamSettingsRequest, UpsertTeamSecretRequest, UpsertYamlSpecRequest,
    WorkerSkillSource, DEFAULT_LOG_RETENTION_DAYS,
};
use biome_dsl::{EventFieldSchema, HarnessSpec, HookSpec, ProviderSpec};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Parser)]
#[command(name = "bio", version, about = "Biome CLI & Local Event-Forwarding Daemon for Agents")]
struct Cli {
    #[arg(long, global = true, env = "BIOME_SERVER_URL")] server: Option<String>,
    #[arg(long, global = true, env = "BIOME_TOKEN")] token: Option<String>,
    #[command(subcommand)] command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Server { #[command(subcommand)] action: ServerCommands },
    Auth { #[command(subcommand)] action: AuthCommands },
    Team { #[command(subcommand)] action: TeamCommands },
    Note { #[command(subcommand)] action: NoteCommands },
    Search {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long = "query", short = 'q')] query_flag: Option<String>,
        query_args: Vec<String>,
        #[arg(long)] provider: Option<String>,
        #[arg(long)] kind: Option<String>,
        #[arg(long)] event_type: Option<String>,
        #[arg(long)] tag: Option<String>,
        #[arg(long, default_value_t = false)] include_superseded: bool,
        #[arg(long, default_value_t = 20)] limit: usize,
    },
    Provider { #[command(subcommand)] action: ProviderCommands },
    Secret { #[command(subcommand)] action: SecretCommands },
    Hook { #[command(subcommand)] action: HookCommands },
    Daemon { #[command(subcommand)] action: DaemonCommands },
    Harness { #[command(subcommand)] action: HarnessCommands },
    Plugin { #[command(subcommand)] action: PluginCommands },
    Thread { #[command(subcommand)] action: ThreadCommands },
    Message { #[command(subcommand)] action: MessageCommands },
    Setup {
        #[arg(long, default_value_t = false)] local: bool,
        #[arg(long, default_value_t = false)] custom: bool,
        #[arg(long, default_value_t = DEFAULT_LOCAL_PORT)] local_port: u16,
        #[arg(long)] local_data_dir: Option<PathBuf>,
        #[arg(long)] dev_email: Option<String>,
        #[arg(long)] team_slug: Option<String>,
        #[arg(long)] team_name: Option<String>,
        #[arg(long)] invite: Option<String>,
        #[arg(long)] model_provider: Option<String>,
        #[arg(long)] model_api_key: Option<String>,
        #[arg(long)] auto_join_domain: Option<String>,
        #[arg(long, default_value_t = false)] no_github_provider: bool,
        #[arg(long, default_value_t = false)] gitlab_provider: bool,
        #[arg(long, default_value_t = false)] slack_provider: bool,
        #[arg(long)] github_repo: Option<String>,
        #[arg(long)] slack_signing_secret: Option<String>,
        #[arg(long)] plugin: Vec<String>,
        #[arg(long)] preferred_harness: Option<String>,
        #[arg(long)] worker_model: Option<String>,
        #[arg(long)] plugin_root: Option<PathBuf>,
        #[arg(long)] config_path: Option<PathBuf>,
        #[arg(long)] home_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] no_daemon: bool,
        #[arg(long, default_value_t = false)] no_router: bool,
        #[arg(long, default_value_t = false)] non_interactive: bool,
    },
    Config { #[command(subcommand)] action: Option<ConfigCommands> },
    Stream {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value_t = false)] once: bool,
        #[arg(long, default_value_t = 50)] limit: usize,
        #[arg(long, default_value_t = 500)] interval_ms: u64,
        #[arg(long, default_value_t = false)] json: bool,
    },
    Compact {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value_t = false)] dry_run: bool,
        #[arg(long)] older_than: Option<String>,
        #[arg(long)] as_of: Option<String>,
        #[arg(long)] max_log_entries: Option<usize>,
    },
    Reindex {
        #[arg(long)] team: Option<Uuid>,
    },
    Notify { #[command(subcommand)] action: NotifyCommands },
    Router { #[command(subcommand)] action: RouterCommands },
    Skills { #[command(subcommand)] action: SkillsCommands },
}

#[derive(Subcommand)]
enum RouterCommands {
    Pull {
        #[arg(long)] url: Option<String>,
        #[arg(long)] model_path: Option<PathBuf>,
        #[arg(long, default_value_t = false)] force: bool,
        #[arg(long, default_value_t = false)] no_runtime: bool,
    },
    Start {
        #[arg(long, default_value_t = DEFAULT_ROUTER_PORT)] port: u16,
        #[arg(long)] model_path: Option<PathBuf>,
        #[arg(long)] data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = 8192)] ctx_size: u32,
    },
    Stop {
        #[arg(long, default_value_t = DEFAULT_ROUTER_PORT)] port: u16,
        #[arg(long)] data_dir: Option<PathBuf>,
    },
    Status {
        #[arg(long, default_value_t = DEFAULT_ROUTER_PORT)] port: u16,
        #[arg(long)] model_path: Option<PathBuf>,
        #[arg(long)] data_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum SkillsCommands {
    Add {
        source: String,
        #[arg(long = "ref")] ref_name: Option<String>,
        #[arg(long)] subdir: Option<String>,
        #[arg(long)] name: Option<String>,
        #[arg(long, default_value_t = false)] no_sync: bool,
        #[arg(long)] data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] shared: bool,
        #[arg(long)] team: Option<Uuid>,
    },
    List {
        #[arg(long)] dir: Vec<PathBuf>,
        #[arg(long)] data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] shared: bool,
        #[arg(long)] team: Option<Uuid>,
    },
    Sync {
        target: Option<String>,
        #[arg(long)] data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] shared: bool,
        #[arg(long)] team: Option<Uuid>,
    },
    #[command(alias = "rm")]
    Remove {
        target: String,
        #[arg(long)] data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] shared: bool,
        #[arg(long)] team: Option<Uuid>,
    },
}

#[derive(Subcommand)]
enum NotifyCommands {
    Phone {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value = "phone")] name: String,
        #[arg(long)] topic: Option<String>,
        #[arg(long, default_value = "https://ntfy.sh")] server_url: String,
        #[arg(long, default_value_t = false)] no_test: bool,
    },
    Slack {
        webhook_url: String,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value = "slack")] name: String,
        #[arg(long, default_value_t = false)] no_test: bool,
    },
    Discord {
        webhook_url: String,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value = "discord")] name: String,
        #[arg(long, default_value_t = false)] no_test: bool,
    },
    Webhook {
        url: String,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value = "webhook")] name: String,
        #[arg(long, default_value_t = false)] no_test: bool,
    },
    #[command(alias = "list")]
    Status { #[arg(long)] team: Option<Uuid> },
    Test { #[arg(long)] team: Option<Uuid> },
    Off {
        name: Option<String>,
        #[arg(long)] team: Option<Uuid>,
    },
}

#[derive(Subcommand)]
enum ConfigCommands {
    Show,
    Set {
        #[arg(long)] auto_download_attachments: Option<bool>,
        #[arg(long)] inbox_dir: Option<PathBuf>,
        #[arg(long)] max_auto_download_mb: Option<u64>,
        #[arg(long)] preferred_harness: Option<String>,
        #[arg(long)] worker_model: Option<String>,
        #[arg(long)] worker_permissions: Option<String>,
        #[arg(long)] desktop_notifications: Option<bool>,
    },
}

#[derive(Subcommand)]
enum ServerCommands {
    Start { #[arg(long, default_value_t = DEFAULT_LOCAL_PORT)] port: u16, #[arg(long)] data_dir: Option<PathBuf> },
    Stop { #[arg(long, default_value_t = DEFAULT_LOCAL_PORT)] port: u16, #[arg(long)] data_dir: Option<PathBuf> },
    Status { #[arg(long, default_value_t = DEFAULT_LOCAL_PORT)] port: u16, #[arg(long)] data_dir: Option<PathBuf> },
    Serve { #[arg(long, default_value_t = DEFAULT_LOCAL_PORT)] port: u16, #[arg(long)] data_dir: Option<PathBuf> },
    List,
    #[command(alias = "switch")] Use { server: String },
    Current { #[arg(long)] dir: Option<PathBuf> },
    Remove { server: String },
}

#[derive(Subcommand)]
enum AuthCommands {
    Login {
        #[arg(long)] google_id_token: Option<String>,
        #[arg(long)] dev_email: Option<String>,
        #[arg(long)] display_name: Option<String>,
    },
    CreateToken { #[arg(long)] name: String },
    Whoami,
    Openrouter {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value_t = false)] set_models: bool,
    },
}

#[derive(Subcommand)]
enum TeamCommands {
    Create { name: String, #[arg(long)] slug: Option<String>, #[arg(long)] description: Option<String> },
    List,
    AddMember { #[arg(long)] team: Uuid, #[arg(long)] email: String, #[arg(long, default_value = "member")] role: String },
    #[command(aliases = ["default", "switch"])] Use { #[arg(long = "team")] team_flag: Option<String>, team_arg: Option<String> },
    #[command(alias = "status")] Current { #[arg(long)] dir: Option<PathBuf> },
    Pin {
        #[arg(long = "team")] team_flag: Option<String>,
        team_arg: Option<String>,
        #[arg(long)] dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] file: bool,
    },
    Unpin { #[arg(long)] dir: Option<PathBuf> },
    #[command(alias = "online")] Active { #[arg(long)] team: Option<Uuid> },
    Connect { #[arg(long = "team")] team_flag: Option<String>, team_arg: Option<String> },
    Disconnect { #[arg(long = "team")] team_flag: Option<String>, team_arg: Option<String> },
    Connected,
    Invite {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long, default_value = "member")] role: String,
        #[arg(long)] max_uses: Option<i32>,
        #[arg(long)] expires_hours: Option<i64>,
    },
    Invites { #[arg(long)] team: Option<Uuid> },
    RevokeInvite { code: String, #[arg(long)] team: Option<Uuid> },
    Join { code: String },
    #[command(alias = "config")] Settings { #[arg(long)] team: Option<Uuid>, #[command(subcommand)] action: Option<TeamSettingsCommands> },
}

#[derive(Subcommand)]
enum TeamSettingsCommands {
    #[command(aliases = ["get", "status"])] Show { #[arg(long)] team: Option<Uuid>, #[arg(long, default_value_t = false)] yaml: bool },
    Apply { #[arg(long)] team: Option<Uuid>, #[arg(short = 'f', long = "file")] file: PathBuf },
    Set {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] coordinator: Option<String>,
        #[arg(long)] scribe: Option<String>,
        #[arg(long)] embedding: Option<String>,
        #[arg(long)] coordinator_enabled: Option<bool>,
        #[arg(long)] coordinator_mode: Option<String>,
        #[arg(long)] coordinator_prompt: Option<String>,
        #[arg(long)] max_targets: Option<i32>,
        #[arg(long)] min_confidence: Option<f64>,
        #[arg(long)] spawn_approval_required: Option<bool>,
        #[arg(long)] scribe_enabled: Option<bool>,
        #[arg(long)] scribe_auto_notes: Option<bool>,
        #[arg(long)] scribe_note_every: Option<i32>,
        #[arg(long)] auto_join_domain: Option<String>,
    },
}

#[derive(Subcommand)]
enum NoteCommands {
    #[command(alias = "create")]
    Write {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] title: String,
        #[arg(long, alias = "body")] message: Option<String>,
        #[arg(long, alias = "file")] message_file: Option<PathBuf>,
        #[arg(long)] summary: Option<String>,
        #[arg(long)] attach: Vec<PathBuf>,
        #[arg(long)] tag: Vec<String>,
        #[arg(long)] supersedes: Option<Uuid>,
        #[arg(long, default_value = "agent")] author_kind: String,
    },
    List {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] tag: Option<String>,
        #[arg(long, short = 'q')] query: Option<String>,
        #[arg(long, default_value_t = false)] include_superseded: bool,
    },
    Get { #[arg(long)] team: Option<Uuid>, #[arg(long)] note: Uuid },
    Attach { #[arg(long)] team: Option<Uuid>, #[arg(long)] note: Uuid, #[arg(long)] file: PathBuf },
    Download { #[arg(long)] team: Option<Uuid>, #[arg(long)] note: Uuid, #[arg(long)] attachment: Uuid, #[arg(long, short = 'o')] output: PathBuf },
    Keep {
        note_arg: Option<Uuid>,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long = "note")] note_flag: Option<Uuid>,
        #[arg(long, default_value_t = false)] remove: bool,
    },
}

#[derive(Subcommand)]
enum SecretCommands {
    Set {
        name: String,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] value: Option<String>,
        #[arg(long, default_value_t = false)] value_stdin: bool,
        #[arg(long)] description: Option<String>,
    },
    List { #[arg(long)] team: Option<Uuid> },
    Delete { name: String, #[arg(long)] team: Option<Uuid> },
}

#[derive(Subcommand)]
enum ProviderCommands {
    Validate { file: PathBuf },
    Apply { #[arg(long)] team: Option<Uuid>, #[arg(long)] file: PathBuf },
    List { #[arg(long)] team: Option<Uuid> },
    Get { slug: String, #[arg(long)] team: Option<Uuid>, #[arg(long, default_value_t = false)] yaml_only: bool },
    AddEvent {
        slug: String,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] event: String,
        #[arg(long)] description: Option<String>,
        #[arg(long)] rule: Option<String>,
        #[arg(long)] when: String,
        #[arg(long)] event_type_expr: Option<String>,
        #[arg(long)] external_id: Option<String>,
        #[arg(long)] actor: String,
        #[arg(long)] title: String,
        #[arg(long)] summary: Option<String>,
        #[arg(long)] tags: Option<String>,
        #[arg(long)] field: Vec<String>,
        #[arg(long)] meta: Vec<String>,
        #[arg(long, default_value_t = false)] replace: bool,
    },
    Test {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] file: Option<PathBuf>,
        #[arg(long)] slug: Option<String>,
        #[arg(long)] header: Vec<String>,
        #[arg(long)] payload: Option<String>,
        #[arg(long)] payload_file: Option<PathBuf>,
    },
    Connect {
        slug: String,
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] param: Vec<String>,
        #[arg(long)] auth_token: Option<String>,
        #[arg(long, default_value_t = false)] save_token: bool,
        #[arg(long)] webhook_secret: Option<String>,
        #[arg(long, default_value_t = false)] rotate_secret: bool,
        #[arg(long, default_value_t = false)] manual: bool,
        #[arg(long)] public_base_url: Option<String>,
    },
    Auth { slug: String, #[arg(long)] team: Option<Uuid>, #[arg(long, default_value_t = false)] no_open: bool },
    Manifest { #[arg(default_value = "slack")] slug: String, #[arg(long)] team: Option<Uuid>, #[arg(long)] name: Option<String> },
    Poll { slug: String, #[arg(long)] team: Option<Uuid> },
}

#[derive(Subcommand)]
enum HookCommands {
    Validate { file: PathBuf },
    Apply { #[arg(long)] team: Option<Uuid>, #[arg(long)] file: PathBuf },
    List { #[arg(long)] team: Option<Uuid> },
    Executions { #[arg(long)] team: Option<Uuid> },
}

#[derive(Subcommand)]
enum DaemonCommands {
    Start {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] socket: Option<PathBuf>,
        #[arg(long)] spool: Option<PathBuf>,
        #[arg(long, default_value_t = 1000)] flush_ms: u64,
        #[arg(long, default_value_t = 20)] max_batch: usize,
        #[arg(long, default_value_t = false)] no_watch_harnesses: bool,
        #[arg(long)] harness_dir: Vec<PathBuf>,
        #[arg(long, default_value_t = false)] no_builtin_harnesses: bool,
        #[arg(long)] watch_state: Option<PathBuf>,
        #[arg(long, default_value_t = 2000)] watch_ms: u64,
        #[arg(long)] home_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)] foreground: bool,
    },
    Emit {
        #[arg(long)] socket: Option<PathBuf>,
        #[arg(long = "type")] event_type: String,
        #[arg(long)] title: String,
        #[arg(long, default_value = "")] summary: String,
        #[arg(long)] tag: Vec<String>,
        #[arg(long, default_value = "{}")] payload: String,
    },
    Flush { #[arg(long)] socket: Option<PathBuf> },
    Sync { #[arg(long)] socket: Option<PathBuf> },
    Status { #[arg(long)] socket: Option<PathBuf> },
    Stop { #[arg(long)] socket: Option<PathBuf> },
}

#[derive(Subcommand)]
enum HarnessCommands {
    List { #[arg(long)] dir: Vec<PathBuf>, #[arg(long, default_value_t = false)] no_builtins: bool, #[arg(long)] home_dir: Option<PathBuf> },
    Validate { file: PathBuf },
    Test { #[arg(long)] file: Option<PathBuf>, #[arg(long)] slug: Option<String>, #[arg(long)] dir: Vec<PathBuf>, #[arg(long)] transcript: PathBuf },
    Sync {
        #[arg(long)] team: Vec<Uuid>,
        #[arg(long)] dir: Vec<PathBuf>,
        #[arg(long, default_value_t = false)] no_builtins: bool,
        #[arg(long)] state_path: Option<PathBuf>,
        #[arg(long)] home_dir: Option<PathBuf>,
    },
    #[command(alias = "use")] Default { slug: Option<String> },
    Heartbeat {
        #[arg(long)] dir: Vec<PathBuf>,
        #[arg(long, default_value_t = false)] no_builtins: bool,
        #[arg(long)] preferred: Option<String>,
        #[arg(long)] home_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PluginCommands {
    Install { harness: String, #[arg(long)] target: Option<PathBuf> },
    Hook { harness: String, event: String, #[arg(long)] team: Vec<Uuid>, #[arg(long)] verbose: bool },
}

#[derive(Subcommand)]
enum ThreadCommands {
    Create {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] title: String,
        #[arg(long)] message: Option<String>,
        #[arg(long)] from: Option<String>,
        #[arg(long)] to: Option<String>,
        #[arg(long)] attach: Vec<PathBuf>,
    },
    List { #[arg(long)] team: Option<Uuid>, #[arg(long)] session: Option<String> },
    Get { #[arg(long)] team: Option<Uuid>, #[arg(long)] thread: Uuid },
    Reply {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] thread: Uuid,
        #[arg(long)] message: String,
        #[arg(long)] from: Option<String>,
        #[arg(long)] attach: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum MessageCommands {
    Send {
        #[arg(long)] team: Option<Uuid>,
        #[arg(long)] to: String,
        #[arg(long)] from: Option<String>,
        #[arg(long)] title: Option<String>,
        #[arg(long)] thread: Option<Uuid>,
        #[arg(long)] new_thread: bool,
        #[arg(long)] wake: bool,
        #[arg(long)] message: String,
        #[arg(long)] attach: Vec<PathBuf>,
    },
    Inbox { #[arg(long)] team: Option<Uuid>, #[arg(long)] session: Option<String> },
}

fn make_api(cfg: &CliConfig, http: &reqwest::Client, server: &str, token: Option<String>) -> Result<Api> {
    Ok(Api::new(http.clone(), server, cfg.require_token_for_server(server, token)?))
}

fn resolve_dir(dir: Option<PathBuf>) -> PathBuf {
    dir.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_home(home: Option<PathBuf>) -> PathBuf {
    home.or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."))
}

fn require_team_ref(flag: Option<String>, arg: Option<String>, subcmd: &str) -> Result<String> {
    flag.or(arg).ok_or_else(|| {
        anyhow::anyhow!("provide a team UUID or slug: `bio team {} <TEAM_UUID_OR_SLUG>`", subcmd)
    })
}

fn print_config_json(cfg: &CliConfig) -> Result<()> {
    print_json(&json!({
        "config_path": CliConfig::config_path(),
        "preferred_harness": cfg.preferred_harness,
        "worker_model": cfg.worker_model,
        "worker_permissions": cfg.worker_permissions.as_deref().unwrap_or("auto"),
        "desktop_notifications": cfg.effective_desktop_notifications(),
        "worker_skill_sources": cfg.worker_skill_sources,
        "auto_download_attachments": cfg.effective_auto_download_attachments(),
        "inbox_dir": cfg.effective_inbox_dir(),
        "max_auto_download_bytes": cfg.effective_max_auto_download_bytes(),
    }))
}

fn resolve_login_server(cfg: &CliConfig, flag: Option<&str>, fallback: &str) -> Result<String> {
    if let Some(explicit) = flag {
        let norm = normalize_user_server_input(explicit);
        if norm.is_empty() { bail!("--server cannot be empty"); }
        return Ok(norm);
    }
    let has_saved = cfg.resolve_trusted_pinned_server(None).is_some()
        || cfg.server_url.as_deref().map(str::trim).is_some_and(|s| !s.is_empty());
    if !has_saved && std::io::stdin().is_terminal() {
        print!("Biome server URL (e.g. https://biome.acme.com): ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let norm = normalize_user_server_input(&line);
        if norm.is_empty() { bail!("server URL is required (or pass --server <url>)"); }
        return Ok(norm);
    }
    Ok(fallback.to_string())
}

fn finish_auth_login(cfg: &mut CliConfig, login_server: &str, auth: AuthResponse, label: &str) -> Result<()> {
    cfg.save_server_profile(login_server, Some(auth.token), Some(auth.user.email.clone()), auth.user.default_team_id, None);
    cfg.save()?;
    println!("{} on {} as {} ({})", label, login_server, auth.user.display_name, auth.user.email);
    Ok(())
}

async fn download_msg_attachments(cfg: &CliConfig, api: &Api, team_id: Uuid, session_label: &str, msgs: &mut [Value]) {
    for m in msgs {
        let mid = m.get("id").and_then(Value::as_str).unwrap_or("msg").to_string();
        if let Some(meta) = m.get_mut("metadata") {
            auto_download_message_attachments(cfg, &api.http, &api.server, &api.token, team_id, session_label, &mid, meta).await;
        }
    }
}

async fn maybe_upload_attachments(api: &Api, team_id: Uuid, title: String, attach: &[PathBuf]) -> Result<Value> {
    if attach.is_empty() { Ok(json!({})) } else { upload_message_attachments(api, team_id, &title, attach).await }
}

fn is_allowed_env_for_provider_slug(slug: &str, env_name: &str) -> bool {
    let s = slug.trim().to_ascii_lowercase();
    match env_name {
        "GITHUB_TOKEN" | "GH_TOKEN" => s == "github" || s.starts_with("github-"),
        "GITLAB_TOKEN" | "GLAB_TOKEN" => s == "gitlab" || s.starts_with("gitlab-"),
        "SLACK_BOT_TOKEN" | "SLACK_TOKEN" => s == "slack" || s.starts_with("slack-"),
        "LINEAR_API_KEY" => s == "linear" || s.starts_with("linear-"),
        "INCIDENT_IO_API_KEY" => s == "incident-io" || s.starts_with("incident-io-"),
        "PAGERDUTY_API_KEY" => s == "pagerduty" || s.starts_with("pagerduty-"),
        "SENTRY_AUTH_TOKEN" => s == "sentry" || s.starts_with("sentry-"),
        "JIRA_API_TOKEN" => s == "jira" || s.starts_with("jira-"),
        _ => false,
    }
}

fn is_allowed_cli_fallback_for_slug(slug: &str, bin: &str, args: &[&str]) -> bool {
    let s = slug.trim().to_ascii_lowercase();
    matches!((bin, args), ("gh", ["auth", "token"])) && (s == "github" || s.starts_with("github-"))
}

async fn discover_provider_auth_token(api: &Api, team_id: Uuid, slug: &str) -> Option<String> {
    let encoded_slug = biome_core::percent_encode_unreserved(slug);
    let resp = api.get(&format!("/api/v1/teams/{}/providers/{}", team_id, encoded_slug)).await.ok()?;
    if !resp.status().is_success() { return None; }
    let info: Value = resp.json().await.ok()?;
    let tok_cfg = info.pointer("/connect/token")?;
    if let Some(env_name) = tok_cfg.get("envVar").and_then(Value::as_str) {
        if is_allowed_env_for_provider_slug(slug, env_name) {
            if let Some(t) = std::env::var(env_name).ok().map(|v| v.trim().to_string()).filter(|s| !s.is_empty()) {
                return Some(t);
            }
        }
    }
    let parts: Vec<&str> = tok_cfg.get("cliFallback")?.as_array()?.iter().filter_map(Value::as_str).collect();
    let (bin, args) = parts.split_first()?;
    if !is_allowed_cli_fallback_for_slug(slug, bin, args) {
        return None;
    }
    let out = std::process::Command::new(bin).args(args).output().ok()?;
    if !out.status.success() { return None; }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let mut cfg = CliConfig::load()?;
    let server = cfg.effective_server(cli.server.clone());
    let http = reqwest::Client::new();

    if matches!(cli.command, Commands::Plugin { action: PluginCommands::Hook { .. } })
        && std::env::var("BIOME_INTERNAL_CALL").ok().as_deref() == Some("1")
    {
        println!("{{}}");
        return Ok(());
    }

    if !matches!(cli.command, Commands::Server { .. } | Commands::Setup { .. } | Commands::Config { .. } | Commands::Skills { .. })
        && (cli.server.is_some() || cfg.server_url.is_some() || !cfg.servers.is_empty())
    {
        maybe_autostart_local_server(&server).await;
    }

    match cli.command {
        Commands::Server { action } => match action {
            ServerCommands::Start { port, data_dir } => print_json(&ensure_local_server_running(port, data_dir).await?)?,
            ServerCommands::Stop { port, data_dir } => print_json(&json!({ "stopped": stop_local_server(port, data_dir).await?, "port": port }))?,
            ServerCommands::Status { port, data_dir } => print_json(&local_server_status(port, data_dir).await)?,
            ServerCommands::Serve { port, data_dir } => run_local_server_foreground(port, data_dir.unwrap_or_else(default_local_data_dir)).await?,
            ServerCommands::List => {
                cfg.sync_active_to_servers_map();
                let active = cfg.server_url.as_deref().map(normalize_server_url);
                let mut entries: Vec<Value> = cfg
                    .servers
                    .iter()
                    .map(|(url, prof)| json!({
                        "server_url": url,
                        "active": active.as_deref() == Some(url.as_str()),
                        "user_email": prof.user_email,
                        "default_team_id": prof.default_team_id,
                        "connected_teams": prof.connected_teams,
                        "authenticated": prof.token.is_some(),
                    }))
                    .collect();
                entries.sort_by(|a, b| a.get("server_url").and_then(Value::as_str).cmp(&b.get("server_url").and_then(Value::as_str)));
                print_json(&json!({ "active_server": active, "servers": entries }))?;
            }
            ServerCommands::Use { server: query } => {
                let (switched_url, profile) = cfg.switch_server(&query)?;
                cfg.save()?;
                print_json(&json!({
                    "active_server": switched_url,
                    "user_email": profile.user_email,
                    "default_team_id": profile.default_team_id,
                    "connected_teams": profile.connected_teams,
                }))?;
            }
            ServerCommands::Current { dir } => {
                let target_dir = resolve_dir(dir);
                let pinned = cfg.resolve_trusted_pinned_server(Some(&target_dir));
                let effective = cfg.effective_server_for_dir(cli.server.clone(), Some(&target_dir));
                let (source, pinned_dir) = if cli.server.is_some() {
                    ("cli_flag", None)
                } else if let Some((_, p)) = pinned {
                    ("repo_file", Some(p))
                } else {
                    ("active_server", None)
                };
                let prof = cfg.servers.get(&effective);
                print_json(&json!({
                    "server_url": effective, "source": source, "pinned_dir": pinned_dir,
                    "user_email": prof.and_then(|p| p.user_email.clone()).or(cfg.user_email.clone()),
                    "default_team_id": prof.and_then(|p| p.default_team_id).or(cfg.default_team_id),
                }))?;
            }
            ServerCommands::Remove { server: query } => {
                let removed = cfg.remove_server(&query).ok_or_else(|| anyhow::anyhow!("no saved server matching `{}`", query))?;
                cfg.save()?;
                print_json(&json!({ "removed": removed, "active_server": cfg.server_url }))?;
            }
        },

        Commands::Auth { action } => match action {
            AuthCommands::Login { google_id_token, dev_email, display_name } => {
                let login_server = resolve_login_server(&cfg, cli.server.as_deref(), &server)?;
                if let Some(id_token) = google_id_token {
                    let resp = http.post(format!("{}/auth/google/id-token", login_server)).json(&json!({ "id_token": id_token })).send().await?;
                    if !resp.status().is_success() { bail!("Google login failed: {}", resp.text().await?); }
                    finish_auth_login(&mut cfg, &login_server, resp.json().await?, "Signed in via Google")?;
                } else if let Some(email) = dev_email {
                    let is_default_local = reqwest::Url::parse(&login_server).ok().is_some_and(|u| {
                        u.scheme() == "http"
                            && u.port_or_known_default() == Some(DEFAULT_LOCAL_PORT)
                            && u.host_str() == Some("127.0.0.1")
                            && u.username().is_empty()
                            && u.password().is_none()
                            && (u.path().is_empty() || u.path() == "/")
                            && u.query().is_none()
                            && u.fragment().is_none()
                    });
                    let client = if is_default_local {
                        biome_cli::local::local_http_client()
                    } else {
                        http.clone()
                    };
                    let mut req = client.post(format!("{}/auth/dev/login", login_server))
                        .json(&DevLoginRequest { email, display_name, google_sub: None, cli_session: None });
                    if is_default_local {
                        let data_dir = default_local_data_dir();
                        let pid = biome_cli::local::read_pid_file(&data_dir.join("server.pid"));
                        let verified = match pid {
                            Some(p) if biome_cli::local::is_owned_bio_serve_process(p, DEFAULT_LOCAL_PORT) => {
                                biome_cli::local::verify_local_server_identity(&client, DEFAULT_LOCAL_PORT, p, &data_dir).await
                            }
                            _ => false,
                        };
                        if verified {
                            if let Some(sec) = read_local_login_secret(&data_dir) {
                                req = req.header("X-Biome-Local-Secret", sec);
                            }
                        }
                    }
                    let resp = req.send().await?;
                    if !resp.status().is_success() { bail!("Dev login failed: {}", resp.text().await?); }
                    finish_auth_login(&mut cfg, &login_server, resp.json().await?, "Signed in")?;
                } else {
                    let (token, email) = browser_google_login(&http, &login_server).await?;
                    let api = Api::new(http.clone(), &login_server, &token);
                    let first_team_id = api.get_json::<Value>("/api/v1/teams").await.ok()
                        .and_then(|b| serde_json::from_value::<Vec<TeamWithRole>>(b.get("teams").cloned().unwrap_or(json!([]))).ok())
                        .and_then(|teams| teams.first().map(|t| t.team.id));
                    cfg.save_server_profile(&login_server, Some(token), Some(email.clone()), first_team_id, first_team_id.map(|id| vec![id]));
                    cfg.save()?;
                    println!("Signed in on {} as {} (saved to {})", login_server, email, CliConfig::config_path().display());
                }
            }
            AuthCommands::CreateToken { name } => make_api(&cfg, &http, &server, cli.token)?.print_post("/api/v1/tokens", &CreateApiTokenRequest { name }).await?,
            AuthCommands::Whoami => make_api(&cfg, &http, &server, cli.token)?.print_get("/api/v1/me").await?,
            AuthCommands::Openrouter { team, set_models } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let key = browser_openrouter_login(&http).await?;
                api.post_json::<_, Value>(
                    &format!("/api/v1/teams/{}/secrets", tid),
                    &UpsertTeamSecretRequest {
                        name: "OPENROUTER_API_KEY".to_string(),
                        value: key,
                        description: Some("OpenRouter API key (signed in via OAuth PKCE)".to_string()),
                    },
                )
                .await?;
                if set_models {
                    let resp = api
                        .put(
                            &format!("/api/v1/teams/{}/settings", tid),
                            &UpdateTeamSettingsRequest {
                                coordinator: Some("openrouter/default".to_string()),
                                scribe: Some("openrouter/default".to_string()),
                                embedding: Some("openrouter/default".to_string()),
                                ..Default::default()
                            },
                        )
                        .await?;
                    check_resp_ctx(resp, "failed updating team models to OpenRouter defaults").await?;
                }
                print_json(&json!({
                    "provider": "openrouter",
                    "team_id": tid,
                    "secret_name": "OPENROUTER_API_KEY",
                    "models_updated": set_models,
                }))?;
            }
        },

        Commands::Team { action } => {
            let api = make_api(&cfg, &http, &server, cli.token)?;
            match action {
                TeamCommands::Create { name, slug, description } => {
                    let resolved_slug = slug.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| slugify_team_name(&name));
                    let created: Team = api.post_json("/api/v1/teams", &CreateTeamRequest { slug: resolved_slug, name, description }).await?;
                    if cfg.default_team_id.is_none() {
                        cfg.set_active_team(created.id);
                        let _ = cfg.save();
                    }
                    print_json(&created)?;
                }
                TeamCommands::List => api.print_get("/api/v1/teams").await?,
                TeamCommands::AddMember { team, email, role } => {
                    let role = TeamRole::from_str_checked(&role)?;
                    api.print_post(&format!("/api/v1/teams/{}/members", team), &AddTeamMemberRequest { email, role }).await?;
                }
                TeamCommands::Use { team_flag, team_arg } => {
                    let target_id = resolve_team_ref(&api, &require_team_ref(team_flag, team_arg, "use")?).await?;
                    let updated_user: Value = api.put_json("/api/v1/me/default-team", &SetDefaultTeamRequest { team_id: target_id }).await?;
                    cfg.set_active_team(target_id);
                    cfg.save()?;
                    print_json(&json!({ "default_team_id": target_id, "connected_teams": cfg.connected_teams, "user": updated_user }))?;
                }
                TeamCommands::Current { dir } => {
                    let target_dir = resolve_dir(dir);
                    let (active_team_id, source, pinned_dir) = match cfg.resolve_pinned_team(Some(&target_dir)) {
                        Some((id, src, p)) => (Some(id), src, Some(p)),
                        None => (cfg.default_team_id, "default_team", None),
                    };
                    print_json(&json!({
                        "active_team_id": active_team_id, "source": source, "pinned_dir": pinned_dir,
                        "default_team_id": cfg.default_team_id, "connected_teams": cfg.connected_teams,
                        "event_teams": cfg.effective_event_teams(Some(&target_dir)),
                    }))?;
                }
                TeamCommands::Pin { team_flag, team_arg, dir, file } => {
                    let (target_id, target_slug) = resolve_team_ref_with_slug(&api, &require_team_ref(team_flag, team_arg, "pin")?).await?;
                    let target_dir = resolve_dir(dir);
                    let repo_file = if file {
                        Some(CliConfig::write_repo_biome_file(&target_dir, Some(&server), target_id, target_slug.as_deref())?)
                    } else {
                        cfg.pin_workspace_team(&target_dir, target_id);
                        cfg.save()?;
                        None
                    };
                    print_json(&json!({ "pinned": true, "team_id": target_id, "team_slug": target_slug, "dir": target_dir, "repo_file": repo_file }))?;
                }
                TeamCommands::Unpin { dir } => {
                    let target_dir = resolve_dir(dir);
                    let removed_cfg = cfg.unpin_workspace_team(&target_dir);
                    if removed_cfg { cfg.save()?; }
                    let removed_file = CliConfig::remove_repo_biome_file(&target_dir)?;
                    print_json(&json!({
                        "unpinned": removed_cfg || removed_file, "removed_workspace_pin": removed_cfg,
                        "removed_repo_file": removed_file, "dir": target_dir,
                    }))?;
                }
                TeamCommands::Active { team } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    api.print_get(&format!("/api/v1/teams/{}/online-members", tid)).await?;
                }
                TeamCommands::Connect { team_flag, team_arg } => {
                    let tid = resolve_team_ref(&api, &require_team_ref(team_flag, team_arg, "connect")?).await?;
                    cfg.connect_team(tid);
                    cfg.save()?;
                    print_json(&json!({ "default_team_id": cfg.default_team_id, "connected_teams": cfg.connected_teams }))?;
                }
                TeamCommands::Disconnect { team_flag, team_arg } => {
                    let tid = resolve_team_ref(&api, &require_team_ref(team_flag, team_arg, "disconnect")?).await?;
                    cfg.disconnect_team(tid);
                    cfg.save()?;
                    print_json(&json!({ "default_team_id": cfg.default_team_id, "connected_teams": cfg.connected_teams }))?;
                }
                TeamCommands::Connected => print_json(&json!({
                    "default_team_id": cfg.default_team_id,
                    "connected_teams": cfg.connected_teams,
                    "event_teams": cfg.effective_event_teams(None),
                }))?,
                TeamCommands::Invite { team, role, max_uses, expires_hours } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let mut val: Value = api
                        .post_json(&format!("/api/v1/teams/{}/invites", tid), &CreateTeamInviteRequest { role: Some(role), max_uses, expires_in_hours: expires_hours })
                        .await?;
                    if let Some(code) = val.get("code").and_then(Value::as_str).map(str::to_string) {
                        val["share_command"] = json!(format!("bio setup --server {} --invite {}", api.server, code));
                    }
                    print_json(&val)?;
                }
                TeamCommands::Invites { team } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    api.print_get(&format!("/api/v1/teams/{}/invites", tid)).await?;
                }
                TeamCommands::RevokeInvite { code, team } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let encoded_code = biome_core::percent_encode_unreserved(&code);
                    api.print_delete(&format!("/api/v1/teams/{}/invites/{}", tid, encoded_code)).await?;
                }
                TeamCommands::Join { code } => {
                    let val: Value = api.post_json("/api/v1/teams/join", &JoinTeamInviteRequest { code }).await?;
                    if let Some(tid) = val.pointer("/team/id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok()) {
                        cfg.set_active_team(tid);
                        let _ = cfg.save();
                    }
                    print_json(&val)?;
                }
                TeamCommands::Settings { team, action } => match action.unwrap_or(TeamSettingsCommands::Show { team: None, yaml: false }) {
                    TeamSettingsCommands::Show { team: sub_team, yaml } => {
                        let tid = resolve_team(&mut cfg, sub_team.or(team), &api).await?;
                        let path = format!("/api/v1/teams/{}/settings", tid);
                        if yaml {
                            let val: Value = api.get_json(&path).await?;
                            let get_m = |r: &str| val.pointer(&format!("/models/{}/configured", r)).and_then(Value::as_str).unwrap_or("default");
                            println!("apiVersion: biomes.dev/v1\nkind: TeamModels\nspec:\n  coordinator: {}\n  scribe: {}\n  embedding: {}", get_m("coordinator"), get_m("scribe"), get_m("embedding"));
                        } else {
                            api.print_get(&path).await?;
                        }
                    }
                    TeamSettingsCommands::Apply { team: sub_team, file } => {
                        let tid = resolve_team(&mut cfg, sub_team.or(team), &api).await?;
                        let raw = std::fs::read_to_string(&file).with_context(|| format!("failed reading models YAML `{}`", file.display()))?;
                        let parsed = biome_core::parse_team_models_yaml(&raw).map_err(|e| anyhow::anyhow!(e))?;
                        if let Some(trimmed) = parsed.local_base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            let sec_resp = api.post(&format!("/api/v1/teams/{}/secrets", tid), &UpsertTeamSecretRequest {
                                name: "LOCAL_MODEL_BASE_URL".to_string(), value: trimmed.to_string(),
                                description: Some("Local OpenAI-compatible model endpoint (set via YAML)".to_string()),
                            }).await?;
                            check_resp_ctx(sec_resp, "failed saving LOCAL_MODEL_BASE_URL").await?;
                        }
                        api.print_put(&format!("/api/v1/teams/{}/settings", tid), &UpdateTeamSettingsRequest {
                            coordinator: parsed.coordinator, scribe: parsed.scribe, embedding: parsed.embedding,
                            coordinator_mode: parsed.coordinator_mode, coordinator_prompt: parsed.coordinator_prompt,
                            auto_join_domain: parsed.auto_join_domain, ..Default::default()
                        }).await?;
                    }
                    TeamSettingsCommands::Set {
                        team: sub_team, coordinator, scribe, embedding, coordinator_enabled,
                        coordinator_mode, coordinator_prompt, max_targets, min_confidence,
                        spawn_approval_required, scribe_enabled, scribe_auto_notes,
                        scribe_note_every, auto_join_domain,
                    } => {
                        let tid = resolve_team(&mut cfg, sub_team.or(team), &api).await?;
                        api.print_put(&format!("/api/v1/teams/{}/settings", tid), &UpdateTeamSettingsRequest {
                            coordinator, scribe, embedding, coordinator_enabled, coordinator_mode,
                            coordinator_prompt, max_targets, min_confidence, spawn_approval_required,
                            scribe_enabled, scribe_auto_notes, scribe_note_every, auto_join_domain,
                            ..Default::default()
                        }).await?;
                    }
                },
            }
        }

        Commands::Note { action } => {
            let api = make_api(&cfg, &http, &server, cli.token)?;
            match action {
                NoteCommands::Write { team, title, message, message_file, summary, attach, tag, supersedes, author_kind } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let content = match (message, message_file) {
                        (Some(m), _) => m,
                        (None, Some(path)) => std::fs::read_to_string(&path).with_context(|| format!("failed reading {}", path.display()))?,
                        (None, None) => bail!("provide either --message or --message-file"),
                    };
                    let note: Note = api.post_json(&format!("/api/v1/teams/{}/notes", tid), &CreateNoteRequest {
                        title, content, summary, tags: tag, author_kind: Some(author_kind),
                        parent_note_id: None, supersedes_note_id: supersedes, valid_until: None, metadata: json!({}),
                    }).await?;
                    let mut uploaded = Vec::with_capacity(attach.len());
                    for path in attach { uploaded.push(upload_attachment_file(&api, tid, note.id, &path).await?); }
                    print_json(&json!({ "note": note, "attachments": uploaded }))?;
                }
                NoteCommands::List { team, tag, query, include_superseded } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let mut params = Vec::new();
                    if let Some(t) = tag { params.push(("tag", t)); }
                    if let Some(q) = query { params.push(("q", q)); }
                    if include_superseded { params.push(("include_superseded", "true".to_string())); }
                    api.print_get_query(&format!("/api/v1/teams/{}/notes", tid), &params).await?;
                }
                NoteCommands::Get { team, note } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    api.print_get(&format!("/api/v1/teams/{}/notes/{}", tid, note)).await?;
                }
                NoteCommands::Attach { team, note, file } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    print_json(&upload_attachment_file(&api, tid, note, &file).await?)?;
                }
                NoteCommands::Download { team, note, attachment, output } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let bytes = check_resp(api.get(&format!("/api/v1/teams/{}/notes/{}/attachments/{}", tid, note, attachment)).await?).await?.bytes().await?;
                    std::fs::write(&output, &bytes)?;
                    println!("Downloaded {} byte(s) to {}", bytes.len(), output.display());
                }
                NoteCommands::Keep { note_arg, team, note_flag, remove } => {
                    let note_id = note_flag.or(note_arg)
                        .ok_or_else(|| anyhow::anyhow!("provide a note ID: `bio note keep <note_id>`"))?;
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    api.print_post(&format!("/api/v1/teams/{}/notes/{}/keep", tid, note_id), &SetNoteKeepRequest { keep: !remove }).await?;
                }
            }
        }

        Commands::Search { team, query_flag, query_args, provider, kind, event_type, tag, include_superseded, limit } => {
            let query = query_flag.map(|q| q.trim().to_string()).filter(|q| !q.is_empty())
                .or_else(|| { let t = query_args.join(" ").trim().to_string(); (!t.is_empty()).then_some(t) })
                .ok_or_else(|| anyhow::anyhow!("provide a search query: `bio search \"your query\"` or `bio search --query \"your query\"`"))?;
            let api = make_api(&cfg, &http, &server, cli.token)?;
            let tid = resolve_team(&mut cfg, team, &api).await?;
            api.print_post(&format!("/api/v1/teams/{}/search", tid), &BiomeSearchQuery {
                query, provider, kind, event_type, tag, include_superseded, limit: Some(limit),
            }).await?;
        }

        Commands::Provider { action } => match action {
            ProviderCommands::Validate { file } => {
                let spec = ProviderSpec::from_yaml(&std::fs::read_to_string(&file)?)?;
                println!("OK: valid Provider `{}` ({} rule(s), {} declared event schema(s))", spec.metadata.slug, spec.spec.rules.len(), spec.spec.events.len());
            }
            ProviderCommands::Apply { team, file } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let yaml = std::fs::read_to_string(&file)?;
                ProviderSpec::from_yaml(&yaml)?;
                api.print_post(&format!("/api/v1/teams/{}/providers", tid), &UpsertYamlSpecRequest { yaml, enabled: true }).await?;
            }
            ProviderCommands::List { team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                api.print_get(&format!("/api/v1/teams/{}/providers", tid)).await?;
            }
            ProviderCommands::Get { slug, team, yaml_only } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let encoded_slug = biome_core::percent_encode_unreserved(&slug);
                let val: Value = api.get_json(&format!("/api/v1/teams/{}/providers/{}", tid, encoded_slug)).await?;
                if yaml_only { print!("{}", val.pointer("/provider/yaml_spec").and_then(Value::as_str).unwrap_or("")); } else { print_json(&val)?; }
            }
            ProviderCommands::AddEvent {
                slug, team, event, description, rule, when, event_type_expr, external_id,
                actor, title, summary, tags, field, meta, replace,
            } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let encoded_slug = biome_core::percent_encode_unreserved(&slug);
                api.print_post(&format!("/api/v1/teams/{}/providers/{}/events", tid, encoded_slug), &json!({
                    "event_type": event, "description": description, "fields": parse_event_field_specs(&field)?,
                    "rule_name": rule, "when": when, "event_type_expr": event_type_expr,
                    "external_id": external_id, "actor": actor, "title": title,
                    "summary": summary, "tags": tags, "metadata": parse_key_value_pairs(&meta, '=')?, "replace_existing": replace,
                })).await?;
            }
            ProviderCommands::Test { team, file, slug, header, payload, payload_file } => {
                let headers = parse_key_value_pairs(&header, ':')?;
                let payload_str = match (payload, payload_file) {
                    (Some(p), _) => p,
                    (None, Some(path)) => std::fs::read_to_string(&path).with_context(|| format!("failed reading {}", path.display()))?,
                    (None, None) => bail!("provide either --payload or --payload-file"),
                };
                let payload_json: Value = serde_json::from_str(&payload_str).context("invalid payload JSON")?;
                match (file, slug) {
                    (Some(path), None) => {
                        let spec = ProviderSpec::from_yaml(&std::fs::read_to_string(&path).with_context(|| format!("failed reading {}", path.display()))?)?;
                        let events = spec.evaluate_all(&headers, &payload_json)?;
                        print_json(&json!({ "provider_slug": spec.metadata.slug, "matched": !events.is_empty(), "event_count": events.len(), "events": events }))?;
                    }
                    (None, Some(slug)) => {
                        let api = make_api(&cfg, &http, &server, cli.token)?;
                        let tid = resolve_team(&mut cfg, team, &api).await?;
                        let encoded_slug = biome_core::percent_encode_unreserved(&slug);
                        api.print_post(&format!("/api/v1/teams/{}/providers/{}/test", tid, encoded_slug), &json!({ "headers": headers, "payload": payload_json })).await?;
                    }
                    _ => bail!("specify exactly one of --file or --slug"),
                }
            }
            ProviderCommands::Connect { slug, team, param, auth_token, save_token, webhook_secret, rotate_secret, manual, public_base_url } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let params = parse_key_value_pairs(&param, '=')?;
                let mut resolved_auth_token = auth_token.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                if !manual && resolved_auth_token.is_none() {
                    resolved_auth_token = discover_provider_auth_token(&api, tid, &slug).await;
                }
                let encoded_slug = biome_core::percent_encode_unreserved(&slug);
                api.print_post(&format!("/api/v1/teams/{}/providers/{}/connect", tid, encoded_slug), &json!({
                    "params": params, "auth_token": resolved_auth_token, "save_auth_token": save_token,
                    "webhook_secret": webhook_secret, "rotate_secret": rotate_secret,
                    "manual": manual, "public_base_url": public_base_url,
                })).await?;
            }
            ProviderCommands::Auth { slug, team, no_open } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let encoded_slug = biome_core::percent_encode_unreserved(&slug);
                let body: Value = api.post_json(&format!("/api/v1/teams/{}/providers/{}/auth/start", tid, encoded_slug), &json!({})).await?;
                if !no_open {
                    if let Some(url) = body.get("authorize_url").and_then(Value::as_str) {
                        if let Ok(parsed) = reqwest::Url::parse(url) {
                            let ok = parsed.scheme() == "https"
                                || (parsed.scheme() == "http" && is_loopback_server(&api.server) && is_loopback_server(url));
                            if ok {
                                let _ = try_open_browser(url);
                            }
                        }
                    }
                }
                print_json(&body)?;
            }
            ProviderCommands::Manifest { slug, team, name } => {
                if slug.trim().to_ascii_lowercase() != "slack" { bail!("manifest generation is currently supported for `slack`"); }
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let webhook_url = format!("{}/api/v1/ingest/webhook/{}/slack", api.server, tid);
                let app_name = name.unwrap_or_else(|| "Biome".to_string());
                print_json(&json!({
                    "provider": "slack", "team_id": tid, "webhook_url": webhook_url,
                    "manifest_url": build_slack_app_manifest_url(&webhook_url, &app_name),
                    "manifest_yaml": build_slack_app_manifest_yaml(&webhook_url, &app_name),
                }))?;
            }
            ProviderCommands::Poll { slug, team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let encoded_slug = biome_core::percent_encode_unreserved(&slug);
                api.print_post(&format!("/api/v1/teams/{}/providers/{}/poll", tid, encoded_slug), &json!({})).await?;
            }
        },

        Commands::Secret { action } => {
            let api = make_api(&cfg, &http, &server, cli.token)?;
            match action {
                SecretCommands::Set { name, team, value, value_stdin, description } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let secret_val = if value_stdin {
                        let mut buf = String::new();
                        std::io::stdin().read_to_string(&mut buf)?;
                        buf.trim_end_matches(['\r', '\n']).to_string()
                    } else if let Some(v) = value {
                        v
                    } else {
                        bail!("provide either --value or --value-stdin");
                    };
                    api.print_post(&format!("/api/v1/teams/{}/secrets", tid), &UpsertTeamSecretRequest { name, value: secret_val, description }).await?;
                }
                SecretCommands::List { team } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    api.print_get(&format!("/api/v1/teams/{}/secrets", tid)).await?;
                }
                SecretCommands::Delete { name, team } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let encoded_name = biome_core::percent_encode_unreserved(&name);
                    check_resp(api.delete(&format!("/api/v1/teams/{}/secrets/{}", tid, encoded_name)).await?).await?;
                    print_json(&json!({ "deleted": true, "name": name }))?;
                }
            }
        }

        Commands::Hook { action } => match action {
            HookCommands::Validate { file } => {
                let spec = HookSpec::from_yaml(&std::fs::read_to_string(&file)?)?;
                println!("OK: valid Hook `{}` ({} action(s))", spec.metadata.slug, spec.spec.actions.len());
            }
            HookCommands::Apply { team, file } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let yaml = std::fs::read_to_string(&file)?;
                HookSpec::from_yaml(&yaml)?;
                api.print_post(&format!("/api/v1/teams/{}/hooks", tid), &UpsertYamlSpecRequest { yaml, enabled: true }).await?;
            }
            HookCommands::List { team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                api.print_get(&format!("/api/v1/teams/{}/hooks", tid)).await?;
            }
            HookCommands::Executions { team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                api.print_get(&format!("/api/v1/teams/{}/hook-executions", tid)).await?;
            }
        },

        Commands::Daemon { action } => match action {
            DaemonCommands::Start {
                team, socket, spool, flush_ms, max_batch, no_watch_harnesses,
                harness_dir, no_builtin_harnesses, watch_state, watch_ms, home_dir, foreground,
            } => {
                if foreground {
                    let api = make_api(&cfg, &http, &server, cli.token)?;
                    let team_id = resolve_team(&mut cfg, team, &api).await?;
                    run_daemon_foreground(DaemonConfig {
                        server_url: server, token: api.token, team_id,
                        sync_team_ids: if team.is_some() { vec![team_id] } else { Vec::new() },
                        socket_path: socket.unwrap_or_else(default_daemon_socket_path),
                        spool_path: spool.unwrap_or_else(default_daemon_spool_path),
                        flush_interval_ms: flush_ms,
                        max_batch_size: max_batch, watch_harnesses: !no_watch_harnesses,
                        harness_dirs: harness_dir, include_builtin_harnesses: !no_builtin_harnesses,
                        watch_state_path: watch_state.unwrap_or_else(default_watcher_state_path),
                        watch_interval_ms: watch_ms, home_dir_override: home_dir,
                        preferred_harness: cfg.preferred_harness.clone(),
                    }).await?;
                } else {
                    let info = ensure_daemon_running(DaemonSpawnOptions {
                        server_url: Some(server),
                        token: cli.token,
                        team,
                        socket,
                        spool,
                        flush_ms,
                        max_batch,
                        no_watch_harnesses,
                        harness_dirs: harness_dir,
                        no_builtin_harnesses,
                        watch_state,
                        watch_ms,
                        home_dir,
                        config_path_override: None,
                        restart: false,
                    }).await?;
                    print_json(&info)?;
                }
            }
            DaemonCommands::Emit { socket, event_type, title, summary, tag, payload } => {
                let socket = socket.unwrap_or_else(default_daemon_socket_path);
                let cmd = DaemonCommand::Emit {
                    event: DaemonEventInput {
                        event_type, title, summary, actor: None, external_id: None, tags: tag,
                        payload: serde_json::from_str(&payload).context("invalid --payload JSON")?,
                        metadata: json!({}), occurred_at: None,
                    },
                };
                print_json(&send_command(&socket, &cmd).await?)?;
            }
            DaemonCommands::Flush { socket } => print_json(&send_command(&socket.unwrap_or_else(default_daemon_socket_path), &DaemonCommand::Flush).await?)?,
            DaemonCommands::Sync { socket } => print_json(&send_command(&socket.unwrap_or_else(default_daemon_socket_path), &DaemonCommand::SyncHarnesses).await?)?,
            DaemonCommands::Status { socket } => print_json(&send_command(&socket.unwrap_or_else(default_daemon_socket_path), &DaemonCommand::Ping).await?)?,
            DaemonCommands::Stop { socket } => print_json(&send_command(&socket.unwrap_or_else(default_daemon_socket_path), &DaemonCommand::Shutdown).await?)?,
        },

        Commands::Harness { action } => match action {
            HarnessCommands::List { dir, no_builtins, home_dir } => {
                print_json(&json!({ "harnesses": inspect_harnesses(&load_harnesses(&dir, !no_builtins)?, &resolve_home(home_dir)) }))?;
            }
            HarnessCommands::Validate { file } => {
                let spec = HarnessSpec::from_yaml(&std::fs::read_to_string(&file)?)?;
                print_json(&json!({
                    "valid": true, "slug": spec.metadata.slug, "name": spec.metadata.name,
                    "format": spec.spec.transcripts.format, "glob": spec.spec.transcripts.glob,
                }))?;
            }
            HarnessCommands::Test { file, slug, dir, transcript } => {
                let spec = if let Some(f) = file {
                    HarnessSpec::from_yaml(&std::fs::read_to_string(&f)?)?
                } else if let Some(s) = slug {
                    load_harnesses(&dir, true)?.into_iter().find(|h| h.spec.metadata.slug == s)
                        .map(|h| h.spec).ok_or_else(|| anyhow::anyhow!("harness `{}` not found", s))?
                } else {
                    bail!("provide either --file <harness.yaml> or --slug <harness-slug>");
                };
                print_json(&test_harness_on_transcript(&spec, &transcript)?)?;
            }
            HarnessCommands::Sync { team, dir, no_builtins, state_path, home_dir } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let team_ids = if !team.is_empty() {
                    team
                } else {
                    let eff = cfg.effective_event_teams(None);
                    if !eff.is_empty() { eff } else { vec![resolve_team(&mut cfg, None, &api).await?] }
                };
                let harnesses = load_harnesses(&dir, !no_builtins)?;
                let update_cfg = home_dir.is_none() && state_path.is_none();
                let sp = state_path.unwrap_or_else(default_watcher_state_path);
                print_json(&sync_harnesses_once(&http, &server, &api.token, &team_ids, &harnesses, &resolve_home(home_dir), &sp, update_cfg).await?)?;
            }
            HarnessCommands::Default { slug } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                if let Some(s) = slug {
                    let user: Value = api.put_json("/api/v1/me/preferred-harness", &SetPreferredHarnessRequest { preferred_harness: s.clone() }).await?;
                    cfg.preferred_harness = Some(s.clone());
                    cfg.save()?;
                    print_json(&json!({ "preferred_harness": s, "user": user }))?;
                } else {
                    let user: biome_core::User = api.get_json("/api/v1/me").await?;
                    print_json(&json!({ "preferred_harness": user.preferred_harness.or(cfg.preferred_harness) }))?;
                }
            }
            HarnessCommands::Heartbeat { dir, no_builtins, preferred, home_dir } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let harnesses = load_harnesses(&dir, !no_builtins)?;
                let pref = preferred.or_else(|| cfg.preferred_harness.clone());
                print_json(&send_presence_heartbeat(&http, &server, &api.token, pref.as_deref(), &harnesses, &resolve_home(home_dir)).await?)?;
            }
        },

        Commands::Plugin { action } => match action {
            PluginCommands::Install { harness, target } => {
                print_json(&json!({ "installed": true, "path": install_plugin(&harness, target)?, "harness": harness }))?;
            }
            PluginCommands::Hook { harness, event, team, verbose } => {
                let token = if event == "session-start" {
                    cfg.require_token_for_server(&server, cli.token).ok().unwrap_or_default()
                } else {
                    cfg.require_token_for_server(&server, cli.token)?
                };
                let mut stdin_buf = String::new();
                std::io::stdin().read_to_string(&mut stdin_buf)?;
                let sync_res = run_plugin_hook(&http, &server, &token, &harness, &event, team, &stdin_buf).await?;
                if verbose {
                    let mut out = sync_res.details;
                    if let Some(obj) = out.as_object_mut() { obj.insert("hook_output".to_string(), sync_res.hook_output); }
                    print_json(&out)?;
                } else {
                    println!("{}", serde_json::to_string(&sync_res.hook_output)?);
                }
            }
        },

        Commands::Thread { action } => {
            let token_override = cli.token.as_deref().is_some_and(|t| cfg.require_token_for_server(&server, None).ok().as_deref() != Some(t));
            let api = make_api(&cfg, &http, &server, cli.token)?;
            match action {
                ThreadCommands::Create { team, title, message, from, to, attach } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let metadata = maybe_upload_attachments(&api, tid, format!("Thread attachments: {}", title), &attach).await?;
                    let final_msg = match message {
                        Some(m) if !m.trim().is_empty() => Some(m),
                        _ if !attach.is_empty() => Some("Attached file(s).".to_string()),
                        other => other,
                    };
                    api.print_post(&format!("/api/v1/teams/{}/threads", tid), &CreateThreadRequest {
                        title, message: final_msg, from_session: resolve_from_session(&cfg, token_override, from), target_session: to, metadata,
                    }).await?;
                }
                ThreadCommands::List { team, session } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let mut q = Vec::new();
                    if let Some(s) = session { q.push(("session", s)); }
                    api.print_get_query(&format!("/api/v1/teams/{}/threads", tid), &q).await?;
                }
                ThreadCommands::Get { team, thread } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let mut val: Value = api.get_json(&format!("/api/v1/teams/{}/threads/{}", tid, thread)).await?;
                    let sess_label = cfg.resolve_session_key(None).unwrap_or_else(|| format!("thread-{}", thread));
                    if let Some(msgs) = val.get_mut("messages").and_then(Value::as_array_mut) {
                        download_msg_attachments(&cfg, &api, tid, &sess_label, msgs).await;
                    }
                    print_json(&val)?;
                }
                ThreadCommands::Reply { team, thread, message, from, attach } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let metadata = maybe_upload_attachments(&api, tid, format!("Reply attachments for thread {}", thread), &attach).await?;
                    api.print_post(&format!("/api/v1/teams/{}/threads/{}/messages", tid, thread), &PostThreadMessageRequest {
                        message, from_session: resolve_from_session(&cfg, token_override, from), metadata,
                    }).await?;
                }
            }
        }

        Commands::Message { action } => {
            let token_override = cli.token.as_deref().is_some_and(|t| cfg.require_token_for_server(&server, None).ok().as_deref() != Some(t));
            let api = make_api(&cfg, &http, &server, cli.token)?;
            match action {
                MessageCommands::Send { team, to, from, title, thread, new_thread, wake, message, attach } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let metadata = maybe_upload_attachments(&api, tid, format!("Attachments for {}", to), &attach).await?;
                    let encoded_to = biome_core::percent_encode_unreserved(&to);
                    let from_session = resolve_from_session(&cfg, token_override, from);
                    let resp: Value = api.post_json(&format!("/api/v1/teams/{}/sessions/{}/messages", tid, encoded_to), &SendSessionMessageRequest {
                        message, title, from_session, thread_id: thread, new_thread, wake, metadata,
                    }).await?;
                    if wake && resp.get("woken").and_then(Value::as_bool) == Some(false) {
                        eprintln!("note: message delivered, but target session `{}` could not be woken", to);
                    }
                    print_json(&resp)?;
                }
                MessageCommands::Inbox { team, session } => {
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let resolved_session = cfg.resolve_session_key(session).ok_or_else(|| {
                        anyhow::anyhow!("could not auto-derive active session; pass --session <SESSION_KEY_OR_ID> or set BIOME_SESSION_KEY")
                    })?;
                    let encoded_session = biome_core::percent_encode_unreserved(&resolved_session);
                    let mut val: Value = api.get_json(&format!("/api/v1/teams/{}/sessions/{}/inbox", tid, encoded_session)).await?;
                    if let Some(threads) = val.get_mut("threads").and_then(Value::as_array_mut) {
                        for th in threads {
                            if let Some(msgs) = th.get_mut("messages").and_then(Value::as_array_mut) {
                                download_msg_attachments(&cfg, &api, tid, &resolved_session, msgs).await;
                            }
                        }
                    }
                    print_json(&val)?;
                }
            }
        }

        Commands::Setup {
            local, custom, local_port, local_data_dir, dev_email, team_slug, team_name, invite,
            model_provider, model_api_key, auto_join_domain, no_github_provider,
            gitlab_provider, slack_provider, github_repo, slack_signing_secret,
            plugin, preferred_harness, worker_model, plugin_root, config_path, home_dir, no_daemon, no_router, non_interactive,
        } => {
            let start_daemon = !no_daemon && config_path.is_none();
            let skip_router_env = std::env::var("BIOME_SKIP_ROUTER_SETUP").ok().as_deref() == Some("1");
            let with_router = !no_router && !skip_router_env && config_path.is_none();
            let res = run_setup_command(SetupOptions {
                server_url: cli.server.clone(), local_mode: local, custom, local_port, local_data_dir,
                token: cli.token, dev_email, team_slug, team_name, invite_code: invite,
                model_provider, model_api_key, model_provider_keys: Vec::new(),
                coordinator_model: None, scribe_model: None, embedding_model: None,
                auto_join_domain, install_github_provider: !no_github_provider,
                install_gitlab_provider: gitlab_provider, install_slack_provider: slack_provider,
                github_repo, slack_signing_secret, plugins: plugin, preferred_harness, worker_model,
                notify_channel: None, notify_url: None,
                plugin_root_override: plugin_root, config_path_override: config_path,
                home_override: home_dir, start_daemon, with_router, non_interactive,
            }).await?;
            if non_interactive { print_json(&res)?; }
        }

        Commands::Config { action } => match action.unwrap_or(ConfigCommands::Show) {
            ConfigCommands::Show => print_config_json(&cfg)?,
            ConfigCommands::Set { auto_download_attachments, inbox_dir, max_auto_download_mb, preferred_harness, worker_model, worker_permissions, desktop_notifications } => {
                if let Some(v) = auto_download_attachments { cfg.auto_download_attachments = Some(v); }
                if let Some(dir) = inbox_dir { cfg.inbox_dir = Some(dir); }
                if let Some(mb) = max_auto_download_mb {
                    let clamped = mb.clamp(1, 1024) as i64;
                    cfg.max_auto_download_bytes = Some(clamped * 1024 * 1024);
                }
                if let Some(h) = preferred_harness {
                    let trimmed = h.trim().to_string();
                    cfg.preferred_harness = (!trimmed.is_empty()).then_some(trimmed);
                }
                if let Some(m) = worker_model {
                    let trimmed = m.trim().to_string();
                    cfg.worker_model = (!trimmed.is_empty()).then_some(trimmed);
                }
                if let Some(p) = worker_permissions {
                    let norm = p.trim().to_ascii_lowercase();
                    if !matches!(norm.as_str(), "auto" | "bypass" | "strict") {
                        bail!("invalid --worker-permissions `{}` (expected `auto`, `bypass`, or `strict`)", p);
                    }
                    cfg.worker_permissions = Some(norm);
                }
                if let Some(v) = desktop_notifications {
                    cfg.desktop_notifications = Some(v);
                }
                cfg.save()?;
                print_config_json(&cfg)?;
            }
        },

        Commands::Stream { team, once, limit, interval_ms, json: json_mode } => {
            let api = make_api(&cfg, &http, &server, cli.token)?;
            let tid = resolve_team(&mut cfg, team, &api).await?;
            let mut seen: HashSet<String> = HashSet::new();
            let mut cursor: Option<String> = None;
            let mut initialized_stream = false;
            let emit_tty_notify = !once
                && !json_mode
                && cfg.effective_desktop_notifications()
                && std::io::stdout().is_terminal();
            if !once && !json_mode {
                if !write_stdout_line(&format!("\x1b[1;36m● Biome Shared Live Context\x1b[0m  \x1b[2m· {} · team {}\x1b[0m", server, &tid.to_string()[..8]))? {
                    return Ok(());
                }
                let _ = std::io::stdout().flush();
            }
            loop {
                let mut params = vec![("limit", limit.to_string())];
                if let Some(ref c) = cursor { params.push(("since", c.clone())); }
                match api.get_query(&format!("/api/v1/teams/{}/stream", tid), &params).await {
                    Ok(r) if r.status().is_success() => {
                        if let Ok(val) = r.json::<Value>().await {
                            if let Some(c) = val.get("cursor").and_then(Value::as_str) { cursor = Some(c.to_string()); }
                            if once && json_mode { print_json(&val)?; break; }
                            if let Some(items) = val.get("items").and_then(Value::as_array) {
                                let mut pipe_closed = false;
                                for item in items {
                                    let id = item.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                                    if !id.is_empty() && !seen.insert(id) { continue; }
                                    let ok = if json_mode {
                                        write_stdout_line(&serde_json::to_string(item)?)?
                                    } else {
                                        print_stream_item(item)?
                                    };
                                    if !ok {
                                        pipe_closed = true;
                                        break;
                                    }
                                    if initialized_stream && emit_tty_notify {
                                        maybe_emit_stream_osc9(item);
                                    }
                                }
                                let _ = std::io::stdout().flush();
                                if pipe_closed { break; }
                            }
                            initialized_stream = true;
                        }
                    }
                    Ok(r) if once => { check_resp(r).await?; }
                    Err(_) if once => bail!("failed connecting to Biome stream at {}", server),
                    _ => {}
                }
                if once { break; }
                tokio::time::sleep(std::time::Duration::from_millis(interval_ms.max(150))).await;
            }
        }

        Commands::Compact { team, dry_run, older_than, as_of, max_log_entries } => {
            let older_than_seconds = match older_than.as_deref() {
                Some(raw) => Some(parse_duration_seconds(raw)?),
                None => None,
            };
            let cutoff_now = biome_core::parse_rfc3339_opt(as_of.as_deref(), "invalid RFC3339 --as-of timestamp")
                .map_err(anyhow::Error::msg)?
                .unwrap_or_else(chrono::Utc::now);
            let api = make_api(&cfg, &http, &server, cli.token)?;
            let tid = resolve_team(&mut cfg, team, &api).await?;
            let req = CompactionRequest {
                dry_run,
                as_of: as_of.clone(),
                older_than_seconds,
                max_log_entries,
                ..Default::default()
            };
            let mut report: CompactionReport = api.post_json(&format!("/api/v1/teams/{}/compact", tid), &req).await?;
            let inbox_max_age = older_than_seconds.unwrap_or((DEFAULT_LOG_RETENTION_DAYS as i64) * 86_400);
            report.local_inbox_files_removed = prune_local_inbox_dir(&cfg.effective_inbox_dir(), cutoff_now, inbox_max_age, dry_run);
            print_json(&report)?;
        }

        Commands::Reindex { team } => {
            let api = make_api(&cfg, &http, &server, cli.token)?;
            let tid = resolve_team(&mut cfg, team, &api).await?;
            api.print_post(&format!("/api/v1/teams/{}/reindex", tid), &json!({})).await?;
        }

        Commands::Notify { action } => match action {
            NotifyCommands::Phone { team, name, topic, server_url, no_test } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let base = validate_notify_url(&server_url, is_loopback_server(&api.server))?;
                let topic_name = match topic {
                    Some(t) => validate_ntfy_topic(&t)?,
                    None => generate_ntfy_topic(),
                };
                let full_url = format!("{}/{}", base.trim_end_matches('/'), topic_name);
                let mut res = configure_notify_channel(&api, tid, "ntfy", &name, &full_url, true).await?;
                if !no_test {
                    let test_sent = send_test_notification(&api, tid).await.is_ok();
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert("test_sent".to_string(), Value::Bool(test_sent));
                    }
                }
                print_json(&res)?;
            }
            NotifyCommands::Slack { webhook_url, team, name, no_test } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let valid = validate_notify_url(&webhook_url, is_loopback_server(&api.server))?;
                let mut res = configure_notify_channel(&api, tid, "slack", &name, &valid, false).await?;
                if !no_test {
                    let test_sent = send_test_notification(&api, tid).await.is_ok();
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert("test_sent".to_string(), Value::Bool(test_sent));
                    }
                }
                print_json(&res)?;
            }
            NotifyCommands::Discord { webhook_url, team, name, no_test } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let valid = validate_notify_url(&webhook_url, is_loopback_server(&api.server))?;
                let mut res = configure_notify_channel(&api, tid, "discord", &name, &valid, false).await?;
                if !no_test {
                    let test_sent = send_test_notification(&api, tid).await.is_ok();
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert("test_sent".to_string(), Value::Bool(test_sent));
                    }
                }
                print_json(&res)?;
            }
            NotifyCommands::Webhook { url, team, name, no_test } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let valid = validate_notify_url(&url, is_loopback_server(&api.server))?;
                let mut res = configure_notify_channel(&api, tid, "webhook", &name, &valid, false).await?;
                if !no_test {
                    let test_sent = send_test_notification(&api, tid).await.is_ok();
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert("test_sent".to_string(), Value::Bool(test_sent));
                    }
                }
                print_json(&res)?;
            }
            NotifyCommands::Status { team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                print_json(&get_notify_status(&api, tid).await?)?;
            }
            NotifyCommands::Test { team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                let note = send_test_notification(&api, tid).await?;
                print_json(&json!({ "sent": true, "note_id": note.get("id") }))?;
            }
            NotifyCommands::Off { name, team } => {
                let api = make_api(&cfg, &http, &server, cli.token)?;
                let tid = resolve_team(&mut cfg, team, &api).await?;
                print_json(&disable_notify(&api, tid, name.as_deref()).await?)?;
            }
        },

        Commands::Skills { action } => match action {
            SkillsCommands::Add { source, ref_name, subdir, name, no_sync, data_dir, shared, team } => {
                let is_team_scope = shared || team.is_some();
                let allow_local_file = !is_team_scope || is_loopback_server(&server);
                let parsed = biome_server::skills::parse_skill_source_input(
                    &source,
                    ref_name.as_deref(),
                    subdir.as_deref(),
                    name.as_deref(),
                    allow_local_file,
                )
                .map_err(|e| anyhow::anyhow!(e))?;
                let eff_data_dir = data_dir.unwrap_or_else(default_local_data_dir);
                let synced_dir = if parsed.kind == "git" && !no_sync {
                    Some(
                        biome_server::skills::sync_git_skill_source(&eff_data_dir, &parsed, allow_local_file, true)
                            .await
                            .map_err(|e| anyhow::anyhow!(e))?,
                    )
                } else if parsed.kind == "dir" {
                    Some(PathBuf::from(&parsed.source))
                } else {
                    None
                };
                let discovered = synced_dir
                    .as_deref()
                    .map(|d| biome_server::skills::discover_skills_in_dir(d, &biome_server::skills::derive_source_label(&parsed)))
                    .unwrap_or_default();

                if is_team_scope {
                    maybe_autostart_local_server(&server).await;
                    let api = make_api(&cfg, &http, &server, cli.token)?;
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let mut existing = fetch_team_worker_skills(&api, tid, is_loopback_server(&server)).await?;
                    existing.retain(|s| !skill_sources_match(s, &parsed));
                    existing.push(parsed.clone());
                    let resp: Value = api
                        .put_json(
                            &format!("/api/v1/teams/{}/coordinator/config", tid),
                            &json!({ "worker_skills": existing }),
                        )
                        .await?;
                    print_json(&json!({
                        "scope": "team",
                        "team_id": tid,
                        "source": parsed,
                        "synced_dir": synced_dir,
                        "skills_count": discovered.len(),
                        "skills": discovered,
                        "worker_skills": resp.pointer("/config/worker_skills").cloned().unwrap_or(json!([])),
                    }))?;
                } else {
                    cfg.worker_skill_sources.retain(|s| !skill_sources_match(s, &parsed));
                    cfg.worker_skill_sources.push(parsed.clone());
                    cfg.save()?;
                    print_json(&json!({
                        "scope": "local",
                        "source": parsed,
                        "synced_dir": synced_dir,
                        "skills_count": discovered.len(),
                        "skills": discovered,
                        "sources_count": cfg.worker_skill_sources.len(),
                    }))?;
                }
            }
            SkillsCommands::List { dir, data_dir, shared, team } => {
                let eff_data_dir = data_dir.unwrap_or_else(default_local_data_dir);
                let mut team_sources: Vec<WorkerSkillSource> = Vec::new();
                if shared || team.is_some() {
                    maybe_autostart_local_server(&server).await;
                    let api = make_api(&cfg, &http, &server, cli.token)?;
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    team_sources = fetch_team_worker_skills(&api, tid, is_loopback_server(&server)).await?;
                }
                let extra_dirs: Vec<String> = dir.iter().map(|p| p.to_string_lossy().to_string()).collect();
                let resolved = biome_server::skills::resolve_worker_skills(
                    &eff_data_dir,
                    &extra_dirs,
                    None,
                    None,
                    None,
                    &team_sources,
                    &[],
                    true,
                )
                .await;
                print_json(&json!({
                    "sources": cfg.worker_skill_sources,
                    "team_sources": team_sources,
                    "skill_dirs": resolved.skill_dirs,
                    "skills_count": resolved.skills.len(),
                    "skills": resolved.skills,
                }))?;
            }
            SkillsCommands::Sync { target, data_dir, shared, team } => {
                let eff_data_dir = data_dir.unwrap_or_else(default_local_data_dir);
                let mut entries: Vec<(WorkerSkillSource, bool)> = cfg
                    .worker_skill_sources
                    .iter()
                    .cloned()
                    .map(|s| (s, true))
                    .collect();
                if shared || team.is_some() {
                    maybe_autostart_local_server(&server).await;
                    let api = make_api(&cfg, &http, &server, cli.token)?;
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let allow_local = is_loopback_server(&server);
                    for s in fetch_team_worker_skills(&api, tid, allow_local).await? {
                        entries.push((s, allow_local));
                    }
                }
                let query = target.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let mut synced = Vec::new();
                for (src, allow_local) in entries.iter().filter(|(s, _)| s.kind.eq_ignore_ascii_case("git")) {
                    if let Some(q) = query {
                        if !skill_source_matches_query(src, q) {
                            continue;
                        }
                    }
                    let local_dir = biome_server::skills::sync_git_skill_source(&eff_data_dir, src, *allow_local, true)
                        .await
                        .map_err(|e| anyhow::anyhow!(e))?;
                    let label = biome_server::skills::derive_source_label(src);
                    let skills = biome_server::skills::discover_skills_in_dir(&local_dir, &label);
                    synced.push(json!({
                        "source": src,
                        "synced_dir": local_dir,
                        "skills_count": skills.len(),
                        "skills": skills,
                    }));
                }
                print_json(&json!({ "synced_count": synced.len(), "synced": synced }))?;
            }
            SkillsCommands::Remove { target, data_dir, shared, team } => {
                let q = target.trim();
                if q.is_empty() { bail!("skill source target cannot be empty"); }
                let eff_data_dir = data_dir.unwrap_or_else(default_local_data_dir);
                if shared || team.is_some() {
                    maybe_autostart_local_server(&server).await;
                    let api = make_api(&cfg, &http, &server, cli.token)?;
                    let tid = resolve_team(&mut cfg, team, &api).await?;
                    let mut existing = fetch_team_worker_skills(&api, tid, is_loopback_server(&server)).await?;
                    let exact_matches = existing.iter().filter(|s| skill_source_exact_match(s, q)).count();
                    let matches = if exact_matches > 0 {
                        exact_matches
                    } else {
                        existing.iter().filter(|s| skill_source_matches_query(s, q)).count()
                    };
                    if matches > 1 && exact_matches == 0 {
                        bail!("ambiguous skill source `{}` matches {} entries; pass the full source URL/path or unique name", q, matches);
                    }
                    let before = existing.len();
                    existing.retain(|s| !(if exact_matches > 0 { skill_source_exact_match(s, q) } else { skill_source_matches_query(s, q) }));
                    let removed = before.saturating_sub(existing.len());
                    if removed > 0 {
                        let _: Value = api.put_json(
                            &format!("/api/v1/teams/{}/coordinator/config", tid),
                            &json!({ "worker_skills": existing }),
                        )
                        .await?;
                    }
                    print_json(&json!({ "scope": "team", "team_id": tid, "removed": removed, "remaining": existing.len() }))?;
                } else {
                    let exact_matches = cfg.worker_skill_sources.iter().filter(|s| skill_source_exact_match(s, q)).count();
                    let matches = if exact_matches > 0 {
                        exact_matches
                    } else {
                        cfg.worker_skill_sources.iter().filter(|s| skill_source_matches_query(s, q)).count()
                    };
                    if matches > 1 && exact_matches == 0 {
                        bail!("ambiguous skill source `{}` matches {} entries; pass the full source URL/path or unique name", q, matches);
                    }
                    let mut removed_sources = Vec::new();
                    cfg.worker_skill_sources.retain(|s| {
                        let matched = if exact_matches > 0 { skill_source_exact_match(s, q) } else { skill_source_matches_query(s, q) };
                        if matched {
                            removed_sources.push(s.clone());
                            false
                        } else {
                            true
                        }
                    });
                    for s in &removed_sources {
                        if s.kind.eq_ignore_ascii_case("git") {
                            let checkout = biome_server::skills::repo_checkout_dir(&eff_data_dir, s);
                            let still_used = cfg.worker_skill_sources.iter().any(|other| {
                                other.kind.eq_ignore_ascii_case("git")
                                    && biome_server::skills::repo_checkout_dir(&eff_data_dir, other) == checkout
                            });
                            if !still_used {
                                let _ = biome_server::skills::remove_managed_repo_checkout(&eff_data_dir, s);
                            }
                        }
                    }
                    if !removed_sources.is_empty() {
                        cfg.save()?;
                    }
                    print_json(&json!({
                        "scope": "local",
                        "removed": removed_sources.len(),
                        "remaining": cfg.worker_skill_sources.len(),
                    }))?;
                }
            }
        },
        Commands::Router { action } => match action {
            RouterCommands::Pull { url, model_path, force, no_runtime } => {
                let res = pull_router_model(url, model_path, force, !no_runtime).await?;
                print_json(&res)?;
            }
            RouterCommands::Start { port, model_path, data_dir, ctx_size } => {
                let status = start_local_router(port, model_path, data_dir, ctx_size).await?;
                print_json(&status)?;
            }
            RouterCommands::Stop { port, data_dir } => {
                let stopped = stop_local_router(port, data_dir).await?;
                print_json(&json!({ "stopped": stopped, "port": port }))?;
            }
            RouterCommands::Status { port, model_path, data_dir } => {
                let status = router_status(port, model_path, data_dir).await;
                print_json(&status)?;
            }
        },
    }

    Ok(())
}

async fn fetch_team_worker_skills(api: &Api, team_id: Uuid, allow_local: bool) -> Result<Vec<WorkerSkillSource>> {
    let cur: Value = api.get_json(&format!("/api/v1/teams/{}/coordinator/config", team_id)).await?;
    let raw: Vec<WorkerSkillSource> = cur
        .pointer("/config/worker_skills")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    biome_server::skills::validate_worker_skill_sources(&raw, allow_local)
        .map_err(|e| anyhow::anyhow!("invalid worker_skills returned by server: {}", e))
}

fn skill_sources_match(a: &WorkerSkillSource, b: &WorkerSkillSource) -> bool {
    a.kind.eq_ignore_ascii_case(&b.kind)
        && a.source == b.source
        && a.ref_name == b.ref_name
        && a.subdir == b.subdir
}

fn skill_source_exact_match(src: &WorkerSkillSource, query: &str) -> bool {
    let q = query.trim();
    if src.source == q || src.source.trim_end_matches('/') == q.trim_end_matches('/') {
        return true;
    }
    if src.kind == "dir" {
        if let Ok(canon) = std::fs::canonicalize(q) {
            if src.source == canon.to_string_lossy() {
                return true;
            }
        }
    }
    false
}

fn skill_source_matches_query(src: &WorkerSkillSource, query: &str) -> bool {
    let q = query.trim();
    if skill_source_exact_match(src, q) {
        return true;
    }
    if src.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(q)) {
        return true;
    }
    biome_server::skills::derive_source_label(src).eq_ignore_ascii_case(q)
}

fn parse_duration_seconds(raw: &str) -> Result<i64> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() { bail!("duration cannot be empty"); }
    let (num_str, mult) = if let Some(s) = trimmed.strip_suffix('d') { (s, 86_400i64) }
        else if let Some(s) = trimmed.strip_suffix('h') { (s, 3_600i64) }
        else if let Some(s) = trimmed.strip_suffix('m') { (s, 60i64) }
        else if let Some(s) = trimmed.strip_suffix('s') { (s, 1i64) }
        else { (trimmed.as_str(), 1i64) };
    let val: i64 = num_str.trim().parse().with_context(|| format!("invalid duration `{}` (expected e.g. 30d, 12h, 15m, 0s)", raw))?;
    if val < 0 { bail!("duration `{}` cannot be negative", raw); }
    let secs = val.checked_mul(mult).ok_or_else(|| anyhow::anyhow!("duration `{}` is too large", raw))?;
    Ok(secs.min(biome_core::MAX_RETENTION_SECONDS))
}

fn prune_local_inbox_dir(root: &std::path::Path, now: chrono::DateTime<chrono::Utc>, max_age_seconds: i64, dry_run: bool) -> u64 {
    let Ok(root_meta) = std::fs::symlink_metadata(root) else { return 0 };
    if !root_meta.is_dir() || root.parent().is_none() || dirs::home_dir().as_deref() == Some(root) {
        return 0;
    }
    let cutoff = biome_core::retention_cutoff(now, max_age_seconds);
    fn walk(dir: &std::path::Path, root: &std::path::Path, cutoff: chrono::DateTime<chrono::Utc>, dry_run: bool, removed: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if meta.is_dir() {
                walk(&path, root, cutoff, dry_run, removed);
            } else if meta.is_file() {
                let mtime: chrono::DateTime<chrono::Utc> = match meta.modified() {
                    Ok(t) => t.into(),
                    Err(_) => continue,
                };
                if mtime <= cutoff && (dry_run || std::fs::remove_file(&path).is_ok()) {
                    *removed += 1;
                }
            }
        }
        if !dry_run && dir != root {
            let _ = std::fs::remove_dir(dir);
        }
    }
    let mut removed = 0u64;
    walk(root, root, cutoff, dry_run, &mut removed);
    removed
}

fn strip_ansi_and_controls(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn print_stream_item(item: &Value) -> Result<bool> {
    let field = |k: &str, d: &'static str| strip_ansi_and_controls(item.get(k).and_then(Value::as_str).unwrap_or(d));
    let hhmmss = field("created_at", "").split('T').nth(1).map(|t| t.chars().take(8).collect::<String>()).unwrap_or_else(|| "00:00:00".to_string());
    let (badge, color) = match item.get("kind").and_then(Value::as_str).unwrap_or("event") {
        "session" => ("SESSION", "\x1b[1;36m"),
        "turn" => ("TURN   ", "\x1b[1;34m"),
        "scribe" => ("SCRIBE ", "\x1b[1;35m"),
        "route" => ("ROUTE  ", "\x1b[1;33m"),
        "inject" => ("INJECT ", "\x1b[1;32m"),
        "note" => ("NOTE   ", "\x1b[36m"),
        "message" => ("MESSAGE", "\x1b[32m"),
        _ => ("EVENT  ", "\x1b[33m"),
    };
    let (actor, title, summary) = (field("actor", ""), field("title", ""), field("summary", ""));
    let line = if summary.is_empty() {
        format!("\x1b[2m{}\x1b[0m  {}{}\x1b[0m  \x1b[1m{}\x1b[0m  ·  {}", hhmmss, color, badge, actor, title)
    } else {
        format!("\x1b[2m{}\x1b[0m  {}{}\x1b[0m  \x1b[1m{}\x1b[0m  ·  {} — {}", hhmmss, color, badge, actor, title, summary)
    };
    write_stdout_line(&line)
}

fn maybe_emit_stream_osc9(item: &Value) {
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind != "route" {
        return;
    }
    let raw_title = item.get("title").and_then(Value::as_str).unwrap_or("");
    let raw_summary = item.get("summary").and_then(Value::as_str).unwrap_or("");
    let is_outcome = raw_title.starts_with("Worker completed:")
        || raw_title.starts_with("Worker failed:")
        || raw_title.starts_with("Session completed:")
        || raw_title.starts_with("Session failed:");
    let is_spawn = raw_summary.starts_with("Started local ");
    if !is_outcome && !is_spawn {
        return;
    }
    let title = strip_ansi_and_controls(raw_title);
    let msg = if is_spawn {
        format!("Biome worker started: {}", title.trim())
    } else {
        let summary_body = raw_summary.split_once("): ").map(|(_, r)| r).unwrap_or(raw_summary);
        let summary = strip_ansi_and_controls(summary_body);
        if summary.trim().is_empty() {
            format!("Biome: {}", title.trim())
        } else {
            format!("Biome: {} — {}", title.trim(), summary.trim())
        }
    };
    let clean: String = msg
        .chars()
        .filter(|c| !c.is_control())
        .take(180)
        .collect();
    if clean.is_empty() {
        return;
    }
    let seq = if std::env::var("TMUX").ok().is_some_and(|v| !v.trim().is_empty()) {
        format!("\x1bPtmux;\x1b\x1b]9;{}\x07\x1b\\", clean)
    } else {
        format!("\x1b]9;{}\x07", clean)
    };
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(seq.as_bytes());
    let _ = out.flush();
}

async fn upload_message_attachments(api: &Api, team_id: Uuid, title: &str, files: &[PathBuf]) -> Result<Value> {
    let filenames: Vec<String> = files.iter().map(|p| p.file_name().and_then(|s| s.to_str()).unwrap_or("attachment.bin").to_string()).collect();
    let note: Note = api.post_json(&format!("/api/v1/teams/{}/notes", team_id), &CreateNoteRequest {
        title: title.to_string(), content: format!("Attached files: {}", filenames.join(", ")),
        summary: Some(format!("{} attached file(s)", files.len())),
        tags: vec!["attachment".to_string(), "message".to_string()], author_kind: Some("agent".to_string()),
        parent_note_id: None, supersedes_note_id: None, valid_until: None,
        metadata: json!({ "message_attachment_bundle": true }),
    }).await?;
    let mut att_entries = Vec::with_capacity(files.len());
    let include_local_source = is_loopback_server(&api.server);
    let host = include_local_source.then(local_hostname).flatten();
    for path in files {
        let att = upload_attachment_file(api, team_id, note.id, path).await?;
        let source_path = include_local_source
            .then(|| std::fs::canonicalize(path).ok().map(|p| p.display().to_string()))
            .flatten();
        let mut entry = json!({
            "id": att.id,
            "note_id": note.id,
            "filename": att.filename,
            "content_type": att.content_type,
            "size_bytes": att.size_bytes,
            "sha256": att.sha256,
        });
        if let Some(obj) = entry.as_object_mut() {
            if let Some(sp) = source_path {
                obj.insert("source_path".to_string(), Value::String(sp));
            }
            if let Some(ref h) = host {
                obj.insert("source_host".to_string(), Value::String(h.clone()));
            }
        }
        att_entries.push(entry);
    }
    Ok(json!({ "attachment_note_id": note.id, "attachments": att_entries }))
}

async fn upload_attachment_file(api: &Api, team_id: Uuid, note_id: Uuid, file: &PathBuf) -> Result<NoteAttachment> {
    let filename = file.file_name().and_then(|s| s.to_str()).unwrap_or("attachment.bin").to_string();
    let data = std::fs::read(file).with_context(|| format!("failed reading attachment {}", file.display()))?;
    let part = reqwest::multipart::Part::bytes(data).file_name(filename.clone()).mime_str(guess_mime(&filename))?;
    let form = reqwest::multipart::Form::new().part("file", part);
    let resp = api.http.post(api.url(&format!("/api/v1/teams/{}/notes/{}/attachments", team_id, note_id)))
        .bearer_auth(&api.token).multipart(form).send().await?;
    Ok(check_resp(resp).await?.json().await?)
}

fn guess_mime(filename: &str) -> &'static str {
    let lower = filename.to_lowercase();
    if lower.ends_with(".md") { "text/markdown" }
    else if lower.ends_with(".txt") || lower.ends_with(".log") || lower.ends_with(".csv") { "text/plain" }
    else if lower.ends_with(".json") { "application/json" }
    else if lower.ends_with(".png") { "image/png" }
    else if lower.ends_with(".pdf") { "application/pdf" }
    else { "application/octet-stream" }
}

fn parse_event_field_specs(specs: &[String]) -> Result<HashMap<String, EventFieldSchema>> {
    let mut out = HashMap::new();
    for raw in specs {
        let parts: Vec<&str> = raw.split(':').collect();
        if !(2..=3).contains(&parts.len()) { bail!("invalid --field `{}` (expected `name:type` or `name:type:required`)", raw); }
        let (name, field_type) = (parts[0].trim(), parts[1].trim());
        if name.is_empty() || field_type.is_empty() { bail!("invalid --field `{}`: name and type must be non-empty", raw); }
        let required = match parts.get(2).map(|s| s.trim()) {
            None | Some("" | "optional" | "false") => false,
            Some("required" | "true") => true,
            Some(other) => bail!("invalid --field `{}` modifier `{}` (expected `required` or `optional`)", raw, other),
        };
        out.insert(name.to_string(), EventFieldSchema { field_type: field_type.to_string(), required, allowed_values: vec![] });
    }
    Ok(out)
}

fn parse_key_value_pairs(items: &[String], sep: char) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    for raw in items {
        let Some((k, v)) = raw.split_once(sep) else { bail!("invalid pair `{}` (expected `key{}value`)", raw, sep); };
        let key = k.trim();
        if key.is_empty() { bail!("empty key in `{}`", raw); }
        out.insert(key.to_string(), v.trim().to_string());
    }
    Ok(out)
}

fn slugify_team_name(name: &str) -> String {
    let s = setup_slugify_team_name(name);
    if s.is_empty() { "team".to_string() } else { s }
}

async fn resolve_team_ref(api: &Api, raw: &str) -> Result<Uuid> {
    Ok(resolve_team_ref_with_slug(api, raw).await?.0)
}

async fn resolve_team_ref_with_slug(api: &Api, raw: &str) -> Result<(Uuid, Option<String>)> {
    let trimmed = raw.trim();
    if let Ok(uuid) = Uuid::parse_str(trimmed) { return Ok((uuid, None)); }
    let body: Value = api.get_json("/api/v1/teams").await?;
    let teams: Vec<TeamWithRole> = serde_json::from_value(body.get("teams").cloned().unwrap_or(json!([])))?;
    teams.into_iter()
        .find(|t| t.team.slug.eq_ignore_ascii_case(trimmed))
        .map(|t| (t.team.id, Some(t.team.slug)))
        .ok_or_else(|| anyhow::anyhow!("team `{}` not found among your teams", trimmed))
}

fn resolve_from_session(cfg: &CliConfig, token_override: bool, from: Option<String>) -> Option<String> {
    if token_override {
        from.or_else(|| {
            std::env::var("BIOME_SESSION_KEY")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
    } else {
        cfg.resolve_session_key(from)
    }
}

async fn resolve_team(cfg: &mut CliConfig, team: Option<Uuid>, api: &Api) -> Result<Uuid> {
    if let Some(id) = team { return Ok(id); }
    if let Some(id) = std::env::var("BIOME_TEAM_ID").ok().and_then(|v| Uuid::parse_str(v.trim()).ok()) { return Ok(id); }
    if let Some((pinned_id, _, _)) = cfg.resolve_pinned_team(None) { return Ok(pinned_id); }
    if let Some(id) = cfg.default_team_id { return Ok(id); }
    let body: Value = api.get_json("/api/v1/teams").await?;
    let server_default = body.get("default_team_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
    let first_team = body.pointer("/teams/0/team/id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
    let resolved = server_default.or(first_team).ok_or_else(|| {
        anyhow::anyhow!("no default team found; join or create a team, or pass --team <UUID>")
    })?;
    cfg.default_team_id = Some(resolved);
    let _ = cfg.save();
    Ok(resolved)
}
