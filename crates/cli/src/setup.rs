use crate::api::{check_resp_ctx, Api};
use crate::config::{normalize_server_url, normalize_user_server_input, CliConfig};
use crate::daemon::{ensure_daemon_running, DaemonSpawnOptions};
use crate::local::{
    default_local_user_email, ensure_local_server_running, local_http_client, local_server_url,
    read_local_login_secret, DEFAULT_LOCAL_PORT,
};
use crate::plugin::{install_plugin, is_loopback_server};
use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use biome_core::{
    AuthInfoResponse, AuthResponse, CliAuthPollResponse, CliAuthStartResponse, CreateTeamRequest,
    DevLoginRequest, JoinTeamInviteRequest, ProviderRecord, SetPreferredHarnessRequest, Team,
    TeamWithRole, UpdateTeamSettingsRequest, UpsertTeamSecretRequest, UpsertYamlSpecRequest,
};
use crossterm::cursor::{Hide, MoveToColumn, MoveUp, Show};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::style::{Attribute, Color, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, Clear, ClearType};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

pub const DEFAULT_GITHUB_PROVIDER_YAML: &str =
    include_str!("../../../examples/providers/github.yaml");
pub const DEFAULT_GITHUB_POLL_PROVIDER_YAML: &str =
    include_str!("../../../examples/providers/github-poll.yaml");
pub const DEFAULT_GITLAB_PROVIDER_YAML: &str =
    include_str!("../../../examples/providers/gitlab.yaml");
pub const DEFAULT_GITLAB_POLL_PROVIDER_YAML: &str =
    include_str!("../../../examples/providers/gitlab-poll.yaml");
pub const DEFAULT_SLACK_PROVIDER_YAML: &str =
    include_str!("../../../examples/providers/slack.yaml");

pub const DEFAULT_CLOUD_SERVER_URL: &str = "";
pub const OPENROUTER_AUTH_URL: &str = "https://openrouter.ai/auth";
pub const OPENROUTER_EXCHANGE_URL: &str = "https://openrouter.ai/api/v1/auth/keys";

const MODEL_ROLES: [&str; 4] = ["coordinator", "scribe", "worker", "embedding"];

const LOCAL_SUBSCRIPTION_HARNESSES: &[(&str, &str)] = &[
    ("agy", "Antigravity (agy)"),
    ("claude", "Claude Code (claude)"),
    ("codex", "Codex (codex)"),
    ("gemini", "Gemini CLI (gemini)"),
    ("pi", "Pi (pi)"),
    ("opencode", "OpenCode (opencode)"),
];

fn cli_harness_models_for_role(harness: &str, role: &str) -> &'static [&'static str] {
    match (harness, role) {
        ("agy", "coordinator") => &["gemini-4-carbon-high", "gemini-4-helium-high", "gemini-4-neon-high", "claude-sonnet-5-5", "claude-haiku-5-5"],
        ("agy", "scribe") => &["gemini-4-helium-high", "gemini-4-argon-high", "gemini-4-carbon-high", "claude-haiku-5-5", "claude-sonnet-5-5"],
        ("agy", "worker") => &["gemini-4-neon-high", "gemini-4-carbon-high", "claude-sonnet-5-5", "claude-opus-5-5"],
        ("claude", "coordinator") => &["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"],
        ("claude", "scribe") => &["claude-haiku-5-5", "claude-sonnet-5-5"],
        ("claude", "worker") => &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
        ("codex", "coordinator") => &["gpt-6.2-sol", "gpt-6-luna"],
        ("codex", "scribe") => &["gpt-6-luna", "gpt-6.2-sol"],
        ("codex", "worker") => &["gpt-6.2-sol", "gpt-6-luna"],
        ("gemini", "coordinator") => &["gemini-4-carbon-high", "gemini-4-helium-high", "gemini-4-neon-high", "gemini-3.8-flash"],
        ("gemini", "scribe") => &["gemini-4-helium-high", "gemini-4-argon-high", "gemini-4-carbon-high", "gemini-3.5-flash-lite"],
        ("gemini", "worker") => &["gemini-4-neon-high", "gemini-4-carbon-high", "gemini-4-helium-high"],
        (_, "coordinator") => &["gemini-4-carbon-high", "gemini-4-helium-high", "claude-haiku-5-5", "claude-sonnet-5-5", "gpt-6.2-sol"],
        (_, "scribe") => &["gemini-4-helium-high", "claude-haiku-5-5", "gpt-6-luna"],
        (_, "worker") => &["gemini-4-neon-high", "claude-sonnet-5-5", "claude-opus-5-5", "gpt-6.2-sol"],
        _ => &[],
    }
}

pub fn build_slack_app_manifest_yaml(webhook_url: &str, app_name: &str) -> String {
    let raw_name = if app_name.trim().is_empty() { "Biome" } else { app_name.trim() };
    let clean_name: String = raw_name.chars().filter(|c| !c.is_control()).take(64).collect();
    let clean_url: String = webhook_url.trim().chars().filter(|c| !c.is_control() && !c.is_whitespace()).collect();
    let quoted_name = serde_json::to_string(&clean_name).unwrap_or_else(|_| "\"Biome\"".to_string());
    let quoted_url = serde_json::to_string(&clean_url).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "display_information:\n  name: {name}\n  description: Shared context stream & autonomous workers for your team\nfeatures:\n  bot_user:\n    display_name: {name}\n    always_online: true\noauth_config:\n  scopes:\n    bot:\n      - app_mentions:read\n      - channels:history\n      - channels:join\n      - channels:read\nsettings:\n  event_subscriptions:\n    request_url: {url}\n    bot_events:\n      - app_mention\n      - message.channels\n  org_deploy_enabled: false\n  socket_mode_enabled: false\n  token_rotation_enabled: false\n",
        name = quoted_name,
        url = quoted_url
    )
}

pub fn build_slack_app_manifest_url(webhook_url: &str, app_name: &str) -> String {
    format!(
        "https://api.slack.com/apps?new_app=1&manifest_yaml={}",
        biome_core::percent_encode_unreserved(&build_slack_app_manifest_yaml(webhook_url, app_name))
    )
}

pub fn detect_git_github_repo(dir: &Path) -> Option<String> {
    let mut cursor = Some(dir);
    while let Some(d) = cursor {
        let git_cfg = d.join(".git").join("config");
        if git_cfg.is_file() {
            if let Ok(text) = std::fs::read_to_string(&git_cfg) {
                for line in text.lines() {
                    if let Some(rest) = line.trim().strip_prefix("url") {
                        let raw = rest.trim_start().strip_prefix('=').map(str::trim).unwrap_or("");
                        if let Some(repo) = extract_github_owner_repo(raw) {
                            return Some(repo);
                        }
                    }
                }
            }
            return None;
        }
        cursor = d.parent();
    }
    None
}

pub fn detect_nearby_github_repos(dir: &Path) -> Vec<String> {
    let mut repos: Vec<String> = Vec::new();
    if let Some(r) = detect_git_github_repo(dir) {
        repos.push(r);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return repos;
    };
    let mut child_repos: Vec<String> = Vec::new();
    for entry in entries.flatten().take(32) {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || matches!(name_str.as_ref(), "node_modules" | "target" | "dist" | "build" | "vendor") {
            continue;
        }
        let path = entry.path();
        let git_cfg = path.join(".git").join("config");
        if !git_cfg.is_file() {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&git_cfg) {
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("url") {
                    let raw = rest.trim_start().strip_prefix('=').map(str::trim).unwrap_or("");
                    if let Some(repo) = extract_github_owner_repo(raw) {
                        if !repos.contains(&repo) && !child_repos.contains(&repo) {
                            child_repos.push(repo);
                        }
                        break;
                    }
                }
            }
        }
        if repos.len() + child_repos.len() >= 8 {
            break;
        }
    }
    child_repos.sort();
    repos.extend(child_repos);
    repos.truncate(8);
    repos
}

fn has_github_cli_or_token() -> bool {
    if std::env::var("GITHUB_TOKEN").ok().is_some_and(|v| !v.trim().is_empty()) {
        return true;
    }
    std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()
        .is_some_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
}

fn extract_github_owner_repo(raw: &str) -> Option<String> {
    let stripped = raw
        .strip_prefix("https://github.com/")
        .or_else(|| raw.strip_prefix("http://github.com/"))
        .or_else(|| raw.strip_prefix("git@github.com:"))
        .or_else(|| raw.strip_prefix("ssh://git@github.com/"))?;
    let parts: Vec<&str> = stripped.trim_end_matches(".git").trim_matches('/').split('/').collect();
    (parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty())
        .then(|| format!("{}/{}", parts[0], parts[1]))
}

pub fn slugify_team_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

pub fn suggest_team_name_from_email(email: &str) -> String {
    let Some((_, raw_domain)) = email.trim().split_once('@') else { return String::new() };
    let domain = raw_domain.trim().to_ascii_lowercase();
    if domain.is_empty() || biome_core::is_personal_email_domain(&domain) {
        return String::new();
    }
    let primary = domain.split('.').next().unwrap_or("");
    primary
        .split(['-', '_'])
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|c| format!("{}{}", c.to_ascii_uppercase(), chars.as_str()))
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedAgent {
    pub harness: String,
    pub label: String,
    pub detected: bool,
    pub reason: String,
    pub selected: bool,
}

pub fn default_cloud_server_url() -> String {
    std::env::var("BIOME_CLOUD_URL")
        .ok()
        .map(|s| normalize_user_server_input(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_SERVER_URL.to_string())
}

fn default_local_port() -> u16 {
    DEFAULT_LOCAL_PORT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupOptions {
    pub server_url: Option<String>,
    #[serde(default)] pub local_mode: bool,
    #[serde(default)] pub custom: bool,
    #[serde(default = "default_local_port")] pub local_port: u16,
    #[serde(default)] pub local_data_dir: Option<PathBuf>,
    pub token: Option<String>,
    pub dev_email: Option<String>,
    pub team_slug: Option<String>,
    pub team_name: Option<String>,
    #[serde(default)] pub invite_code: Option<String>,
    #[serde(default)] pub model_provider: Option<String>,
    #[serde(default)] pub model_api_key: Option<String>,
    #[serde(default)] pub model_provider_keys: Vec<(String, String)>,
    #[serde(default)] pub coordinator_model: Option<String>,
    #[serde(default)] pub scribe_model: Option<String>,
    #[serde(default)] pub embedding_model: Option<String>,
    #[serde(default)] pub auto_join_domain: Option<String>,
    pub install_github_provider: bool,
    pub install_gitlab_provider: bool,
    pub install_slack_provider: bool,
    #[serde(default)] pub github_repo: Option<String>,
    #[serde(default)] pub slack_signing_secret: Option<String>,
    pub plugins: Vec<String>,
    pub preferred_harness: Option<String>,
    #[serde(default)] pub worker_model: Option<String>,
    #[serde(default)] pub notify_channel: Option<String>,
    #[serde(default)] pub notify_url: Option<String>,
    pub plugin_root_override: Option<PathBuf>,
    pub config_path_override: Option<PathBuf>,
    pub home_override: Option<PathBuf>,
    #[serde(default)] pub start_daemon: bool,
    #[serde(default)] pub with_router: bool,
    pub non_interactive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupResult {
    pub server_url: String,
    #[serde(default)] pub local_mode: bool,
    #[serde(default)] pub local_data_dir: Option<PathBuf>,
    #[serde(default)] pub local_server_pid: Option<u32>,
    #[serde(default)] pub local_router_url: Option<String>,
    #[serde(default)] pub local_router_running: bool,
    #[serde(default)] pub daemon_pid: Option<u32>,
    #[serde(default)] pub daemon_running: bool,
    pub user_email: String,
    pub team: Team,
    pub team_created: bool,
    pub team_role: String,
    pub connected_teams: Vec<Uuid>,
    pub preferred_harness: Option<String>,
    #[serde(default)] pub worker_model: Option<String>,
    pub installed_providers: Vec<String>,
    pub installed_plugins: Vec<InstalledPluginInfo>,
    #[serde(default)] pub model_provider_configured: Option<String>,
    #[serde(default)] pub connected_github_repo: Option<String>,
    #[serde(default)] pub slack_manifest_url: Option<String>,
    #[serde(default)] pub notify_configured: Option<String>,
    #[serde(default)] pub notify_subscribe_url: Option<String>,
    pub config_saved_to: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPluginInfo {
    pub harness: String,
    pub path: PathBuf,
}

pub fn detect_installed_agents(home_dir: &Path) -> Vec<DetectedAgent> {
    let entries: &[(&str, &str, &str, &[&str])] = &[
        ("claude-code", "Claude Code", "claude", &[".claude"]),
        ("codex", "Codex CLI", "codex", &[".codex"]),
        ("antigravity", "Antigravity", "agy", &[".gemini"]),
        ("pi", "Pi Coding Agent", "pi", &[".pi"]),
        ("opencode", "OpenCode", "opencode", &[".config/opencode", ".local/share/opencode"]),
    ];
    entries
        .iter()
        .map(|(harness, label, bin, rel_dirs)| {
            let bin_found = binary_in_path(bin);
            let dir_found = rel_dirs.iter().map(|r| home_dir.join(r)).find(|p| p.exists());
            let detected = bin_found || dir_found.is_some();
            let reason = if bin_found {
                format!("found `{}` in PATH", bin)
            } else if let Some(p) = dir_found {
                format!("found {}", p.display())
            } else {
                "not detected locally".to_string()
            };
            DetectedAgent { harness: (*harness).to_string(), label: (*label).to_string(), detected, reason, selected: detected }
        })
        .collect()
}

fn binary_in_path(name: &str) -> bool {
    std::env::var("PATH")
        .ok()
        .is_some_and(|p| std::env::split_paths(&p).any(|dir| dir.join(name).is_file()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    ModeSelect,
    QuickStartGithub,
    ServerAndAuth,
    TeamChoice,
    AiModels,
    ModelRoles,
    Providers,
    ProviderConnect,
    Notifications,
    AgentPlugins,
    Confirm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelProviderConnection {
    Disconnected,
    EnvVar(String, String),
    Manual(String),
    OAuth(String),
    LocalDefault,
}

impl ModelProviderConnection {
    pub fn is_connected(&self) -> bool {
        !matches!(self, Self::Disconnected)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    UseExistingSession,
    GoogleBrowser,
    PasteToken,
    DevEmail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupMode {
    Local,
    CloudOrExisting,
    LocalCustom,
}

#[derive(Debug, Clone)]
pub struct WizardApp {
    pub step: WizardStep,
    pub mode: SetupMode,
    pub local_mode: bool,
    pub local_port: u16,
    pub local_data_dir: Option<PathBuf>,
    pub server_url: String,
    pub server_locked_from_flag: bool,
    pub google_oauth_enabled: bool,
    pub dev_auth_enabled: bool,
    pub existing_session_valid: bool,
    pub auth_method: AuthMethod,
    pub editing_server_url: bool,
    pub server_url_before_edit: Option<String>,
    pub auth_input: String,
    pub user_email: String,
    pub token: String,
    pub token_server_url: Option<String>,
    pub existing_teams: Vec<TeamWithRole>,
    pub selected_team_idx: usize,
    pub create_new_team: bool,
    pub new_team_slug: String,
    pub new_team_name: String,
    pub model_provider_cursor: usize,
    pub model_provider_connections: Vec<ModelProviderConnection>,
    pub editing_model_provider: Option<usize>,
    pub model_provider_key_input: String,
    pub model_role_cursor: usize,
    pub model_role_indices: [usize; 4],
    pub local_use_api_keys: bool,
    pub detected_cli_harnesses: Vec<&'static str>,
    pub selected_local_cli_harness: Option<String>,
    pub skipped_ai_models_step: bool,
    pub install_github_provider: bool,
    pub install_gitlab_provider: bool,
    pub install_slack_provider: bool,
    pub skipped_providers_step: bool,
    pub provider_cursor: usize,
    pub github_repo_input: String,
    pub quick_github_repos: Vec<(String, bool)>,
    pub quick_github_cursor: usize,
    pub quick_github_editing: bool,
    pub slack_signing_secret_input: String,
    pub connect_field: usize,
    pub skipped_provider_connect_step: bool,
    pub notify_cursor: usize,
    pub notify_editing_url: bool,
    pub notify_channel: Option<String>,
    pub notify_url_input: String,
    pub agents: Vec<DetectedAgent>,
    pub agent_cursor: usize,
    pub preferred_harness: Option<String>,
    pub worker_model_input: String,
    pub status_message: Option<String>,
    pub error_message: Option<String>,
    pub result: Option<SetupResult>,
    pub cancelled: bool,
}

impl WizardApp {
    pub fn new(server_url: String, token: String, user_email: String, agents: Vec<DetectedAgent>) -> Self {
        let preferred_harness = agents.iter().find(|a| a.detected).or_else(|| agents.first()).map(|a| a.harness.clone());
        let suggested_team_name = suggest_team_name_from_email(&user_email);
        let suggested_team_slug = slugify_team_name(&suggested_team_name);
        let editing_server_url = server_url.trim().is_empty();
        let nearby_repos = std::env::current_dir().ok().map(|d| detect_nearby_github_repos(&d)).unwrap_or_default();
        let detected_repo = nearby_repos.first().cloned().unwrap_or_default();
        let quick_github_repos: Vec<(String, bool)> = nearby_repos
            .into_iter()
            .enumerate()
            .map(|(idx, r)| (r, idx == 0))
            .collect();
        let quick_github_editing = quick_github_repos.is_empty();
        let providers = &biome_core::model_defaults_catalog().providers;
        let model_provider_connections: Vec<ModelProviderConnection> = providers
            .iter()
            .map(|p| {
                if p.requires_api_key {
                    if let Some((var, val)) = biome_core::detect_env_api_key_for_provider(&p.slug) {
                        return ModelProviderConnection::EnvVar(var.to_string(), val);
                    }
                }
                ModelProviderConnection::Disconnected
            })
            .collect();
        let detected_cli_harnesses = biome_server::models::detect_installed_cli_harnesses();
        let initial_model_cursor = if model_provider_connections.iter().any(ModelProviderConnection::is_connected) {
            providers.len()
        } else {
            0
        };
        let token_server_url = (!token.trim().is_empty() && !server_url.trim().is_empty())
            .then(|| normalize_server_url(&server_url));
        Self {
            step: WizardStep::ModeSelect, mode: SetupMode::Local, local_mode: false, local_port: DEFAULT_LOCAL_PORT,
            local_data_dir: None, server_url, server_locked_from_flag: false, google_oauth_enabled: true,
            dev_auth_enabled: false, existing_session_valid: false, auth_method: AuthMethod::GoogleBrowser,
            editing_server_url, server_url_before_edit: None, auth_input: String::new(), user_email, token,
            token_server_url, existing_teams: Vec::new(),
            selected_team_idx: 0, create_new_team: true, new_team_slug: suggested_team_slug,
            new_team_name: suggested_team_name, model_provider_cursor: initial_model_cursor,
            model_provider_connections, editing_model_provider: None, model_provider_key_input: String::new(),
            model_role_cursor: 0, model_role_indices: [0, 0, 0, 0],
            local_use_api_keys: false, detected_cli_harnesses, selected_local_cli_harness: None,
            skipped_ai_models_step: false, install_github_provider: true, install_gitlab_provider: false,
            install_slack_provider: false, skipped_providers_step: false, provider_cursor: 0,
            github_repo_input: detected_repo, quick_github_repos, quick_github_cursor: 0, quick_github_editing,
            slack_signing_secret_input: String::new(), connect_field: 0,
            skipped_provider_connect_step: false, notify_cursor: 0, notify_editing_url: false,
            notify_channel: None, notify_url_input: String::new(), agents, agent_cursor: 0, preferred_harness,
            worker_model_input: String::new(),
            status_message: None, error_message: None, result: None, cancelled: false,
        }
    }

    pub fn clear_session_token(&mut self) {
        self.token.clear();
        self.token_server_url = None;
        self.user_email.clear();
        self.existing_session_valid = false;
        self.existing_teams.clear();
        self.select_best_auth_method();
    }

    pub fn available_auth_methods(&self) -> Vec<AuthMethod> {
        let mut out = Vec::new();
        if self.existing_session_valid { out.push(AuthMethod::UseExistingSession); }
        if self.google_oauth_enabled { out.push(AuthMethod::GoogleBrowser); }
        out.push(AuthMethod::PasteToken);
        if self.dev_auth_enabled { out.push(AuthMethod::DevEmail); }
        out
    }

    pub fn select_best_auth_method(&mut self) {
        self.auth_method = if self.existing_session_valid {
            AuthMethod::UseExistingSession
        } else if self.google_oauth_enabled {
            AuthMethod::GoogleBrowser
        } else if self.dev_auth_enabled {
            AuthMethod::DevEmail
        } else {
            AuthMethod::PasteToken
        };
    }

    pub fn is_remote_server(&self) -> bool {
        !self.local_mode && !self.server_url.trim().is_empty() && !is_loopback_server(&self.server_url)
    }

    pub fn allows_existing_team_models(&self) -> bool {
        !self.local_mode && !self.create_new_team
    }

    pub fn is_local_subscription_view(&self) -> bool {
        self.local_mode && !self.local_use_api_keys
    }

    pub fn ordered_local_subscriptions(&self) -> Vec<(&'static str, &'static str, bool)> {
        let mut out = Vec::with_capacity(LOCAL_SUBSCRIPTION_HARNESSES.len());
        for &(bin, label) in LOCAL_SUBSCRIPTION_HARNESSES {
            if self.detected_cli_harnesses.contains(&bin) {
                out.push((bin, label, true));
            }
        }
        for &(bin, label) in LOCAL_SUBSCRIPTION_HARNESSES {
            if !self.detected_cli_harnesses.contains(&bin) {
                out.push((bin, label, false));
            }
        }
        out
    }

    fn set_cli_provider_connection(&mut self, conn: ModelProviderConnection) {
        if let Some(cli_idx) = biome_core::model_defaults_catalog().providers.iter().position(|p| p.slug == "cli") {
            if let Some(slot) = self.model_provider_connections.get_mut(cli_idx) {
                *slot = conn;
            }
        }
    }

    pub fn select_local_subscription(&mut self, bin: &str) {
        self.selected_local_cli_harness = Some(bin.to_string());
        let harness_slug = match bin {
            "agy" => "antigravity",
            "claude" => "claude-code",
            other => other,
        };
        self.preferred_harness = Some(harness_slug.to_string());
        for a in &mut self.agents {
            if a.harness == harness_slug {
                a.selected = true;
            }
        }
        self.set_cli_provider_connection(ModelProviderConnection::Manual(bin.to_string()));
    }

    pub fn clear_local_subscription(&mut self) {
        self.selected_local_cli_harness = None;
        self.set_cli_provider_connection(ModelProviderConnection::Disconnected);
    }

    pub fn apply_local_subscription_defaults(&mut self) {
        let providers = &biome_core::model_defaults_catalog().providers;
        let has_env_api_key = providers.iter().enumerate().any(|(i, p)| {
            p.requires_api_key && self.model_provider_connections.get(i).is_some_and(ModelProviderConnection::is_connected)
        });
        if has_env_api_key {
            self.local_use_api_keys = true;
            self.reset_ai_models_cursor();
            return;
        }
        self.local_use_api_keys = false;
        if self.detected_cli_harnesses.len() == 1 {
            let only = self.detected_cli_harnesses[0];
            self.select_local_subscription(only);
            self.model_provider_cursor = LOCAL_SUBSCRIPTION_HARNESSES.len() + 1;
        } else if self.detected_cli_harnesses.len() > 1 {
            self.clear_local_subscription();
            self.model_provider_cursor = 0;
        } else {
            self.clear_local_subscription();
            self.model_provider_cursor = LOCAL_SUBSCRIPTION_HARNESSES.len();
        }
    }

    pub fn apply_local_quick_start_defaults(&mut self) {
        self.install_github_provider = false;
        self.install_gitlab_provider = false;
        self.install_slack_provider = false;
        self.notify_channel = None;
        self.notify_url_input.clear();
        if self.skipped_ai_models_step {
            return;
        }
        let providers = &biome_core::model_defaults_catalog().providers;
        let has_env_api_key = providers.iter().enumerate().any(|(i, p)| {
            p.requires_api_key && self.model_provider_connections.get(i).is_some_and(ModelProviderConnection::is_connected)
        });
        if has_env_api_key {
            self.local_use_api_keys = true;
            return;
        }
        self.local_use_api_keys = false;
        if let Some(best) = self.preferred_cli_harness_for_quick_start() {
            self.select_local_subscription(best);
            self.model_role_indices = [0, 0, 0, 0];
        } else {
            self.clear_local_subscription();
            self.skipped_ai_models_step = true;
        }
    }

    fn preferred_cli_harness_for_quick_start(&self) -> Option<&'static str> {
        if let Some(ref pref) = self.preferred_harness {
            let pref_bin = match pref.as_str() {
                "antigravity" => "agy",
                "claude-code" => "claude",
                other => other,
            };
            if let Some(&found) = self.detected_cli_harnesses.iter().find(|&&b| b == pref_bin) {
                return Some(found);
            }
        }
        self.detected_cli_harnesses.first().copied()
    }

    pub fn detected_summary_line(&self) -> Option<String> {
        let mut parts = Vec::new();
        let detected_agents: Vec<&str> = self.agents.iter().filter(|a| a.detected).map(|a| a.label.as_str()).collect();
        if !detected_agents.is_empty() {
            parts.push(format!("Agents: {}", detected_agents.join(", ")));
        }
        let providers = &biome_core::model_defaults_catalog().providers;
        let env_var = providers.iter().enumerate().find_map(|(i, p)| {
            if !p.requires_api_key { return None; }
            match self.model_provider_connections.get(i) {
                Some(ModelProviderConnection::EnvVar(var, _)) => Some(format!("${}", var)),
                _ => None,
            }
        });
        if let Some(var) = env_var {
            parts.push(format!("AI: {}", var));
        } else if let Some(bin) = self.preferred_cli_harness_for_quick_start() {
            parts.push(format!("AI: {} (local CLI)", bin));
        }
        (!parts.is_empty()).then(|| format!("Detected · {}", parts.join(" · ")))
    }

    pub fn visible_model_provider_indices(&self) -> Vec<usize> {
        let remote = self.is_remote_server();
        let hide_cli = self.local_mode && self.local_use_api_keys;
        biome_core::model_defaults_catalog()
            .providers
            .iter()
            .enumerate()
            .filter(|(_, p)| (!remote || p.requires_api_key) && (!hide_cli || p.slug != "cli"))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn selected_visible_model_provider_index(&self) -> Option<usize> {
        self.visible_model_provider_indices().get(self.model_provider_cursor).copied()
    }

    pub fn reset_ai_models_cursor(&mut self) {
        let visible = self.visible_model_provider_indices();
        let any_connected = visible
            .iter()
            .any(|i| self.model_provider_connections.get(*i).is_some_and(ModelProviderConnection::is_connected));
        self.model_provider_cursor = if any_connected || self.allows_existing_team_models() {
            visible.len()
        } else {
            0
        };
    }

    pub fn connected_model_provider_slugs(&self) -> Vec<&'static str> {
        let providers = &biome_core::model_defaults_catalog().providers;
        self.visible_model_provider_indices()
            .into_iter()
            .filter(|i| self.model_provider_connections.get(*i).is_some_and(ModelProviderConnection::is_connected))
            .filter_map(|i| providers.get(i).map(|p| p.slug.as_str()))
            .collect()
    }

    pub fn validate_ai_models_continue(&self) -> std::result::Result<Vec<&'static str>, String> {
        let providers = &biome_core::model_defaults_catalog().providers;
        let labels: Vec<&'static str> = self
            .visible_model_provider_indices()
            .into_iter()
            .filter(|i| self.model_provider_connections.get(*i).is_some_and(ModelProviderConnection::is_connected))
            .filter_map(|i| providers.get(i).map(|p| p.label.as_str()))
            .collect();
        if labels.is_empty() {
            if self.allows_existing_team_models() {
                Ok(Vec::new())
            } else if self.is_remote_server() {
                Err("Connect at least one model provider to continue.".to_string())
            } else {
                Err("Connect at least one model provider (API key or Local Ollama) to continue.".to_string())
            }
        } else {
            Ok(labels)
        }
    }

    pub fn start_editing_model_provider(&mut self, idx: usize) {
        let Some(prov) = biome_core::model_defaults_catalog().providers.get(idx) else { return };
        self.editing_model_provider = Some(idx);
        self.model_provider_key_input.clear();
        if !prov.requires_api_key {
            if let Some(ModelProviderConnection::Manual(url)) = self.model_provider_connections.get(idx) {
                self.model_provider_key_input = url.clone();
            }
        }
    }

    pub fn cancel_editing_model_provider(&mut self) {
        self.editing_model_provider = None;
        self.model_provider_key_input.clear();
    }

    pub fn commit_editing_model_provider(&mut self) -> std::result::Result<(), String> {
        let Some(idx) = self.editing_model_provider else { return Ok(()) };
        let providers = &biome_core::model_defaults_catalog().providers;
        let Some(prov) = providers.get(idx) else {
            self.cancel_editing_model_provider();
            return Ok(());
        };
        let trimmed = self.model_provider_key_input.trim().to_string();
        if prov.requires_api_key {
            if trimmed.is_empty() {
                if self.model_provider_connections.get(idx).is_some_and(ModelProviderConnection::is_connected) {
                    self.cancel_editing_model_provider();
                    return Ok(());
                }
                return Err(format!("Enter {} (or press Esc to cancel)", prov.secret_name));
            }
            if let Some(slot) = self.model_provider_connections.get_mut(idx) {
                *slot = ModelProviderConnection::Manual(trimmed);
            }
        } else if prov.slug == "cli" {
            if !trimmed.is_empty()
                && !trimmed.eq_ignore_ascii_case("auto")
                && biome_server::models::normalize_cli_harness_binary(&trimmed).is_none()
            {
                return Err(format!(
                    "Unsupported CLI harness `{}` (expected auto or one of: {})",
                    trimmed,
                    biome_server::models::SUPPORTED_CLI_MODEL_HARNESSES.join(", ")
                ));
            }
            if let Some(slot) = self.model_provider_connections.get_mut(idx) {
                *slot = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    ModelProviderConnection::LocalDefault
                } else {
                    ModelProviderConnection::Manual(trimmed)
                };
            }
        } else if let Some(slot) = self.model_provider_connections.get_mut(idx) {
            *slot = if trimmed.is_empty() { ModelProviderConnection::LocalDefault } else { ModelProviderConnection::Manual(trimmed) };
        }
        self.editing_model_provider = None;
        self.model_provider_key_input.clear();
        self.model_provider_cursor = self.visible_model_provider_indices().len();
        Ok(())
    }

    pub fn disconnect_model_provider(&mut self, idx: usize) {
        if let Some(slot) = self.model_provider_connections.get_mut(idx) {
            *slot = ModelProviderConnection::Disconnected;
        }
    }

    pub fn toggle_model_provider_space(&mut self, idx: usize) {
        let Some(prov) = biome_core::model_defaults_catalog().providers.get(idx) else { return };
        if self.model_provider_connections.get(idx).is_some_and(ModelProviderConnection::is_connected) {
            self.disconnect_model_provider(idx);
        } else if !prov.requires_api_key {
            if let Some(slot) = self.model_provider_connections.get_mut(idx) {
                *slot = ModelProviderConnection::LocalDefault;
            }
        } else if let Some((var, val)) = biome_core::detect_env_api_key_for_provider(&prov.slug) {
            if let Some(slot) = self.model_provider_connections.get_mut(idx) {
                *slot = ModelProviderConnection::EnvVar(var.to_string(), val);
            }
        } else {
            self.start_editing_model_provider(idx);
        }
    }

    pub fn active_cli_harness(&self) -> Option<String> {
        if let Some(ref h) = self.selected_local_cli_harness {
            if let Some(norm) = biome_server::models::normalize_cli_harness_binary(h) {
                return Some(norm.to_string());
            }
        }
        if let Some(cli_idx) = biome_core::model_defaults_catalog().providers.iter().position(|p| p.slug == "cli") {
            match self.model_provider_connections.get(cli_idx) {
                Some(ModelProviderConnection::Manual(v)) => {
                    if let Some(norm) = biome_server::models::normalize_cli_harness_binary(v) {
                        return Some(norm.to_string());
                    }
                    return self.detected_cli_harnesses.first().map(|s| (*s).to_string());
                }
                Some(ModelProviderConnection::LocalDefault) => {
                    return self.detected_cli_harnesses.first().map(|s| (*s).to_string());
                }
                _ => {}
            }
        }
        None
    }

    pub fn default_model_preview_for_role(&self, role: &str) -> String {
        let connected = self.connected_model_provider_slugs();
        let has = |slug: &str| connected.iter().any(|p| p.eq_ignore_ascii_case(slug));
        let cat = biome_core::model_defaults_catalog();
        let fallback = match role {
            "coordinator" => cat.defaults.coordinator.model.as_str(),
            "scribe" => cat.defaults.scribe.model.as_str(),
            "worker" => cat.defaults.worker.as_ref().map(|w| w.model.as_str()).unwrap_or("gemini-4-neon-high"),
            "embedding" => cat.defaults.embedding.model.as_str(),
            _ => "default",
        };
        if self.local_mode && role == "coordinator" {
            return "biome-router-gemma4-e2b, local".to_string();
        }
        if has("anthropic") && has("gemini") {
            return fallback.to_string();
        }
        if role == "embedding" && connected.len() == 1 && has("cli") {
            return "bge-small-en-v1.5 (built-in)".to_string();
        }
        let primary = ["gemini", "openai", "anthropic", "openrouter", "bedrock", "vertex", "cli", "ollama", "local"]
            .into_iter()
            .find(|p| has(p));
        if primary == Some("cli") {
            let harness = self.active_cli_harness().unwrap_or_else(|| "auto".to_string());
            if let Some(first) = cli_harness_models_for_role(&harness, role).first() {
                return (*first).to_string();
            }
        }
        primary
            .and_then(|p| biome_core::default_model_for_role(p, role))
            .unwrap_or(fallback)
            .to_string()
    }

    pub fn visible_model_role_indices(&self) -> Vec<usize> {
        if self.local_mode {
            vec![0, 1, 2]
        } else {
            vec![0, 1, 2, 3]
        }
    }

    pub fn role_model_options(&self, role: &str) -> Vec<(String, String)> {
        let mut opts = vec![("default".to_string(), format!("default ({})", self.default_model_preview_for_role(role)))];
        let mut seen = HashSet::new();
        if self.local_mode && role == "coordinator" {
            let local_val = format!("local/{}", crate::router::DEFAULT_ROUTER_MODEL_ID);
            if seen.insert(local_val.clone()) {
                opts.push((local_val, "biome-router-gemma4-e2b (local zero-token)".to_string()));
            }
        }
        let connected = self.connected_model_provider_slugs();
        let all = &biome_core::model_defaults_catalog().providers;
        let active: Vec<&biome_core::ProviderModelDefaults> = if connected.is_empty() {
            all.iter().collect()
        } else {
            all.iter().filter(|p| connected.iter().any(|c| c.eq_ignore_ascii_case(&p.slug))).collect()
        };
        for prov in active {
            if prov.slug == "cli" {
                let harness = self.active_cli_harness().unwrap_or_else(|| "auto".to_string());
                for m in cli_harness_models_for_role(&harness, role) {
                    let value = format!("cli/{}:{}", harness, m);
                    if seen.insert(value.clone()) {
                        opts.push((value, (*m).to_string()));
                    }
                }
                continue;
            }
            for m in prov.available_models_for_role(role) {
                let value = match prov.slug.as_str() {
                    "openrouter" => format!("openrouter/{}", m),
                    "bedrock" => format!("bedrock/{}", m),
                    "vertex" => format!("vertex/{}", m),
                    "local" => format!("local/{}", m),
                    _ => m.to_string(),
                };
                if seen.insert(value.clone()) {
                    opts.push((value, m.to_string()));
                }
            }
        }
        opts
    }

    pub fn selected_role_model_value(&self, role_idx: usize) -> String {
        let r = role_idx.min(MODEL_ROLES.len() - 1);
        let opts = self.role_model_options(MODEL_ROLES[r]);
        let idx = self.model_role_indices[r].min(opts.len().saturating_sub(1));
        opts.get(idx).map(|(v, _)| v.clone()).unwrap_or_else(|| "default".to_string())
    }

    pub fn collect_model_provider_keys(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let providers = &biome_core::model_defaults_catalog().providers;
        for idx in self.visible_model_provider_indices() {
            let Some(prov) = providers.get(idx) else { continue };
            match self.model_provider_connections.get(idx) {
                Some(ModelProviderConnection::EnvVar(_, v)) if !v.trim().is_empty() => out.push((prov.slug.clone(), v.trim().to_string())),
                Some(ModelProviderConnection::Manual(v)) if !v.trim().is_empty() || !prov.requires_api_key => out.push((prov.slug.clone(), v.trim().to_string())),
                Some(ModelProviderConnection::OAuth(v)) if !v.trim().is_empty() => out.push((prov.slug.clone(), v.trim().to_string())),
                Some(ModelProviderConnection::LocalDefault) => out.push((prov.slug.clone(), String::new())),
                _ => {}
            }
        }
        out
    }

    pub fn render_step_snapshot(&self, _width: u16, _height: u16) -> Result<String> {
        let mut out = vec!["Biome Setup".to_string()];
        out.extend(render_prompt_lines(self).into_iter().map(|l| l.plain_text()));
        Ok(out.join("\n"))
    }
}

#[derive(Debug, Clone, Copy)]
enum PromptTone {
    Default, Bold, Dim, Cyan, CyanBold, YellowBold, Green, GreenBold, RedBold,
}

#[derive(Debug, Clone)]
struct PromptSpan {
    text: String,
    tone: PromptTone,
}

#[derive(Debug, Clone)]
struct PromptLine {
    spans: Vec<PromptSpan>,
}

impl PromptLine {
    fn new(spans: Vec<PromptSpan>) -> Self {
        Self { spans }
    }
    fn rail(mut spans: Vec<PromptSpan>) -> Self {
        spans.insert(0, span("│  ", PromptTone::Dim));
        Self { spans }
    }
    fn rail_text(text: impl Into<String>, tone: PromptTone) -> Self {
        Self::rail(vec![span(text, tone)])
    }
    fn rail_blank() -> Self {
        Self::new(vec![span("│", PromptTone::Dim)])
    }
    fn plain_text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
    fn visible_len(&self) -> usize {
        self.spans.iter().map(|s| s.text.chars().count()).sum()
    }
}

fn span(text: impl Into<String>, tone: PromptTone) -> PromptSpan {
    PromptSpan { text: text.into(), tone }
}

fn write_styled_span(out: &mut io::Stdout, sp: &PromptSpan) -> io::Result<()> {
    let (color, bold) = match sp.tone {
        PromptTone::Default => (None, false),
        PromptTone::Bold => (None, true),
        PromptTone::Dim => (Some(Color::DarkGrey), false),
        PromptTone::Cyan => (Some(Color::Cyan), false),
        PromptTone::CyanBold => (Some(Color::Cyan), true),
        PromptTone::YellowBold => (Some(Color::Yellow), true),
        PromptTone::Green => (Some(Color::Green), false),
        PromptTone::GreenBold => (Some(Color::Green), true),
        PromptTone::RedBold => (Some(Color::Red), true),
    };
    if let Some(c) = color { execute!(out, SetForegroundColor(c))?; }
    if bold { execute!(out, SetAttribute(Attribute::Bold))?; }
    write!(out, "{}", sp.text)?;
    if bold { execute!(out, SetAttribute(Attribute::Reset))?; }
    if color.is_some() { execute!(out, ResetColor)?; }
    Ok(())
}

fn write_styled_line(out: &mut io::Stdout, spans: &[PromptSpan]) -> io::Result<()> {
    for sp in spans { write_styled_span(out, sp)?; }
    write!(out, "\r\n")
}

struct InlineRenderer {
    prev_rows: usize,
}

impl InlineRenderer {
    fn new() -> Self {
        Self { prev_rows: 0 }
    }

    fn reset_cursor(&mut self, out: &mut io::Stdout) -> io::Result<()> {
        execute!(out, MoveToColumn(0))?;
        if self.prev_rows > 0 {
            execute!(out, MoveUp(self.prev_rows as u16))?;
        }
        execute!(out, Clear(ClearType::FromCursorDown))
    }

    fn clear_active(&mut self) -> io::Result<()> {
        let mut out = io::stdout();
        self.reset_cursor(&mut out)?;
        out.flush()?;
        self.prev_rows = 0;
        Ok(())
    }

    fn print_intro(&mut self) -> io::Result<()> {
        let mut out = io::stdout();
        write!(out, "\r\n")?;
        write_styled_line(&mut out, &[span("┌  ", PromptTone::Dim), span("Biome Setup", PromptTone::CyanBold)])?;
        write_styled_line(&mut out, &[span("│", PromptTone::Dim)])?;
        out.flush()
    }

    fn draw(&mut self, lines: &[PromptLine]) -> io::Result<()> {
        let mut out = io::stdout();
        self.reset_cursor(&mut out)?;
        let term_cols = crossterm::terminal::size().map(|(w, _)| (w as usize).max(20)).unwrap_or(100);
        let mut total_rows = 0usize;
        for line in lines {
            write_styled_line(&mut out, &line.spans)?;
            let vis = line.visible_len();
            total_rows += if vis == 0 { 1 } else { vis.div_ceil(term_cols) };
        }
        out.flush()?;
        self.prev_rows = total_rows;
        Ok(())
    }

    fn commit(&mut self, label: &str, value: &str) -> io::Result<()> {
        self.clear_active()?;
        let mut out = io::stdout();
        write_styled_line(&mut out, &[span("◇  ", PromptTone::Green), span(label, PromptTone::Bold)])?;
        write_styled_line(&mut out, &[span("│  ", PromptTone::Dim), span(value, PromptTone::Dim)])?;
        write_styled_line(&mut out, &[span("│", PromptTone::Dim)])?;
        out.flush()
    }

    fn print_status(&mut self, text: &str) -> io::Result<()> {
        self.clear_active()?;
        let mut out = io::stdout();
        write_styled_line(&mut out, &[span("│  ", PromptTone::Dim), span(text, PromptTone::Green)])?;
        write_styled_line(&mut out, &[span("│", PromptTone::Dim)])?;
        out.flush()
    }

    fn print_cancelled(&mut self) -> io::Result<()> {
        self.clear_active()?;
        let mut out = io::stdout();
        write_styled_line(&mut out, &[span("└  ", PromptTone::Dim), span("Setup cancelled.", PromptTone::Dim)])?;
        out.flush()
    }

    fn print_finish(&mut self, res: &SetupResult) -> io::Result<()> {
        self.clear_active()?;
        let mut out = io::stdout();
        let server_fact = if res.local_mode {
            match res.local_server_pid {
                Some(pid) => format!("Server:    running in background at {} (pid {})", res.server_url, pid),
                None => format!("Server:    running in background at {}", res.server_url),
            }
        } else {
            format!("Server:    {}", res.server_url)
        };
        let mut facts = vec![server_fact];
        if res.daemon_running {
            let daemon_fact = match res.daemon_pid {
                Some(pid) => format!("Daemon:    running in background (pid {})", pid),
                None => "Daemon:    running in background".to_string(),
            };
            facts.push(daemon_fact);
        }
        facts.push(format!("Workspace: {} ({}) [{}]", res.team.name, res.team.slug, res.team_role));
        if let Some(ref dir) = res.local_data_dir { facts.push(format!("Data dir:  {}", dir.display())); }
        if let Some(ref mp) = res.model_provider_configured { facts.push(format!("AI Models: {}", mp)); }
        if let Some(ref repo) = res.connected_github_repo { facts.push(format!("GitHub:    {}", repo)); }
        if let Some(ref n) = res.notify_configured {
            let line = match &res.notify_subscribe_url {
                Some(url) => format!("{} -> {}", n, url),
                None => n.clone(),
            };
            facts.push(format!("Notify:    {}", line));
        }
        if res.local_router_running {
            if let Some(ref rurl) = res.local_router_url {
                facts.push(format!("Router:    biome-router-gemma4-e2b at {} (zero-token local)", rurl));
            }
        }
        for p in &res.installed_plugins { facts.push(format!("Plugin:    {} -> {}", p.harness, p.path.display())); }
        facts.push(format!("Config:    {}", res.config_saved_to.display()));

        for fact in facts {
            write_styled_line(&mut out, &[span("│  ", PromptTone::Dim), span("✓ ", PromptTone::GreenBold), span(fact, PromptTone::Default)])?;
        }
        if let Some(ref url) = res.notify_subscribe_url {
            write_styled_line(&mut out, &[span("│  ", PromptTone::Dim), span("Phone App: ", PromptTone::Cyan), span(format!("Open {} or subscribe in the free ntfy app", url), PromptTone::Dim)])?;
        }
        if let Some(ref url) = res.slack_manifest_url {
            write_styled_line(&mut out, &[span("│  ", PromptTone::Dim), span("Slack App: ", PromptTone::Cyan), span(url.clone(), PromptTone::Dim)])?;
        }
        if res.local_mode && !res.local_router_running {
            write_styled_line(&mut out, &[
                span("│  ", PromptTone::Dim),
                span("Zero-Token Router: ", PromptTone::Cyan),
                span("Run `bio router pull && bio router start` for local Gemma 4 E2B routing & auto-recall.", PromptTone::Dim),
            ])?;
        }
        write_styled_line(&mut out, &[span("│", PromptTone::Dim)])?;
        let plugin_names: Vec<&str> = res
            .installed_plugins
            .iter()
            .map(|p| match p.harness.as_str() {
                "claude-code" => "Claude Code",
                "codex" => "Codex",
                "antigravity" => "Antigravity",
                "pi" => "Pi",
                "opencode" => "OpenCode",
                other => other,
            })
            .collect();
        let next_hint = if !plugin_names.is_empty() {
            let joined = plugin_names.join(", ");
            if res.local_mode {
                format!(
                    "Ready! Reload plugins in {}, then ask your agent to connect data providers such as GitHub / Slack / Linear or check Biome status. (`bio setup --custom` to tweak models/alerts.)",
                    joined
                )
            } else {
                format!(
                    "Ready! Reload plugins in {}, or run `bio team invite` to add teammates.",
                    joined
                )
            }
        } else if res.local_mode {
            "Local Biome is running. Install a plugin with `bio plugin install <harness>` or run `bio setup --custom`.".to_string()
        } else {
            let notify_cmd = if res.notify_configured.is_some() { "`bio notify test`" } else { "`bio notify phone`" };
            format!("Ready. Try {}, `bio team settings`, or `bio team invite` to add teammates.", notify_cmd)
        };
        write_styled_line(&mut out, &[span("└  ", PromptTone::Dim), span(next_hint, PromptTone::GreenBold)])?;
        write!(out, "\r\n")?;
        out.flush()
    }
}

fn step_heading(title: &str) -> PromptLine {
    PromptLine::new(vec![span("◆  ", PromptTone::CyanBold), span(title, PromptTone::Bold)])
}

fn field_tone(active: bool) -> PromptTone {
    if active { PromptTone::YellowBold } else { PromptTone::Cyan }
}

fn radio_line(selected: bool, label: impl Into<String>) -> PromptLine {
    PromptLine::rail(vec![
        span(if selected { "● " } else { "○ " }, if selected { PromptTone::CyanBold } else { PromptTone::Dim }),
        span(label, if selected { PromptTone::YellowBold } else { PromptTone::Default }),
    ])
}

fn mask_secret(val: &str) -> String {
    if val.is_empty() { String::new() } else { "*".repeat(val.len().min(28)) }
}

fn render_prompt_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = match app.step {
        WizardStep::ModeSelect => render_mode_lines(app),
        WizardStep::QuickStartGithub => render_quick_github_lines(app),
        WizardStep::ServerAndAuth => render_auth_lines(app),
        WizardStep::TeamChoice => render_team_lines(app),
        WizardStep::AiModels => render_ai_models_lines(app),
        WizardStep::ModelRoles => render_model_roles_lines(app),
        WizardStep::Providers => render_providers_lines(app),
        WizardStep::ProviderConnect => render_provider_connect_lines(app),
        WizardStep::Notifications => render_notifications_lines(app),
        WizardStep::AgentPlugins | WizardStep::Confirm => render_agents_lines(app),
    };
    lines.push(PromptLine::rail_blank());
    if let Some(ref err) = app.error_message {
        lines.push(PromptLine::new(vec![span("└  ", PromptTone::Dim), span(format!("Error: {}", err), PromptTone::RedBold)]));
    } else {
        let hint = match app.step {
            WizardStep::ModeSelect => "↑/↓ or 1/2/3 choose · Enter continue · Esc quit",
            WizardStep::QuickStartGithub if app.quick_github_editing => {
                "Type owner/repo (comma-separated, blank skips) · Enter continue · Esc skip"
            }
            WizardStep::QuickStartGithub => "Space toggle · y/Enter connect selected · e edit/add repos · n/Esc skip",
            WizardStep::ServerAndAuth if app.editing_server_url => "Type or paste server URL · Enter connect · Esc cancel",
            WizardStep::ServerAndAuth => match app.auth_method {
                AuthMethod::UseExistingSession | AuthMethod::GoogleBrowser => "↑/↓ choose · e change server · Enter continue · Esc back",
                AuthMethod::PasteToken => "Paste or type token · ↑/↓ switch method · Enter continue · Esc back",
                AuthMethod::DevEmail => "Type email · ↑/↓ switch method · Enter continue · Esc back",
            },
            WizardStep::TeamChoice => "↑/↓ select · Type team name · Enter continue · Esc back",
            WizardStep::AiModels if app.is_local_subscription_view() => {
                "↑/↓ move · Enter select/continue · Esc back"
            }
            WizardStep::AiModels => match app.editing_model_provider {
                Some(i) if biome_core::model_defaults_catalog().providers.get(i).map(|p| p.requires_api_key).unwrap_or(true) => {
                    "Type or paste API key · Enter connect · Esc cancel"
                }
                Some(_) => "Type URL or press Enter for default · Esc cancel",
                None if app
                    .selected_visible_model_provider_index()
                    .and_then(|i| biome_core::model_defaults_catalog().providers.get(i))
                    .is_some_and(|p| p.slug == "openrouter") =>
                {
                    "↑/↓ move · Enter sign in with OpenRouter · p paste API key · d disconnect · Esc back"
                }
                None => "↑/↓ move · Enter connect/continue · d disconnect · Esc back",
            },
            WizardStep::ModelRoles => "↑/↓ role · ←/→ switch model · Enter continue · Esc back",
            WizardStep::Providers => "↑/↓ move · Space toggle · Enter continue · Esc back",
            WizardStep::ProviderConnect => "Tab switch field · Type/paste (blank skips) · Enter continue · Esc back",
            WizardStep::Notifications if app.notify_editing_url => "Paste or type https:// webhook URL · Enter finish · Esc back",
            WizardStep::Notifications => "↑/↓ choose · Enter select & finish · Esc back",
            WizardStep::AgentPlugins | WizardStep::Confirm => {
                "↑/↓ move · Space toggle · p set preferred · Enter finish · Esc back"
            }
        };
        lines.push(PromptLine::new(vec![span("└  ", PromptTone::Dim), span(hint, PromptTone::Dim)]));
    }
    lines
}

fn render_mode_lines(app: &WizardApp) -> Vec<PromptLine> {
    let options: &[(SetupMode, &str, &str)] = &[
        (
            SetupMode::Local,
            "1. Quick start locally (server, daemon, plugins — ready in seconds)",
            "Starts a private Biome server & daemon, auto-configures AI, and installs detected agent plugins.",
        ),
        (
            SetupMode::CloudOrExisting,
            "2. Connect to a team or self-hosted server",
            "Team collaboration, Slack & GitHub webhooks, Coordinator routing, and shared workspaces.",
        ),
        (
            SetupMode::LocalCustom,
            "3. Custom setup (models, providers, notifications)",
            "Pick specific AI models, connect GitHub/Slack providers, or set up phone alerts.",
        ),
    ];
    let mut lines = vec![step_heading("How would you like to set up Biome?")];
    if let Some(summary) = app.detected_summary_line() {
        lines.push(PromptLine::rail_text(summary, PromptTone::Green));
        lines.push(PromptLine::rail_blank());
    }
    for (mode, title, desc) in options {
        lines.push(radio_line(app.mode == *mode, *title));
        lines.push(PromptLine::rail(vec![span("  ", PromptTone::Default), span(*desc, PromptTone::Dim)]));
    }
    lines
}

fn render_quick_github_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = vec![step_heading("Connect GitHub repos? (local polling via gh — no webhooks needed)")];
    if app.quick_github_editing {
        if app.quick_github_repos.is_empty() {
            lines.push(PromptLine::rail_text("No local git repos detected in this directory.", PromptTone::Dim));
        }
        let mut row = vec![
            span("GitHub repo(s): ", PromptTone::YellowBold),
            span(format!("{}_", app.github_repo_input), PromptTone::Default),
        ];
        if app.github_repo_input.trim().is_empty() {
            row.push(span("  (e.g. org/api, org/web — leave blank to skip)", PromptTone::Dim));
        }
        lines.push(PromptLine::rail(row));
        return lines;
    }
    if app.quick_github_repos.len() == 1 {
        let (repo, selected) = &app.quick_github_repos[0];
        lines.push(PromptLine::rail(vec![
            span("Detected repo: ", PromptTone::Dim),
            span(repo.clone(), PromptTone::GreenBold),
        ]));
        lines.push(PromptLine::rail_blank());
        lines.push(radio_line(*selected, format!("Yes — connect {}", repo)));
        lines.push(radio_line(!*selected, "No — skip for now"));
    } else {
        lines.push(PromptLine::rail_text("Detected nearby git repos (one provider polls all selected):", PromptTone::Dim));
        lines.push(PromptLine::rail_blank());
        for (i, (repo, selected)) in app.quick_github_repos.iter().enumerate() {
            lines.push(checkbox_line(*selected, i == app.quick_github_cursor, repo));
        }
    }
    lines
}

fn render_auth_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = vec![step_heading("1. Sign In")];
    if app.editing_server_url {
        let mut row = vec![span("Server URL: ", PromptTone::YellowBold), span(format!("{}_", app.server_url), PromptTone::Default)];
        if app.server_url.trim().is_empty() {
            row.push(span("  (e.g. https://biome.acme.com)", PromptTone::Dim));
        }
        lines.push(PromptLine::rail(row));
        lines.push(PromptLine::rail_text("Press Enter to connect and detect available sign-in methods.", PromptTone::Dim));
    } else {
        lines.push(PromptLine::rail(vec![
            span("Server: ", PromptTone::Cyan),
            span(app.server_url.clone(), PromptTone::Default),
            span("  (press 'e' to change)", PromptTone::Dim),
        ]));
        lines.push(PromptLine::rail_blank());
        for method in app.available_auth_methods() {
            let label = match method {
                AuthMethod::UseExistingSession => format!("Continue as {} (already signed in)", app.user_email),
                AuthMethod::GoogleBrowser => "Sign in with Google in your browser (Recommended)".to_string(),
                AuthMethod::PasteToken => "Paste an API token / Bearer token".to_string(),
                AuthMethod::DevEmail => "Dev email login (local/dev server)".to_string(),
            };
            lines.push(radio_line(app.auth_method == method, label));
        }
        lines.push(PromptLine::rail_blank());
        lines.push(match app.auth_method {
            AuthMethod::UseExistingSession => PromptLine::rail_text("Press Enter to continue with your saved Biome credentials.", PromptTone::Green),
            AuthMethod::GoogleBrowser => PromptLine::rail_text(
                "Press Enter to sign in with Google. Setup will continue automatically once you approve in your browser.",
                PromptTone::Green,
            ),
            AuthMethod::PasteToken => PromptLine::rail(vec![span("Token: ", PromptTone::YellowBold), span(format!("{}_", mask_secret(&app.auth_input)), PromptTone::Default)]),
            AuthMethod::DevEmail => PromptLine::rail(vec![span("Email: ", PromptTone::YellowBold), span(format!("{}_", app.auth_input), PromptTone::Default)]),
        });
    }
    lines
}

fn render_team_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = vec![step_heading("2. Select or Create Team")];
    for (i, t) in app.existing_teams.iter().enumerate() {
        lines.push(radio_line(
            !app.create_new_team && app.selected_team_idx == i,
            format!("{} [{}] (role: {})", t.team.name, t.team.slug, t.role.as_str()),
        ));
    }
    lines.push(radio_line(app.create_new_team, "+ Create a new team (makes you owner)"));
    lines.push(PromptLine::rail_blank());
    if app.create_new_team {
        let slug = slugify_team_name(&app.new_team_name);
        let hint = if slug.is_empty() { "  (type your organization or team name)".to_string() } else { format!("  (slug: {})", slug) };
        lines.push(PromptLine::rail(vec![
            span("Team Name: ", PromptTone::YellowBold),
            span(format!("{}_", app.new_team_name), PromptTone::Default),
            span(hint, PromptTone::Dim),
        ]));
    } else {
        lines.push(PromptLine::rail_text("Using selected existing team. Press Enter to continue.", PromptTone::Dim));
    }
    lines
}

fn render_local_subscription_lines(app: &WizardApp) -> Vec<PromptLine> {
    let subs = app.ordered_local_subscriptions();
    let detected_count = app.detected_cli_harnesses.len();
    let subtitle = if detected_count == 1 {
        "Auto-selected your installed CLI subscription:"
    } else if detected_count > 1 {
        "Multiple CLI subscriptions detected — choose which one Biome should use:"
    } else {
        "No CLI subscription detected on PATH — select one below or use an API key:"
    };
    let mut lines = vec![
        step_heading("Choose Your Subscription"),
        PromptLine::rail_text(subtitle, PromptTone::Dim),
        PromptLine::rail_blank(),
    ];
    for (row_idx, (bin, label, detected)) in subs.iter().enumerate() {
        let active = app.model_provider_cursor == row_idx;
        let selected = app.selected_local_cli_harness.as_deref() == Some(*bin);
        let label_tone = if active { PromptTone::YellowBold } else if selected { PromptTone::Green } else { PromptTone::Default };
        let mut row = vec![
            span(if active { "▸ " } else { "  " }, if active { PromptTone::CyanBold } else { PromptTone::Dim }),
            span(if selected { "✓ " } else { "○ " }, if selected { PromptTone::GreenBold } else { PromptTone::Dim }),
            span(*label, label_tone),
        ];
        if *detected {
            let note = if selected { "  (detected — uses your subscription)" } else { "  (detected)" };
            row.push(span(note, if selected { PromptTone::Green } else { PromptTone::Dim }));
        } else {
            row.push(span("  (not found on PATH)", PromptTone::Dim));
        }
        lines.push(PromptLine::rail(row));
    }

    lines.push(PromptLine::rail_blank());
    let api_row_idx = subs.len();
    let api_focused = app.model_provider_cursor == api_row_idx;
    lines.push(PromptLine::rail(vec![
        span(if api_focused { "▸ " } else { "  " }, if api_focused { PromptTone::CyanBold } else { PromptTone::Dim }),
        span("→ Use an API key / OpenRouter / Ollama instead", if api_focused { PromptTone::YellowBold } else { PromptTone::Cyan }),
    ]));

    let cont_row_idx = subs.len() + 1;
    let cont_focused = app.model_provider_cursor == cont_row_idx;
    let cont_label = match &app.selected_local_cli_harness {
        Some(bin) => format!("→ Continue (using {})", bin),
        None => "→ Continue (choose a subscription above first)".to_string(),
    };
    let cont_tone = if cont_focused {
        PromptTone::YellowBold
    } else if app.selected_local_cli_harness.is_some() {
        PromptTone::Green
    } else {
        PromptTone::Dim
    };
    lines.push(PromptLine::rail(vec![
        span(if cont_focused { "▸ " } else { "  " }, if cont_focused { PromptTone::CyanBold } else { PromptTone::Dim }),
        span(cont_label, cont_tone),
    ]));
    lines
}

fn render_ai_models_lines(app: &WizardApp) -> Vec<PromptLine> {
    if app.is_local_subscription_view() {
        return render_local_subscription_lines(app);
    }
    let subtitle = if app.allows_existing_team_models() {
        "Connect a provider to configure this team's models, or continue with its current settings:"
    } else {
        "Connect at least one model provider for Coordinator, Scribe & Search (press Enter on a provider):"
    };
    let mut lines = vec![
        step_heading("Connect Model Providers"),
        PromptLine::rail_text(subtitle, PromptTone::Dim),
        PromptLine::rail_blank(),
    ];
    let providers = &biome_core::model_defaults_catalog().providers;
    let visible = app.visible_model_provider_indices();
    let connected_count = visible
        .iter()
        .filter(|i| app.model_provider_connections.get(**i).is_some_and(ModelProviderConnection::is_connected))
        .count();

    for (row_idx, &idx) in visible.iter().enumerate() {
        let Some(prov) = providers.get(idx) else { continue };
        let editing = app.editing_model_provider == Some(idx);
        let active = editing || (app.editing_model_provider.is_none() && app.model_provider_cursor == row_idx);
        let conn = app.model_provider_connections.get(idx).unwrap_or(&ModelProviderConnection::Disconnected);
        let label_tone = if active { PromptTone::YellowBold } else if conn.is_connected() { PromptTone::Green } else { PromptTone::Default };
        let mut row = vec![
            span(if active { "▸ " } else { "  " }, if active { PromptTone::CyanBold } else { PromptTone::Dim }),
            span(if conn.is_connected() { "✓ " } else { "○ " }, if conn.is_connected() { PromptTone::GreenBold } else { PromptTone::Dim }),
            span(prov.label.clone(), label_tone),
        ];
        match conn {
            ModelProviderConnection::EnvVar(var, _) => row.push(span(format!("  (connected via ${})", var), PromptTone::Green)),
            ModelProviderConnection::OAuth(_) => row.push(span("  (signed in via browser)", PromptTone::Green)),
            ModelProviderConnection::Manual(_) if prov.requires_api_key => row.push(span("  (API key set)", PromptTone::Green)),
            ModelProviderConnection::Manual(val) if prov.slug == "cli" => row.push(span(format!("  (harness: {})", val), PromptTone::Green)),
            ModelProviderConnection::Manual(val) => row.push(span(format!("  ({})", val), PromptTone::Green)),
            ModelProviderConnection::LocalDefault if prov.slug == "cli" => {
                let detected = &app.detected_cli_harnesses;
                let label = if detected.is_empty() { "auto".to_string() } else { format!("auto: {}", detected.join(", ")) };
                row.push(span(format!("  ({})", label), PromptTone::Green));
            }
            ModelProviderConnection::LocalDefault => {
                row.push(span(format!("  ({})", prov.default_base_url.as_deref().unwrap_or("http://127.0.0.1:11434/v1")), PromptTone::Green));
            }
            ModelProviderConnection::Disconnected if prov.slug == "openrouter" => {
                row.push(span("  (Enter: sign in in browser · p: paste key)", PromptTone::Dim));
            }
            ModelProviderConnection::Disconnected if prov.slug == "bedrock" => {
                row.push(span("  (AWS Bedrock API key · AWS_REGION)", PromptTone::Dim));
            }
            ModelProviderConnection::Disconnected if prov.slug == "vertex" => {
                row.push(span("  (Vertex AI API key or GCP token)", PromptTone::Dim));
            }
            ModelProviderConnection::Disconnected if prov.slug == "cli" => {
                let detected = &app.detected_cli_harnesses;
                let hint = if detected.is_empty() {
                    "  (claude, codex, gemini, pi, opencode, agy)".to_string()
                } else {
                    format!("  (detected: {} — no API key needed)", detected.join(", "))
                };
                row.push(span(hint, PromptTone::Dim));
            }
            ModelProviderConnection::Disconnected if !prov.requires_api_key => row.push(span("  (no API key needed)", PromptTone::Dim)),
            ModelProviderConnection::Disconnected => {}
        }
        lines.push(PromptLine::rail(row));

        if editing {
            let (label, display_val, hint) = if prov.requires_api_key {
                let hint = (app.model_provider_key_input.is_empty() && conn.is_connected())
                    .then(|| "  (paste new key, or Enter to keep existing)".to_string());
                (format!("{}: ", prov.secret_name), mask_secret(&app.model_provider_key_input), hint)
            } else if prov.slug == "cli" {
                let def = app.detected_cli_harnesses.first().copied().unwrap_or("auto");
                let hint = app.model_provider_key_input.is_empty().then(|| {
                    format!("  (Enter for `{}` — or type agy/claude/codex/gemini/pi/opencode)", def)
                });
                ("CLI Harness: ".to_string(), app.model_provider_key_input.clone(), hint)
            } else {
                let def = prov.default_base_url.as_deref().unwrap_or("http://127.0.0.1:11434/v1");
                let hint = app.model_provider_key_input.is_empty().then(|| format!("  (Enter for default: {})", def));
                ("Endpoint URL: ".to_string(), app.model_provider_key_input.clone(), hint)
            };
            let mut input_row = vec![
                span("    ", PromptTone::Default),
                span(label, PromptTone::CyanBold),
                span(format!("{}_", display_val), PromptTone::Default),
            ];
            if let Some(h) = hint { input_row.push(span(h, PromptTone::Dim)); }
            lines.push(PromptLine::rail(input_row));
        }
    }

    lines.push(PromptLine::rail_blank());
    let focused = app.editing_model_provider.is_none() && app.model_provider_cursor == visible.len();
    let action_label = if connected_count > 0 {
        format!("→ Continue to Models ({} connected)", connected_count)
    } else if app.allows_existing_team_models() {
        "→ Continue with team's current settings".to_string()
    } else {
        "→ Continue to Models (connect at least one provider first)".to_string()
    };
    let action_tone = if focused { PromptTone::YellowBold } else if connected_count > 0 || app.allows_existing_team_models() { PromptTone::Cyan } else { PromptTone::Dim };
    lines.push(PromptLine::rail(vec![
        span(if focused { "▸ " } else { "  " }, if focused { PromptTone::CyanBold } else { PromptTone::Dim }),
        span(action_label, action_tone),
    ]));
    lines
}

fn render_model_roles_lines(app: &WizardApp) -> Vec<PromptLine> {
    const LABELS: [&str; 4] = ["Coordinator:", "Scribe:     ", "Worker:     ", "Embeddings: "];
    let subtitle = match app.active_cli_harness() {
        Some(h) if app.connected_model_provider_slugs().iter().any(|p| *p == "cli") => {
            format!("Pick models per role (routed via {}) (←/→ switch · ↑/↓ move):", h)
        }
        _ => "Pick models per role from your connected providers (←/→ switch · ↑/↓ move):".to_string(),
    };
    let mut lines = vec![
        step_heading("Models"),
        PromptLine::rail_text(subtitle, PromptTone::Dim),
        PromptLine::rail_blank(),
    ];
    let visible = app.visible_model_role_indices();
    for (row_idx, &idx) in visible.iter().enumerate() {
        let role = MODEL_ROLES[idx];
        let focused = app.model_role_cursor == row_idx;
        let opts = app.role_model_options(role);
        let display = opts.get(app.model_role_indices[idx].min(opts.len().saturating_sub(1))).map(|(_, d)| d.as_str()).unwrap_or("default");
        let val = if focused && opts.len() > 1 { format!("◀  {}  ▶", display) } else { format!("   {}", display) };
        lines.push(PromptLine::rail(vec![
            span(if focused { "● " } else { "○ " }, if focused { PromptTone::CyanBold } else { PromptTone::Dim }),
            span(format!("{} ", LABELS[idx]), if focused { PromptTone::Bold } else { PromptTone::Dim }),
            span(val, if focused { PromptTone::YellowBold } else { PromptTone::Default }),
        ]));
    }
    lines
}

const NOTIFY_SETUP_CHOICES: &[(&str, &str)] = &[
    ("ntfy", "Phone push (ntfy.sh — free, zero account)"),
    ("slack", "Slack webhook"),
    ("discord", "Discord webhook"),
    ("webhook", "Custom webhook URL"),
    ("skip", "Skip for now (configure later with `bio notify`)"),
];

fn render_notifications_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = vec![
        step_heading("Notifications"),
        PromptLine::rail_text("Get alerted when background workers finish, fail, or a trigger fires:", PromptTone::Dim),
        PromptLine::rail_blank(),
    ];
    if app.notify_editing_url {
        let label = match app.notify_channel.as_deref() {
            Some("slack") => "Slack Webhook URL: ",
            Some("discord") => "Discord Webhook URL: ",
            _ => "Webhook URL: ",
        };
        let placeholder = match app.notify_channel.as_deref() {
            Some("slack") => "  (e.g. https://hooks.slack.com/services/...)",
            Some("discord") => "  (e.g. https://discord.com/api/webhooks/...)",
            _ => "  (https://...)",
        };
        lines.push(PromptLine::rail(vec![
            span(label, PromptTone::YellowBold),
            span(format!("{}_", mask_secret(&app.notify_url_input)), PromptTone::Default),
            span(if app.notify_url_input.is_empty() { placeholder } else { "" }, PromptTone::Dim),
        ]));
        return lines;
    }
    for (idx, (_, label)) in NOTIFY_SETUP_CHOICES.iter().enumerate() {
        let focused = app.notify_cursor == idx;
        lines.push(PromptLine::rail(vec![
            span(if focused { "▸ " } else { "  " }, if focused { PromptTone::CyanBold } else { PromptTone::Dim }),
            span(if focused { "● " } else { "○ " }, if focused { PromptTone::CyanBold } else { PromptTone::Dim }),
            span(*label, if focused { PromptTone::YellowBold } else { PromptTone::Default }),
        ]));
    }
    lines
}

fn checkbox_line(checked: bool, focused: bool, label: &str) -> PromptLine {
    let tone = if focused { PromptTone::YellowBold } else if checked { PromptTone::Green } else { PromptTone::Default };
    PromptLine::rail(vec![span(format!("{} {}", if checked { "[x]" } else { "[ ]" }, label), tone)])
}

fn render_providers_lines(app: &WizardApp) -> Vec<PromptLine> {
    vec![
        step_heading("4. Default Event Stream Providers"),
        checkbox_line(app.install_github_provider, app.provider_cursor == 0, "GitHub (PR & push webhooks)"),
        checkbox_line(app.install_gitlab_provider, app.provider_cursor == 1, "GitLab (MR & pipeline webhooks)"),
        checkbox_line(app.install_slack_provider, app.provider_cursor == 2, "Slack (Events API channel messages & mentions)"),
    ]
}

fn render_provider_connect_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = vec![
        step_heading("4b. Connect Providers (Optional)"),
        PromptLine::rail_text("Connect selected providers now (or leave blank to configure later):", PromptTone::Dim),
    ];
    if app.install_github_provider {
        let active = app.connect_field == 0;
        let val = if active { format!("{}_", app.github_repo_input) } else { app.github_repo_input.clone() };
        let mut row = vec![span("GitHub Repo:          ", field_tone(active)), span(val, PromptTone::Default)];
        if app.github_repo_input.trim().is_empty() {
            row.push(span("  (e.g. owner/repo — auto-registers webhook via `gh`)", PromptTone::Dim));
        }
        lines.push(PromptLine::rail(row));
    }
    if app.install_slack_provider {
        let active = !app.install_github_provider || app.connect_field == 1;
        let masked = mask_secret(&app.slack_signing_secret_input);
        let preview = format!("{}/api/v1/ingest/webhook/<team_id>/slack", app.server_url.trim_end_matches('/'));
        lines.push(PromptLine::rail_text(
            "1-Click Slack App Manifest (full URL printed after setup or via `bio provider manifest slack`):",
            PromptTone::Cyan,
        ));
        lines.push(PromptLine::rail_text(format!("  Webhook endpoint: {}", preview), PromptTone::Dim));
        let mut row = vec![
            span("Slack Signing Secret: ", field_tone(active)),
            span(if active { format!("{}_", masked) } else { masked }, PromptTone::Default),
        ];
        if app.slack_signing_secret_input.is_empty() {
            row.push(span("  (optional — paste from Slack Basic Information)", PromptTone::Dim));
        }
        lines.push(PromptLine::rail(row));
    }
    lines
}

fn render_agents_lines(app: &WizardApp) -> Vec<PromptLine> {
    let mut lines = vec![step_heading("Install Agent Plugins & Preferred Harness")];
    for (i, a) in app.agents.iter().enumerate() {
        let badge = if a.detected { format!("detected - {}", a.reason) } else { a.reason.clone() };
        let pref = if app.preferred_harness.as_deref() == Some(a.harness.as_str()) { " [preferred]" } else { "" };
        lines.push(checkbox_line(a.selected, app.agent_cursor == i, &format!("{} Plugin ({}){}", a.label, badge, pref)));
    }
    lines
}

pub async fn run_setup_command(opts: SetupOptions) -> Result<SetupResult> {
    if opts.non_interactive { execute_non_interactive_setup(opts).await } else { run_interactive_tui(opts).await }
}

fn trimmed_non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

fn existing_profile_for_server(cfg: &CliConfig, server: &str) -> (Option<String>, Option<String>, Vec<Uuid>) {
    let norm = normalize_server_url(server);
    let active = cfg.server_url.as_deref().map(normalize_server_url).as_deref() == Some(norm.as_str());
    if let Some(p) = cfg.servers.get(&norm) {
        let tok = p.token.clone().or_else(|| active.then(|| cfg.token.clone()).flatten());
        let email = p.user_email.clone().or_else(|| active.then(|| cfg.user_email.clone()).flatten());
        (tok, email, p.connected_teams.clone())
    } else if active {
        (cfg.token.clone(), cfg.user_email.clone(), cfg.connected_teams.clone())
    } else {
        (None, None, Vec::new())
    }
}

async fn upsert_provider_credential(api: &Api, team_id: Uuid, prov: &str, val: Option<&str>) -> Result<bool> {
    if prov == "cli" {
        let harness = val.filter(|s| !s.is_empty()).unwrap_or("auto");
        upsert_secret_remote(api, team_id, "BIOME_CLI_HARNESS", harness, Some("Local CLI harness for subscription-backed Coordinator/Scribe (set via bio setup)")).await?;
        Ok(true)
    } else if biome_core::provider_requires_api_key(prov) {
        let Some(secret_name) = biome_core::required_secret_for_model_provider(prov) else { return Ok(false) };
        let Some(v) = val.filter(|s| !s.is_empty()) else { return Ok(false) };
        upsert_secret_remote(api, team_id, secret_name, v, Some(&format!("API key for {} models (set via bio setup)", prov))).await?;
        Ok(true)
    } else {
        if let Some(v) = val.filter(|s| !s.is_empty()) {
            upsert_secret_remote(api, team_id, "LOCAL_MODEL_BASE_URL", v, Some("Local OpenAI-compatible model endpoint (set via bio setup)")).await?;
        }
        Ok(true)
    }
}

async fn configure_team_models_and_domain(api: &Api, team_id: Uuid, opts: &SetupOptions) -> Result<Option<String>> {
    let domain = trimmed_non_empty(opts.auto_join_domain.as_deref()).map(str::to_string);
    if !opts.model_provider_keys.is_empty() {
        let mut configured = Vec::new();
        for (raw_prov, raw_val) in &opts.model_provider_keys {
            let Some(prov) = biome_core::normalize_model_provider(raw_prov) else { continue };
            if upsert_provider_credential(api, team_id, prov, trimmed_non_empty(Some(raw_val))).await? {
                configured.push(prov.to_string());
            }
        }
        let only_local = (configured.len() == 1 && !biome_core::provider_requires_api_key(&configured[0]))
            .then(|| configured[0].as_str());
        let resolve_opt = |opt: &Option<String>, role: &str| -> Option<String> {
            match trimmed_non_empty(opt.as_deref()) {
                Some("default") | None => Some(
                    only_local
                        .filter(|_| !(role == "coordinator" && opts.local_mode && opts.with_router))
                        .filter(|lp| biome_core::default_model_for_role(lp, role).is_some())
                        .map(|lp| format!("{}/default", lp))
                        .unwrap_or_else(|| "default".to_string()),
                ),
                Some(explicit) => Some(explicit.to_string()),
            }
        };
        if !configured.is_empty() {
            let req = UpdateTeamSettingsRequest {
                coordinator: resolve_opt(&opts.coordinator_model, "coordinator"),
                scribe: resolve_opt(&opts.scribe_model, "scribe"),
                embedding: resolve_opt(&opts.embedding_model, "embedding"),
                auto_join_domain: domain,
                ..Default::default()
            };
            update_team_settings_remote(api, team_id, &req).await?;
            return Ok(Some(configured.join(", ")));
        }
    } else if let Some(raw_prov) = trimmed_non_empty(opts.model_provider.as_deref()) {
        let prov = biome_core::normalize_model_provider(raw_prov)
            .ok_or_else(|| anyhow::anyhow!("unsupported model provider `{}`", raw_prov))?;
        let key_opt = trimmed_non_empty(opts.model_api_key.as_deref())
            .map(str::to_string)
            .or_else(|| biome_core::detect_env_api_key_for_provider(prov).map(|(_, v)| v));
        if upsert_provider_credential(api, team_id, prov, key_opt.as_deref()).await? {
            let role_val = |role| biome_core::default_model_for_role(prov, role).map(|_| format!("{}/default", prov));
            let req = UpdateTeamSettingsRequest {
                coordinator: role_val("coordinator"),
                scribe: role_val("scribe"),
                embedding: Some(role_val("embedding").unwrap_or_else(|| "default".to_string())),
                auto_join_domain: domain,
                ..Default::default()
            };
            update_team_settings_remote(api, team_id, &req).await?;
            return Ok(Some(prov.to_string()));
        }
    } else if domain.is_some() {
        update_team_settings_remote(api, team_id, &UpdateTeamSettingsRequest { auto_join_domain: domain, ..Default::default() }).await?;
    }
    Ok(None)
}

async fn find_or_create_team(api: &Api, existing: &[TeamWithRole], slug: &str, name: &str) -> Result<(Team, bool, String)> {
    if let Some(found) = existing.iter().find(|t| t.team.slug == slug) {
        Ok((found.team.clone(), false, found.role.as_str().to_string()))
    } else {
        Ok((create_team_remote(api, slug, name).await?, true, "owner".to_string()))
    }
}

pub async fn execute_non_interactive_setup(opts: SetupOptions) -> Result<SetupResult> {
    let http = reqwest::Client::new();
    let cfg_path = opts.config_path_override.clone().unwrap_or_else(CliConfig::config_path);
    let existing_cfg = load_config_from(&cfg_path)?;

    let mut local_data_dir_used = None;
    let mut local_server_pid = None;
    let (server, effective_dev_email) = if opts.local_mode {
        let info = ensure_local_server_running(opts.local_port, opts.local_data_dir.clone()).await?;
        local_data_dir_used = Some(info.data_dir);
        local_server_pid = info.pid;
        (info.url, opts.dev_email.clone().or_else(|| Some(default_local_user_email())))
    } else {
        let srv = opts
            .server_url
            .clone()
            .or(existing_cfg.server_url.clone())
            .unwrap_or_else(|| "http://127.0.0.1:8080".to_string())
            .trim_end_matches('/')
            .to_string();
        (srv, opts.dev_email.clone())
    };

    let (existing_tok, _, mut connected_teams) = existing_profile_for_server(&existing_cfg, &server);
    let effective_token = if opts.token.is_some() {
        opts.token.clone()
    } else if effective_dev_email.is_some() {
        None
    } else {
        existing_tok
    };

    let local_login_secret = local_data_dir_used.as_deref().and_then(read_local_login_secret);
    let (token, user_email) = resolve_auth(&http, &server, effective_token, effective_dev_email, local_login_secret.as_deref()).await?;
    let api = Api::new(http.clone(), &server, &token);

    let joined_via_invite = match trimmed_non_empty(opts.invite_code.as_deref()) {
        Some(code) => Some(redeem_invite_remote(&api, code).await?),
        None => None,
    };

    let existing_teams = fetch_user_teams(&api).await?;
    let (team, team_created, team_role) = if let Some((t, role)) = joined_via_invite {
        (t, false, role)
    } else if let Some(slug) = &opts.team_slug {
        let name = opts.team_name.as_deref().unwrap_or(slug);
        find_or_create_team(&api, &existing_teams, slug, name).await?
    } else if let Some(name) = &opts.team_name {
        let derived = slugify_team_name(name);
        if derived.is_empty() {
            bail!("team name `{}` cannot be converted to a valid slug", name);
        }
        find_or_create_team(&api, &existing_teams, &derived, name).await?
    } else if let Some(first) = existing_teams.first() {
        (first.team.clone(), false, first.role.as_str().to_string())
    } else if opts.local_mode {
        (create_team_remote(&api, "personal", "Personal").await?, true, "owner".to_string())
    } else {
        let suggested = suggest_team_name_from_email(&user_email);
        let derived = slugify_team_name(&suggested);
        if suggested.is_empty() || derived.is_empty() {
            bail!("no existing team found; pass --team-name <name> to create one (or --invite <code> to join)");
        }
        (create_team_remote(&api, &derived, &suggested).await?, true, "owner".to_string())
    };

    let can_manage = team_role == "owner" || team_role == "admin";
    let model_provider_configured = if can_manage {
        configure_team_models_and_domain(&api, team.id, &opts).await?
    } else {
        None
    };

    let mut installed_providers = Vec::new();
    let mut connected_github_repo = None;
    let mut slack_manifest_url = None;

    if (opts.install_github_provider || opts.github_repo.is_some()) && can_manage {
        installed_providers.push(apply_provider_yaml(&api, team.id, DEFAULT_GITHUB_PROVIDER_YAML).await?.slug);
        if opts.local_mode {
            if let Ok(gp) = apply_provider_yaml(&api, team.id, DEFAULT_GITHUB_POLL_PROVIDER_YAML).await {
                installed_providers.push(gp.slug);
            }
        }
        if let Some(repo) = trimmed_non_empty(opts.github_repo.as_deref()) {
            let slug = if opts.local_mode { "github-poll" } else { "github" };
            if connect_github_repo_remote(&api, team.id, slug, repo).await.is_ok() {
                connected_github_repo = Some(repo.to_string());
            }
        }
    }
    if opts.install_gitlab_provider && can_manage {
        installed_providers.push(apply_provider_yaml(&api, team.id, DEFAULT_GITLAB_PROVIDER_YAML).await?.slug);
        if opts.local_mode {
            if let Ok(gp) = apply_provider_yaml(&api, team.id, DEFAULT_GITLAB_POLL_PROVIDER_YAML).await {
                installed_providers.push(gp.slug);
            }
        }
    }
    if (opts.install_slack_provider || opts.slack_signing_secret.is_some()) && can_manage {
        installed_providers.push(apply_provider_yaml(&api, team.id, DEFAULT_SLACK_PROVIDER_YAML).await?.slug);
        slack_manifest_url = Some(build_slack_app_manifest_url(&format!("{}/api/v1/ingest/webhook/{}/slack", server, team.id), &team.name));
        if let Some(secret) = trimmed_non_empty(opts.slack_signing_secret.as_deref()) {
            upsert_secret_remote(&api, team.id, "SLACK_SIGNING_SECRET", secret, Some("Slack App Signing Secret (set via bio setup)")).await?;
        }
    }

    let home = opts.home_override.clone().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
    let detected_agents = detect_installed_agents(&home);
    let selected_plugins: Vec<String> = if opts.plugins.is_empty() {
        detected_agents.iter().filter(|a| a.selected).map(|a| a.harness.clone()).collect()
    } else {
        opts.plugins.clone()
    };

    let preferred_harness = opts
        .preferred_harness
        .clone()
        .or_else(|| existing_cfg.preferred_harness.clone())
        .or_else(|| detected_agents.iter().find(|a| a.detected).map(|a| a.harness.clone()))
        .or_else(|| selected_plugins.iter().find(|p| p.as_str() != "none").cloned());

    if let Some(ref pref) = preferred_harness {
        let _ = api.put("/api/v1/me/preferred-harness", &SetPreferredHarnessRequest { preferred_harness: pref.clone() }).await;
    }

    let mut installed_plugins = Vec::new();
    for harness in selected_plugins {
        if harness == "none" { continue; }
        let target = opts.plugin_root_override.as_ref().map(|r| r.join(&harness).join("biome"));
        let path = install_plugin(&harness, target)?;
        installed_plugins.push(InstalledPluginInfo { harness, path });
    }

    let worker_model = trimmed_non_empty(opts.worker_model.as_deref())
        .map(str::to_string)
        .or_else(|| existing_cfg.worker_model.clone());

    let mut notify_configured = None;
    let mut notify_subscribe_url = None;
    if let (Some(ch), Some(url)) = (trimmed_non_empty(opts.notify_channel.as_deref()), trimmed_non_empty(opts.notify_url.as_deref())) {
        let dest = match ch {
            "ntfy" => "phone",
            "slack" => "slack",
            "discord" => "discord",
            _ => "webhook",
        };
        let expose = ch == "ntfy";
        let res = crate::notify::configure_notify_channel(&api, team.id, ch, dest, url, expose).await?;
        notify_configured = Some(format!("{} ({})", dest, ch));
        notify_subscribe_url = res.get("subscribe_url").and_then(Value::as_str).map(str::to_string);
    }

    let mut updated_cfg = existing_cfg;
    if !connected_teams.contains(&team.id) { connected_teams.push(team.id); }
    updated_cfg.preferred_harness = preferred_harness.clone();
    updated_cfg.worker_model = worker_model.clone();
    updated_cfg.save_server_profile(&server, Some(token), Some(user_email.clone()), Some(team.id), Some(connected_teams.clone()));
    save_config_to(&cfg_path, &updated_cfg)?;

    let (daemon_pid, daemon_running) = if opts.start_daemon {
        match ensure_daemon_running(DaemonSpawnOptions {
            server_url: Some(server.clone()),
            team: Some(team.id),
            home_dir: opts.home_override.clone(),
            config_path_override: opts.config_path_override.clone(),
            restart: true,
            ..Default::default()
        })
        .await
        {
            Ok(info) => (info.pid, info.running),
            Err(_) => (None, false),
        }
    } else {
        (None, false)
    };

    let (local_router_url, local_router_running) = if opts.local_mode && opts.with_router {
        match crate::router::pull_router_model(None, None, false, true).await {
            Ok(_) => match crate::router::start_local_router(
                crate::router::DEFAULT_ROUTER_PORT,
                None,
                local_data_dir_used.clone(),
                8192,
            )
            .await
            {
                Ok(st) => (Some(st.url), st.running),
                Err(e) => {
                    eprintln!("warning: could not start local Gemma 4 router ({}); continuing without it", e);
                    (None, false)
                }
            },
            Err(e) => {
                eprintln!("warning: could not pull local Gemma 4 router ({}); continuing without it", e);
                (None, false)
            }
        }
    } else {
        (None, false)
    };

    Ok(SetupResult {
        server_url: server, local_mode: opts.local_mode, local_data_dir: local_data_dir_used, local_server_pid,
        local_router_url, local_router_running,
        daemon_pid, daemon_running,
        user_email, team, team_created, team_role, connected_teams, preferred_harness, worker_model,
        installed_providers, installed_plugins, model_provider_configured,
        connected_github_repo, slack_manifest_url, notify_configured, notify_subscribe_url, config_saved_to: cfg_path,
    })
}

async fn run_interactive_tui(opts: SetupOptions) -> Result<SetupResult> {
    let cfg_path = opts.config_path_override.clone().unwrap_or_else(CliConfig::config_path);
    let existing_cfg = load_config_from(&cfg_path)?;
    let server = opts
        .server_url
        .clone()
        .map(|s| normalize_user_server_input(&s))
        .filter(|s| !s.is_empty())
        .or_else(|| existing_cfg.server_url.clone().map(|s| normalize_server_url(&s)).filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let home = opts.home_override.clone().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
    let (saved_tok, saved_email, _) = existing_profile_for_server(&existing_cfg, &server);

    let mut app = WizardApp::new(
        server,
        opts.token.clone().or(saved_tok).unwrap_or_default(),
        opts.dev_email.clone().or(saved_email).unwrap_or_default(),
        detect_installed_agents(&home),
    );
    app.local_port = opts.local_port;
    app.local_data_dir = opts.local_data_dir.clone();
    if let Some(pref) = opts.preferred_harness.clone().or_else(|| existing_cfg.preferred_harness.clone()) {
        app.preferred_harness = Some(pref);
    }
    if let Some(wm) = opts.worker_model.clone().or_else(|| existing_cfg.worker_model.clone()) {
        app.worker_model_input = wm;
    }
    app.install_github_provider = opts.install_github_provider;
    app.install_gitlab_provider = opts.install_gitlab_provider;
    app.install_slack_provider = opts.install_slack_provider;

    let http = reqwest::Client::new();
    let quick_local_flag = opts.local_mode && !opts.custom;
    if opts.custom {
        app.mode = SetupMode::LocalCustom;
        if let Err(e) = bootstrap_local_tui_step(&http, &mut app, true).await {
            app.error_message = Some(format!("{:#}", e));
        }
    } else if opts.local_mode {
        app.mode = SetupMode::Local;
        if let Err(e) = bootstrap_local_tui_step(&http, &mut app, false).await {
            app.error_message = Some(format!("{:#}", e));
        }
    } else if opts.server_url.is_some() {
        app.mode = SetupMode::CloudOrExisting;
        app.server_locked_from_flag = true;
        app.step = WizardStep::ServerAndAuth;
        probe_server_into_app(&http, &mut app).await;
    } else if !app.server_url.trim().is_empty() {
        let _ = probe_server_auth(&http, &mut app).await;
    }

    struct RawModeGuard;
    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), DisableBracketedPaste, Show);
        }
    }

    enable_raw_mode()?;
    let _raw_guard = RawModeGuard;
    execute!(io::stdout(), Hide, EnableBracketedPaste)?;

    let mut renderer = InlineRenderer::new();
    let _ = renderer.print_intro();
    if opts.custom && app.local_mode {
        let _ = renderer.commit("Mode", "Custom setup");
        if let Some(ref msg) = app.status_message { let _ = renderer.print_status(msg); }
    } else if quick_local_flag && app.local_mode {
        let _ = renderer.commit("Mode", "Quick start locally");
        if let Some(ref msg) = app.status_message { let _ = renderer.print_status(msg); }
        app.apply_local_quick_start_defaults();
        if opts.install_github_provider && has_github_cli_or_token() {
            app.step = WizardStep::QuickStartGithub;
            if app.quick_github_repos.is_empty() {
                app.github_repo_input.clear();
            }
        } else if finish_tui_setup(&mut renderer, &mut app, &opts, &cfg_path).await? {
            drop(_raw_guard);
            return app.result.ok_or_else(|| anyhow::anyhow!("setup exited before completion"));
        }
    }

    let run_res = run_tui_loop(&mut renderer, &mut app, &opts, &cfg_path, &http).await;
    drop(_raw_guard);

    run_res?;
    if app.cancelled { bail!("setup cancelled by user"); }
    app.result.ok_or_else(|| anyhow::anyhow!("setup exited before completion"))
}

fn step_after_team(app: &WizardApp) -> WizardStep {
    if !app.skipped_ai_models_step {
        WizardStep::AiModels
    } else if !app.skipped_providers_step {
        WizardStep::Providers
    } else {
        WizardStep::Notifications
    }
}

async fn bootstrap_local_tui_step(http: &reqwest::Client, app: &mut WizardApp, force_custom: bool) -> Result<()> {
    let info = ensure_local_server_running(app.local_port, app.local_data_dir.clone()).await?;
    let local_login_secret = read_local_login_secret(&info.data_dir);
    let (tok, user_email) = resolve_auth(http, &info.url, None, Some(default_local_user_email()), local_login_secret.as_deref()).await?;
    let api = Api::new(http.clone(), &info.url, &tok);
    let teams = fetch_user_teams(&api).await?;

    app.local_mode = true;
    app.server_url = info.url.clone();
    app.local_data_dir = Some(info.data_dir.clone());
    app.token = tok;
    app.token_server_url = Some(normalize_server_url(&info.url));
    app.user_email = user_email;
    app.install_github_provider = false;
    app.install_gitlab_provider = false;
    app.install_slack_provider = false;
    app.skipped_providers_step = false;
    app.skipped_provider_connect_step = true;
    app.status_message = Some(format!("Local Biome server running at {} (data: {})", info.url, info.data_dir.display()));

    if let Some(first) = teams.first() {
        let keys_ready = fetch_team_models_ready(&api, first.team.id).await;
        let provider_count = fetch_team_providers_count(&api, first.team.id).await;
        app.existing_teams = teams;
        app.selected_team_idx = 0;
        app.create_new_team = false;
        app.skipped_ai_models_step = !force_custom && keys_ready;
        app.skipped_providers_step = !force_custom && provider_count > 0;
        app.step = step_after_team(app);
    } else {
        app.existing_teams = Vec::new();
        app.create_new_team = true;
        app.new_team_name = "Personal".to_string();
        app.new_team_slug = "personal".to_string();
        app.skipped_ai_models_step = false;
        app.step = WizardStep::AiModels;
    }
    app.apply_local_subscription_defaults();
    Ok(())
}

async fn probe_server_into_app(http: &reqwest::Client, app: &mut WizardApp) {
    match probe_server_auth(http, app).await {
        Ok(()) => app.editing_server_url = false,
        Err(err) => {
            app.editing_server_url = true;
            app.error_message = Some(err);
        }
    }
}

async fn probe_server_auth(http: &reqwest::Client, app: &mut WizardApp) -> std::result::Result<(), String> {
    let srv = app.server_url.trim().trim_end_matches('/').to_string();
    if srv.is_empty() {
        return Err("Enter a Biome server URL (e.g. https://biome.acme.com)".to_string());
    }
    let resp = http
        .get(format!("{}/auth/info", srv))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("could not reach `{}`: {}", srv, e))?;
    if !resp.status().is_success() {
        return Err(format!("server `{}` returned HTTP {} on /auth/info", srv, resp.status()));
    }
    let info = resp
        .json::<AuthInfoResponse>()
        .await
        .map_err(|e| format!("`{}` did not return valid Biome /auth/info JSON: {}", srv, e))?;
    app.google_oauth_enabled = info.google_oauth_enabled;
    app.dev_auth_enabled = info.dev_auth_enabled;
    app.existing_session_valid = false;
    let norm_srv = normalize_server_url(&srv);
    if !app.token.trim().is_empty() && app.token_server_url.as_deref() == Some(norm_srv.as_str()) {
        if let Ok(r) = http.get(format!("{}/api/v1/me", srv)).bearer_auth(app.token.trim()).timeout(std::time::Duration::from_secs(10)).send().await {
            if r.status().is_success() {
                if let Ok(me) = r.json::<biome_core::User>().await {
                    app.user_email = me.email;
                    app.existing_session_valid = true;
                }
            }
        }
    }
    app.select_best_auth_method();
    Ok(())
}

pub fn try_open_browser(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else { return false };
    let is_loopback = matches!(parsed.host_str(), Some("127.0.0.1") | Some("localhost") | Some("::1") | Some("[::1]"));
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
        return false;
    }
    let clean = parsed.as_str();
    if clean.bytes().any(|b| b < 0x20 || b == 0x7f || matches!(b, b'|' | b';' | b'`' | b'$' | b'<' | b'>' | b'"' | b'\'')) {
        return false;
    }
    let spawn = |bin: &str, args: &[&str]| {
        std::process::Command::new(bin)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    };
    #[cfg(target_os = "macos")]
    return spawn("open", &["--", clean]);
    #[cfg(target_os = "linux")]
    {
        let has_display = ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()));
        return has_display && binary_in_path("xdg-open") && spawn("xdg-open", &[clean]);
    }
    #[cfg(target_os = "windows")]
    return spawn("rundll32", &["url.dll,FileProtocolHandler", clean]);
    #[allow(unreachable_code)]
    false
}

fn announce_browser_login(title: &str, provider: &str, url: &str, wait_msg: &str) {
    println!("\n{}\n{}", title, "-".repeat(title.len()));
    if try_open_browser(url) {
        println!("Opened {} in your browser. If it did not open, visit:", provider);
    } else {
        println!("Open this URL in your browser to sign in with {}:", provider);
    }
    println!("\n  {}\n\n{} (Ctrl+C to cancel)", url, wait_msg);
}

pub async fn browser_google_login(http: &reqwest::Client, server: &str) -> Result<(String, String)> {
    let srv = server.trim().trim_end_matches('/');
    if srv.is_empty() { bail!("server URL is empty; press 'e' to enter a server URL"); }
    let resp = http
        .post(format!("{}/auth/cli/start", srv))
        .timeout(std::time::Duration::from_secs(15))
        .json(&json!({}))
        .send()
        .await
        .with_context(|| format!("failed connecting to `{}` to start Google Sign-In", srv))?;
    let start: CliAuthStartResponse = check_resp_ctx(resp, "server rejected Google Sign-In start").await?.json().await?;
    let srv_url = reqwest::Url::parse(srv).context("invalid Biome server URL")?;
    let login_url = reqwest::Url::parse(&start.login_url)
        .context("server returned invalid login_url for Google Sign-In")?;
    let srv_is_loopback = matches!(srv_url.host_str(), Some("127.0.0.1" | "localhost" | "::1" | "[::1]"));
    let allowed_scheme = login_url.scheme() == "https" || (login_url.scheme() == "http" && srv_is_loopback);
    if !allowed_scheme || login_url.origin() != srv_url.origin() || !login_url.path().starts_with("/auth/") {
        bail!("server returned untrusted login_url `{}`", start.login_url);
    }
    let validated_code = start.user_code.as_deref().map(str::trim).filter(|c| !c.is_empty());
    if let Some(code) = validated_code {
        if code.len() > 32 || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!("server returned invalid verification code format");
        }
    }
    let wait_msg = if validated_code.is_some() {
        "Enter the verification code above in your browser and wait for sign-in to complete..."
    } else {
        "Waiting for sign-in to complete in your browser..."
    };
    announce_browser_login("Sign in with Google", "Google Sign-In", login_url.as_str(), wait_msg);
    if let Some(code) = validated_code {
        println!("  Verification code: {}\n", code);
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(start.expires_in_seconds.clamp(60, 3600) as u64);
    loop {
        if std::time::Instant::now() >= deadline { bail!("Google Sign-In timed out; try again"); }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => bail!("Google Sign-In cancelled"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(1500)) => {}
        }
        let Ok(r) = http
            .get(format!("{}/auth/cli/poll/{}", srv, start.session_id))
            .timeout(std::time::Duration::from_secs(15))
            .query(&[("poll_token", start.poll_token.as_str())])
            .send()
            .await
        else { continue };
        if !r.status().is_success() { continue; }
        let Ok(poll) = r.json::<CliAuthPollResponse>().await else { continue };
        match poll.status.as_str() {
            "completed" => {
                let token = poll.token.ok_or_else(|| anyhow::anyhow!("server completed login without token"))?;
                let email = poll.user.map(|u| u.email).unwrap_or_else(|| "unknown".to_string());
                println!("Signed in as {}!", email);
                return Ok((token, email));
            }
            "expired" => bail!("Google Sign-In session expired; try again"),
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRouterPkce {
    pub code_verifier: String,
    pub code_challenge: String,
}

pub fn generate_openrouter_pkce() -> OpenRouterPkce {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let code_verifier = URL_SAFE_NO_PAD.encode(raw);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    OpenRouterPkce { code_verifier, code_challenge }
}

pub fn build_openrouter_auth_url(auth_base_url: &str, callback_url: &str, code_challenge: &str) -> Result<String> {
    let mut parsed = url::Url::parse(auth_base_url)
        .with_context(|| format!("invalid OpenRouter auth URL `{}`", auth_base_url))?;
    parsed
        .query_pairs_mut()
        .append_pair("callback_url", callback_url)
        .append_pair("code_challenge", code_challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(parsed.to_string())
}

pub fn parse_openrouter_callback_request(request_line: &str, expected_path: &str) -> Option<std::result::Result<String, String>> {
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    if method != "GET" || !target.starts_with('/') {
        return None;
    }
    let parsed = url::Url::parse(&format!("http://127.0.0.1{}", target)).ok()?;
    if parsed.path() != expected_path {
        return None;
    }
    let mut code = None;
    let mut error = None;
    for (k, v) in parsed.query_pairs() {
        let trimmed = v.trim().to_string();
        if trimmed.is_empty() { continue; }
        if k == "code" { code = Some(trimmed); }
        else if k == "error" || k == "error_description" { error = Some(trimmed); }
    }
    if let Some(err) = error {
        return Some(Err(format!("OpenRouter sign-in error: {}", err)));
    }
    match code {
        Some(c) => Some(Ok(c)),
        None => Some(Err("OpenRouter callback did not include an authorization code".to_string())),
    }
}

pub async fn exchange_openrouter_code(
    http: &reqwest::Client,
    exchange_url: &str,
    code: &str,
    code_verifier: &str,
) -> Result<String> {
    let resp = http
        .post(exchange_url)
        .timeout(std::time::Duration::from_secs(15))
        .json(&json!({
            "code": code,
            "code_verifier": code_verifier,
            "code_challenge_method": "S256",
        }))
        .send()
        .await
        .with_context(|| format!("failed exchanging OpenRouter OAuth code at `{}`", exchange_url))?;
    let body: Value = check_resp_ctx(resp, "OpenRouter rejected OAuth code exchange").await?.json().await?;
    let key = body
        .get("key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("OpenRouter OAuth response did not contain an API key"))?;
    Ok(key.to_string())
}

fn oauth_result_html(title: &str, heading: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body style=\"font-family:system-ui,sans-serif;max-width:480px;margin:64px auto;text-align:center\"><h2>{}</h2><p>{}</p></body></html>",
        title, heading, body
    )
}

async fn write_oauth_http_response(stream: &mut tokio::net::TcpStream, status: &str, html_body: &str) {
    let resp = format!(
        "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status,
        html_body.len(),
        html_body
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read_http_headers_bounded(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut header_end = None;
    loop {
        let left = read_deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() || buf.len() >= 8192 {
            break;
        }
        match tokio::time::timeout(left, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                let take = n.min(8192 - buf.len());
                buf.extend_from_slice(&chunk[..take]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos);
                    break;
                }
            }
            _ => break,
        }
    }
    header_end.map(|end| String::from_utf8_lossy(&buf[..end]).to_string())
}

pub async fn wait_openrouter_callback_code(
    listener: &tokio::net::TcpListener,
    expected_path: &str,
    timeout: std::time::Duration,
) -> Result<String> {
    let expected_port = listener.local_addr().ok().map(|a| a.port());
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("OpenRouter sign-in timed out; try again or press 'p' to paste an API key");
        }
        let accept_res = tokio::select! {
            _ = tokio::signal::ctrl_c() => bail!("OpenRouter sign-in cancelled"),
            res = tokio::time::timeout(remaining, listener.accept()) => res,
        };
        let (mut stream, _) = match accept_res {
            Ok(Ok(conn)) => conn,
            Ok(Err(e)) => bail!("local OpenRouter callback listener error: {}", e),
            Err(_) => bail!("OpenRouter sign-in timed out; try again or press 'p' to paste an API key"),
        };
        let Some(text) = read_http_headers_bounded(&mut stream).await else { continue };
        let mut lines = text.lines();
        let request_line = lines.next().unwrap_or("");
        if let Some(port) = expected_port {
            let hosts: Vec<String> = lines
                .take_while(|l| !l.trim().is_empty())
                .filter_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("host").then(|| v.trim().to_ascii_lowercase())
                })
                .collect();
            let ok_host = hosts.len() == 1
                && (hosts[0] == format!("127.0.0.1:{}", port) || hosts[0] == format!("localhost:{}", port));
            if !ok_host {
                write_oauth_http_response(&mut stream, "403 Forbidden", &oauth_result_html("Forbidden", "Invalid Host", "Unexpected callback host.")).await;
                continue;
            }
        }
        match parse_openrouter_callback_request(request_line, expected_path) {
            None => {
                write_oauth_http_response(&mut stream, "404 Not Found", &oauth_result_html("Not found", "Not found", "")).await;
            }
            Some(Ok(code)) => {
                write_oauth_http_response(
                    &mut stream,
                    "200 OK",
                    &oauth_result_html("Biome Connected", "OpenRouter connected to Biome", "You can close this tab and return to your terminal."),
                ).await;
                return Ok(code);
            }
            Some(Err(err)) => {
                write_oauth_http_response(
                    &mut stream,
                    "400 Bad Request",
                    &oauth_result_html("Sign-in failed", "OpenRouter sign-in failed", "Return to your terminal for details."),
                ).await;
                bail!("{}", err);
            }
        }
    }
}

pub async fn browser_openrouter_login(http: &reqwest::Client) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("failed binding local loopback callback port for OpenRouter sign-in")?;
    let port = listener.local_addr()?.port();
    let pkce = generate_openrouter_pkce();
    let mut nonce_raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut nonce_raw);
    let callback_path = format!("/callback/{}", URL_SAFE_NO_PAD.encode(nonce_raw));
    let callback_url = format!("http://127.0.0.1:{}{}", port, callback_path);
    let auth_url = build_openrouter_auth_url(OPENROUTER_AUTH_URL, &callback_url, &pkce.code_challenge)?;

    announce_browser_login("Sign in with OpenRouter", "OpenRouter sign-in", &auth_url, "Waiting for authorization callback...");

    let code = wait_openrouter_callback_code(&listener, &callback_path, std::time::Duration::from_secs(300)).await?;
    let key = exchange_openrouter_code(http, OPENROUTER_EXCHANGE_URL, &code, &pkce.code_verifier).await?;
    println!("Connected OpenRouter!");
    Ok(key)
}

fn sanitize_pasted_text(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

fn active_connect_buf(app: &mut WizardApp) -> Option<&mut String> {
    if app.install_github_provider && app.connect_field == 0 {
        Some(&mut app.github_repo_input)
    } else if app.install_slack_provider {
        Some(&mut app.slack_signing_secret_input)
    } else {
        None
    }
}

fn apply_paste_event(app: &mut WizardApp, text: &str) {
    if text.is_empty() { return; }
    match app.step {
        WizardStep::QuickStartGithub if app.quick_github_editing => app.github_repo_input.push_str(text),
        WizardStep::ServerAndAuth if app.editing_server_url => app.server_url.push_str(text),
        WizardStep::ServerAndAuth if matches!(app.auth_method, AuthMethod::PasteToken | AuthMethod::DevEmail) => app.auth_input.push_str(text),
        WizardStep::TeamChoice if app.create_new_team => {
            app.new_team_name.push_str(text);
            app.new_team_slug = slugify_team_name(&app.new_team_name);
        }
        WizardStep::AiModels if app.editing_model_provider.is_some() => app.model_provider_key_input.push_str(text),
        WizardStep::ProviderConnect => {
            if let Some(buf) = active_connect_buf(app) { buf.push_str(text); }
        }
        WizardStep::Notifications if app.notify_editing_url => {
            app.notify_url_input.push_str(text);
        }
        WizardStep::AgentPlugins if app.agent_cursor == app.agents.len() => {
            app.worker_model_input.push_str(text);
        }
        _ => {}
    }
}

fn edit_text_key(buf: &mut String, code: KeyCode, plain: bool) -> bool {
    match code {
        KeyCode::Backspace => { buf.pop(); true }
        KeyCode::Char(c) if plain => { buf.push(c); true }
        _ => false,
    }
}

fn wrap_cursor(cur: usize, len: usize, down: bool) -> usize {
    if len == 0 { 0 } else if down { (cur + 1) % len } else if cur == 0 { len - 1 } else { cur - 1 }
}

fn prev_step_before_providers(app: &WizardApp) -> WizardStep {
    if !app.skipped_ai_models_step {
        if !app.connected_model_provider_slugs().is_empty() {
            WizardStep::ModelRoles
        } else {
            WizardStep::AiModels
        }
    } else if app.local_mode {
        WizardStep::ModeSelect
    } else {
        WizardStep::TeamChoice
    }
}

fn cancel_wizard(renderer: &mut InlineRenderer, app: &mut WizardApp) {
    app.cancelled = true;
    let _ = renderer.print_cancelled();
}

async fn run_tui_loop(
    renderer: &mut InlineRenderer,
    app: &mut WizardApp,
    opts: &SetupOptions,
    cfg_path: &Path,
    http: &reqwest::Client,
) -> Result<()> {
    loop {
        let lines = render_prompt_lines(app);
        renderer.draw(&lines)?;

        match event::read()? {
            Event::Paste(raw) => {
                app.error_message = None;
                apply_paste_event(app, &sanitize_pasted_text(&raw));
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    cancel_wizard(renderer, app);
                    return Ok(());
                }
                let plain = matches!(key.code, KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) && !c.is_control());
                app.error_message = None;

                match app.step {
                    WizardStep::ModeSelect => match key.code {
                        KeyCode::Esc => { cancel_wizard(renderer, app); return Ok(()); }
                        KeyCode::Up | KeyCode::Char('k') | KeyCode::Down | KeyCode::Char('j') => {
                            const MODES: [SetupMode; 3] = [SetupMode::Local, SetupMode::CloudOrExisting, SetupMode::LocalCustom];
                            let idx = MODES.iter().position(|m| *m == app.mode).unwrap_or(0);
                            let down = matches!(key.code, KeyCode::Down | KeyCode::Char('j'));
                            app.mode = MODES[wrap_cursor(idx, MODES.len(), down)];
                        }
                        KeyCode::Char('1') => app.mode = SetupMode::Local,
                        KeyCode::Char('2') => app.mode = SetupMode::CloudOrExisting,
                        KeyCode::Char('3') => app.mode = SetupMode::LocalCustom,
                        KeyCode::Enter => match app.mode {
                            SetupMode::Local => {
                                renderer.commit("Mode", "Quick start locally")?;
                                if let Err(e) = bootstrap_local_tui_step(http, app, false).await {
                                    app.error_message = Some(format!("{:#}", e));
                                } else {
                                    if let Some(ref msg) = app.status_message {
                                        renderer.print_status(msg)?;
                                    }
                                    app.apply_local_quick_start_defaults();
                                    if opts.install_github_provider && has_github_cli_or_token() {
                                        app.step = WizardStep::QuickStartGithub;
                                        if app.quick_github_repos.is_empty() {
                                            app.github_repo_input.clear();
                                        }
                                    } else if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                        return Ok(());
                                    }
                                }
                            }
                            SetupMode::LocalCustom => {
                                renderer.commit("Mode", "Custom setup")?;
                                if let Err(e) = bootstrap_local_tui_step(http, app, true).await {
                                    app.error_message = Some(format!("{:#}", e));
                                } else if let Some(ref msg) = app.status_message {
                                    renderer.print_status(msg)?;
                                }
                            }
                            SetupMode::CloudOrExisting => {
                                renderer.commit("Mode", "Connect to a team or self-hosted server")?;
                                app.local_mode = false;
                                app.install_github_provider = opts.install_github_provider;
                                app.install_gitlab_provider = opts.install_gitlab_provider;
                                app.install_slack_provider = opts.install_slack_provider;
                                app.skipped_providers_step = false;
                                app.skipped_provider_connect_step = false;
                                if app.server_url.trim().is_empty()
                                    || normalize_server_url(&app.server_url) == normalize_server_url(&local_server_url(app.local_port))
                                {
                                    app.server_url = default_cloud_server_url();
                                    app.clear_session_token();
                                }
                                if app.server_url.trim().is_empty() {
                                    app.server_url_before_edit = None;
                                    app.editing_server_url = true;
                                } else {
                                    app.editing_server_url = false;
                                    probe_server_into_app(http, app).await;
                                }
                                app.step = WizardStep::ServerAndAuth;
                            }
                        },
                        _ => {}
                    },

                    WizardStep::QuickStartGithub if app.quick_github_editing => match key.code {
                        KeyCode::Esc => {
                            app.install_github_provider = false;
                            app.github_repo_input.clear();
                            renderer.commit("GitHub", "Skipped")?;
                            if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                return Ok(());
                            }
                        }
                        KeyCode::Backspace => { app.github_repo_input.pop(); }
                        KeyCode::Enter => {
                            let repos = app.github_repo_input.trim().to_string();
                            if repos.is_empty() {
                                app.install_github_provider = false;
                                renderer.commit("GitHub", "Skipped")?;
                            } else {
                                app.install_github_provider = true;
                                app.github_repo_input = repos.clone();
                                renderer.commit("GitHub", &repos)?;
                            }
                            if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                return Ok(());
                            }
                        }
                        KeyCode::Char(c) if plain => app.github_repo_input.push(c),
                        _ => {}
                    },

                    WizardStep::QuickStartGithub => match key.code {
                        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                            app.install_github_provider = false;
                            app.github_repo_input.clear();
                            renderer.commit("GitHub", "Skipped")?;
                            if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                return Ok(());
                            }
                        }
                        KeyCode::Up | KeyCode::Char('k') | KeyCode::Down | KeyCode::Char('j') => {
                            if app.quick_github_repos.len() == 1 {
                                app.quick_github_repos[0].1 = !app.quick_github_repos[0].1;
                            } else if !app.quick_github_repos.is_empty() {
                                let down = matches!(key.code, KeyCode::Down | KeyCode::Char('j'));
                                app.quick_github_cursor = wrap_cursor(app.quick_github_cursor, app.quick_github_repos.len(), down);
                            }
                        }
                        KeyCode::Char(' ') => {
                            if let Some(entry) = app.quick_github_repos.get_mut(app.quick_github_cursor) {
                                entry.1 = !entry.1;
                            }
                        }
                        KeyCode::Char('e') | KeyCode::Char('E') => {
                            app.github_repo_input = app
                                .quick_github_repos
                                .iter()
                                .filter(|(_, sel)| *sel)
                                .map(|(r, _)| r.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            app.quick_github_editing = true;
                        }
                        KeyCode::Char('y') | KeyCode::Char('Y') => {
                            if app.quick_github_repos.len() == 1 {
                                app.quick_github_repos[0].1 = true;
                            }
                            let selected: Vec<String> = app
                                .quick_github_repos
                                .iter()
                                .filter(|(_, sel)| *sel)
                                .map(|(r, _)| r.clone())
                                .collect();
                            if selected.is_empty() {
                                app.install_github_provider = false;
                                app.github_repo_input.clear();
                                renderer.commit("GitHub", "Skipped")?;
                            } else {
                                let joined = selected.join(", ");
                                app.install_github_provider = true;
                                app.github_repo_input = joined.clone();
                                renderer.commit("GitHub", &joined)?;
                            }
                            if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                return Ok(());
                            }
                        }
                        KeyCode::Enter => {
                            let selected: Vec<String> = app
                                .quick_github_repos
                                .iter()
                                .filter(|(_, sel)| *sel)
                                .map(|(r, _)| r.clone())
                                .collect();
                            if selected.is_empty() {
                                app.install_github_provider = false;
                                app.github_repo_input.clear();
                                renderer.commit("GitHub", "Skipped")?;
                            } else {
                                let joined = selected.join(", ");
                                app.install_github_provider = true;
                                app.github_repo_input = joined.clone();
                                renderer.commit("GitHub", &joined)?;
                            }
                            if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                return Ok(());
                            }
                        }
                        _ => {}
                    },

                    WizardStep::ServerAndAuth if app.editing_server_url => match key.code {
                        KeyCode::Esc => {
                            if let Some(prev) = app.server_url_before_edit.take() {
                                app.server_url = prev;
                                app.editing_server_url = false;
                            } else if app.server_url.trim().is_empty() && !app.server_locked_from_flag {
                                app.step = WizardStep::ModeSelect;
                            } else {
                                app.editing_server_url = false;
                            }
                        }
                        KeyCode::Enter => {
                            let normalized = normalize_user_server_input(&app.server_url);
                            if normalized.is_empty() {
                                app.error_message = Some("Enter a Biome server URL (e.g. https://biome.acme.com)".into());
                            } else {
                                app.server_url_before_edit = None;
                                let norm_cmp = normalize_server_url(&normalized);
                                if app.token_server_url.as_deref() != Some(norm_cmp.as_str()) {
                                    app.clear_session_token();
                                }
                                app.server_url = normalized;
                                probe_server_into_app(http, app).await;
                            }
                        }
                        code => { edit_text_key(&mut app.server_url, code, plain); }
                    },

                    WizardStep::ServerAndAuth => match key.code {
                        KeyCode::Esc => {
                            if app.server_locked_from_flag { cancel_wizard(renderer, app); return Ok(()); }
                            app.step = WizardStep::ModeSelect;
                        }
                        KeyCode::Up | KeyCode::Down => {
                            let methods = app.available_auth_methods();
                            if let Some(idx) = methods.iter().position(|m| *m == app.auth_method) {
                                app.auth_method = methods[wrap_cursor(idx, methods.len(), key.code == KeyCode::Down)];
                            }
                        }
                        KeyCode::Char('e') if matches!(app.auth_method, AuthMethod::UseExistingSession | AuthMethod::GoogleBrowser) => {
                            app.server_url_before_edit = Some(app.server_url.clone());
                            app.editing_server_url = true;
                        }
                        KeyCode::Enter => {
                            let srv = app.server_url.trim().trim_end_matches('/').to_string();
                            let norm_srv = normalize_server_url(&srv);
                            let auth_res = match app.auth_method {
                                AuthMethod::UseExistingSession => {
                                    if app.token_server_url.as_deref() != Some(norm_srv.as_str()) {
                                        Err(anyhow::anyhow!("Saved session does not belong to `{}`; sign in again", srv))
                                    } else {
                                        resolve_auth(http, &srv, Some(app.token.clone()), None, None).await
                                    }
                                }
                                AuthMethod::GoogleBrowser => {
                                    renderer.clear_active()?;
                                    let _ = disable_raw_mode();
                                    let _ = execute!(io::stdout(), DisableBracketedPaste, Show);
                                    let res = browser_google_login(http, &srv).await;
                                    let _ = enable_raw_mode();
                                    let _ = execute!(io::stdout(), Hide, EnableBracketedPaste);
                                    res
                                }
                                AuthMethod::PasteToken => match trimmed_non_empty(Some(&app.auth_input)) {
                                    Some(tok) => resolve_auth(http, &srv, Some(tok.to_string()), None, None).await,
                                    None => Err(anyhow::anyhow!("Paste a token before pressing Enter")),
                                },
                                AuthMethod::DevEmail => match trimmed_non_empty(Some(&app.auth_input)) {
                                    Some(email) => resolve_auth(http, &srv, None, Some(email.to_string()), None).await,
                                    None => Err(anyhow::anyhow!("Enter an email before pressing Enter")),
                                },
                            };
                            match auth_res {
                                Ok((tok, email)) => {
                                    app.server_url = srv.clone();
                                    app.token = tok.clone();
                                    app.token_server_url = Some(norm_srv);
                                    app.user_email = email.clone();
                                    renderer.commit("Sign In", &format!("{} on {}", email, srv))?;
                                    if app.new_team_name.trim().is_empty() {
                                        app.new_team_name = suggest_team_name_from_email(&email);
                                        app.new_team_slug = slugify_team_name(&app.new_team_name);
                                    }
                                    let api = Api::new(http.clone(), &srv, &tok);
                                    if let Some(code) = trimmed_non_empty(opts.invite_code.as_deref()) {
                                        if let Err(e) = redeem_invite_remote(&api, code).await {
                                            app.error_message = Some(format!("{:#}", e));
                                            continue;
                                        }
                                    }
                                    match fetch_user_teams(&api).await {
                                        Ok(teams) => {
                                            app.create_new_team = teams.is_empty();
                                            app.existing_teams = teams;
                                            app.selected_team_idx = 0;
                                            app.step = WizardStep::TeamChoice;
                                        }
                                        Err(e) => app.error_message = Some(format!("{:#}", e)),
                                    }
                                }
                                Err(e) => app.error_message = Some(format!("{:#}", e)),
                            }
                        }
                        code if matches!(app.auth_method, AuthMethod::PasteToken | AuthMethod::DevEmail) => {
                            edit_text_key(&mut app.auth_input, code, plain);
                        }
                        _ => {}
                    },

                    WizardStep::TeamChoice => match key.code {
                        KeyCode::Esc => app.step = WizardStep::ServerAndAuth,
                        KeyCode::Up => {
                            if app.create_new_team && !app.existing_teams.is_empty() {
                                app.create_new_team = false;
                                app.selected_team_idx = app.existing_teams.len() - 1;
                            } else if app.selected_team_idx > 0 {
                                app.selected_team_idx -= 1;
                            }
                        }
                        KeyCode::Down if !app.create_new_team => {
                            if app.selected_team_idx + 1 < app.existing_teams.len() {
                                app.selected_team_idx += 1;
                            } else {
                                app.create_new_team = true;
                            }
                        }
                        KeyCode::Enter => {
                            if app.create_new_team {
                                let slug = slugify_team_name(&app.new_team_name);
                                if app.new_team_name.trim().is_empty() || slug.is_empty() {
                                    app.error_message = Some("Enter a team name to continue".into());
                                } else {
                                    renderer.commit("Team", &format!("Create {} ({})", app.new_team_name.trim(), slug))?;
                                    app.new_team_slug = slug;
                                    app.skipped_ai_models_step = false;
                                    app.skipped_providers_step = false;
                                    app.reset_ai_models_cursor();
                                    app.step = WizardStep::AiModels;
                                }
                            } else if let Some(sel) = app.existing_teams.get(app.selected_team_idx) {
                                let api = Api::new(http.clone(), &app.server_url, &app.token);
                                let can_manage = sel.role.can_manage_team();
                                let keys_ready = fetch_team_models_ready(&api, sel.team.id).await;
                                let prov_count = fetch_team_providers_count(&api, sel.team.id).await;
                                renderer.commit("Team", &format!("{} ({})", sel.team.name, sel.team.slug))?;
                                app.skipped_ai_models_step = keys_ready || !can_manage;
                                if prov_count > 0 || !can_manage {
                                    app.install_github_provider = false;
                                    app.install_gitlab_provider = false;
                                    app.install_slack_provider = false;
                                    app.skipped_providers_step = true;
                                    app.skipped_provider_connect_step = true;
                                } else {
                                    app.skipped_providers_step = false;
                                }
                                app.reset_ai_models_cursor();
                                app.step = step_after_team(app);
                            } else {
                                app.skipped_ai_models_step = false;
                                app.skipped_providers_step = false;
                                app.reset_ai_models_cursor();
                                app.step = WizardStep::AiModels;
                            }
                        }
                        code if app.create_new_team => {
                            if edit_text_key(&mut app.new_team_name, code, plain) {
                                app.new_team_slug = slugify_team_name(&app.new_team_name);
                            }
                        }
                        _ => {}
                    },

                    WizardStep::AiModels if app.editing_model_provider.is_some() => match key.code {
                        KeyCode::Esc => app.cancel_editing_model_provider(),
                        KeyCode::Enter => {
                            if let Err(err) = app.commit_editing_model_provider() {
                                app.error_message = Some(err);
                            }
                        }
                        code => { edit_text_key(&mut app.model_provider_key_input, code, plain); }
                    },

                    WizardStep::AiModels if app.is_local_subscription_view() => {
                        let subs = app.ordered_local_subscriptions();
                        let api_row = subs.len();
                        let cont_row = subs.len() + 1;
                        let total_rows = subs.len() + 2;
                        match key.code {
                            KeyCode::Esc => app.step = WizardStep::ModeSelect,
                            KeyCode::Up | KeyCode::Char('k') => app.model_provider_cursor = wrap_cursor(app.model_provider_cursor, total_rows, false),
                            KeyCode::Down | KeyCode::Char('j') => app.model_provider_cursor = wrap_cursor(app.model_provider_cursor, total_rows, true),
                            KeyCode::Char(' ') if app.model_provider_cursor < subs.len() => {
                                let bin = subs[app.model_provider_cursor].0;
                                if app.selected_local_cli_harness.as_deref() == Some(bin) {
                                    app.clear_local_subscription();
                                } else {
                                    app.select_local_subscription(bin);
                                }
                            }
                            KeyCode::Enter if app.model_provider_cursor < subs.len() => {
                                let bin = subs[app.model_provider_cursor].0;
                                app.select_local_subscription(bin);
                                app.model_provider_cursor = cont_row;
                            }
                            KeyCode::Enter if app.model_provider_cursor == api_row => {
                                app.clear_local_subscription();
                                app.local_use_api_keys = true;
                                app.reset_ai_models_cursor();
                            }
                            KeyCode::Enter => match &app.selected_local_cli_harness {
                                Some(bin) => {
                                    renderer.commit("Subscription", &format!("Local CLI ({})", bin))?;
                                    app.model_role_cursor = 0;
                                    app.model_role_indices = [0, 0, 0, 0];
                                    app.step = WizardStep::ModelRoles;
                                }
                                None => {
                                    app.error_message = Some("Choose a CLI subscription above, or select 'Use an API key / OpenRouter / Ollama instead'.".to_string());
                                }
                            },
                            _ => {}
                        }
                    }

                    WizardStep::AiModels => {
                        let providers = &biome_core::model_defaults_catalog().providers;
                        let visible = app.visible_model_provider_indices();
                        let total_rows = visible.len() + 1;
                        let selected_idx = visible.get(app.model_provider_cursor).copied();
                        match key.code {
                            KeyCode::Esc => {
                                if app.local_mode && app.local_use_api_keys {
                                    let providers = &biome_core::model_defaults_catalog().providers;
                                    let has_env_api_key = providers.iter().enumerate().any(|(i, p)| {
                                        p.requires_api_key
                                            && app.model_provider_connections.get(i).is_some_and(ModelProviderConnection::is_connected)
                                    });
                                    if has_env_api_key {
                                        app.step = WizardStep::ModeSelect;
                                    } else {
                                        app.local_use_api_keys = false;
                                        app.apply_local_subscription_defaults();
                                    }
                                } else {
                                    app.step = if app.local_mode { WizardStep::ModeSelect } else { WizardStep::TeamChoice };
                                }
                            }
                            KeyCode::Up | KeyCode::Char('k') => app.model_provider_cursor = wrap_cursor(app.model_provider_cursor, total_rows, false),
                            KeyCode::Down | KeyCode::Char('j') => app.model_provider_cursor = wrap_cursor(app.model_provider_cursor, total_rows, true),
                            KeyCode::Char('d') | KeyCode::Backspace | KeyCode::Delete if selected_idx.is_some() => {
                                if let Some(idx) = selected_idx { app.disconnect_model_provider(idx); }
                            }
                            KeyCode::Char(' ') if selected_idx.is_some() => {
                                if let Some(idx) = selected_idx { app.toggle_model_provider_space(idx); }
                            }
                            KeyCode::Char('p') if selected_idx.is_some() => {
                                if let Some(idx) = selected_idx { app.start_editing_model_provider(idx); }
                            }
                            KeyCode::Enter if selected_idx.is_some() => {
                                if let Some(idx) = selected_idx {
                                    if providers.get(idx).is_some_and(|p| p.slug == "openrouter") {
                                        renderer.clear_active()?;
                                        let _ = disable_raw_mode();
                                        let _ = execute!(io::stdout(), DisableBracketedPaste, Show);
                                        let res = browser_openrouter_login(http).await;
                                        let _ = enable_raw_mode();
                                        let _ = execute!(io::stdout(), Hide, EnableBracketedPaste);
                                        match res {
                                            Ok(key) => {
                                                if let Some(slot) = app.model_provider_connections.get_mut(idx) {
                                                    *slot = ModelProviderConnection::OAuth(key);
                                                }
                                                app.model_provider_cursor = visible.len();
                                            }
                                            Err(e) => {
                                                app.error_message = Some(format!("{:#}", e));
                                            }
                                        }
                                    } else {
                                        app.start_editing_model_provider(idx);
                                    }
                                }
                            }
                            KeyCode::Enter => match app.validate_ai_models_continue() {
                                Err(msg) => {
                                    app.error_message = Some(msg);
                                }
                                Ok(labels) if labels.is_empty() => {
                                    renderer.commit("Model Providers", "Keeping team's current settings")?;
                                    app.step = if app.skipped_providers_step { WizardStep::Notifications } else { WizardStep::Providers };
                                }
                                Ok(labels) => {
                                    renderer.commit("Model Providers", &labels.join(", "))?;
                                    app.model_role_cursor = 0;
                                    app.model_role_indices = [0, 0, 0, 0];
                                    app.step = WizardStep::ModelRoles;
                                }
                            },
                            _ => {}
                        }
                    }

                    WizardStep::ModelRoles => {
                        let visible = app.visible_model_role_indices();
                        match key.code {
                            KeyCode::Esc => app.step = WizardStep::AiModels,
                            KeyCode::Up | KeyCode::Char('k') => app.model_role_cursor = app.model_role_cursor.saturating_sub(1),
                            KeyCode::Down | KeyCode::Char('j') => app.model_role_cursor = (app.model_role_cursor + 1).min(visible.len().saturating_sub(1)),
                            KeyCode::Left | KeyCode::Char('h') | KeyCode::Right | KeyCode::Char('l') => {
                                let r = visible[app.model_role_cursor.min(visible.len().saturating_sub(1))];
                                let len = app.role_model_options(MODEL_ROLES[r]).len();
                                if len > 1 {
                                    app.model_role_indices[r] = wrap_cursor(app.model_role_indices[r], len, matches!(key.code, KeyCode::Right | KeyCode::Char('l')));
                                }
                            }
                            KeyCode::Enter => {
                                let labels = ["Coordinator", "Scribe", "Worker", "Embeddings"];
                                let parts: Vec<String> = visible
                                    .iter()
                                    .map(|&i| {
                                        let role = MODEL_ROLES[i];
                                        let list = app.role_model_options(role);
                                        let disp = list.get(app.model_role_indices[i].min(list.len().saturating_sub(1))).map(|(_, d)| d.as_str()).unwrap_or("default");
                                        format!("{}: {}", labels[i], disp)
                                    })
                                    .collect();
                                renderer.commit("Models", &parts.join(" · "))?;
                                app.step = if app.skipped_providers_step { WizardStep::Notifications } else { WizardStep::Providers };
                            }
                            _ => {}
                        }
                    }

                    WizardStep::Providers => match key.code {
                        KeyCode::Esc => app.step = prev_step_before_providers(app),
                        KeyCode::Up | KeyCode::Char('k') => app.provider_cursor = app.provider_cursor.saturating_sub(1),
                        KeyCode::Down | KeyCode::Char('j') => app.provider_cursor = (app.provider_cursor + 1).min(2),
                        KeyCode::Char(' ') => match app.provider_cursor {
                            0 => app.install_github_provider = !app.install_github_provider,
                            1 => app.install_gitlab_provider = !app.install_gitlab_provider,
                            _ => app.install_slack_provider = !app.install_slack_provider,
                        },
                        KeyCode::Enter => {
                            let chosen: Vec<&str> = [
                                (app.install_github_provider, "GitHub"),
                                (app.install_gitlab_provider, "GitLab"),
                                (app.install_slack_provider, "Slack"),
                            ]
                            .into_iter()
                            .filter_map(|(on, name)| on.then_some(name))
                            .collect();
                            renderer.commit("Providers", &if chosen.is_empty() { "None".to_string() } else { chosen.join(", ") })?;
                            if app.install_github_provider || app.install_slack_provider {
                                app.connect_field = if app.install_github_provider { 0 } else { 1 };
                                app.skipped_provider_connect_step = false;
                                app.step = WizardStep::ProviderConnect;
                            } else {
                                app.skipped_provider_connect_step = true;
                                app.step = WizardStep::Notifications;
                            }
                        }
                        _ => {}
                    },

                    WizardStep::ProviderConnect => match key.code {
                        KeyCode::Esc => app.step = WizardStep::Providers,
                        KeyCode::Tab if app.install_github_provider && app.install_slack_provider => app.connect_field = 1 - app.connect_field,
                        KeyCode::Enter => {
                            let mut parts = Vec::new();
                            if !app.github_repo_input.trim().is_empty() { parts.push(format!("GitHub: {}", app.github_repo_input.trim())); }
                            if !app.slack_signing_secret_input.trim().is_empty() { parts.push("Slack secret saved".to_string()); }
                            renderer.commit("Connect Providers", &if parts.is_empty() { "Skipped (configure later)".to_string() } else { parts.join(" · ") })?;
                            app.step = WizardStep::Notifications;
                        }
                        code => {
                            if let Some(buf) = active_connect_buf(app) { edit_text_key(buf, code, plain); }
                        }
                    },

                    WizardStep::Notifications if app.notify_editing_url => match key.code {
                        KeyCode::Esc => {
                            app.notify_editing_url = false;
                            app.notify_channel = None;
                            app.notify_url_input.clear();
                        }
                        KeyCode::Enter => {
                            let raw = app.notify_url_input.trim().to_string();
                            if raw.is_empty() {
                                app.notify_editing_url = false;
                                app.notify_channel = None;
                            } else {
                                match crate::notify::validate_notify_url(&raw, !app.is_remote_server()) {
                                    Ok(valid_url) => {
                                        app.notify_url_input = valid_url;
                                        let label = match app.notify_channel.as_deref() {
                                            Some("slack") => "Slack webhook",
                                            Some("discord") => "Discord webhook",
                                            _ => "Custom webhook",
                                        };
                                        renderer.commit("Notifications", label)?;
                                        if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                            return Ok(());
                                        }
                                    }
                                    Err(e) => {
                                        app.error_message = Some(format!("{:#}", e));
                                    }
                                }
                            }
                        }
                        code => { edit_text_key(&mut app.notify_url_input, code, plain); }
                    },

                    WizardStep::Notifications => match key.code {
                        KeyCode::Esc => {
                            app.step = if !app.skipped_provider_connect_step && !app.skipped_providers_step {
                                WizardStep::ProviderConnect
                            } else if !app.skipped_providers_step {
                                WizardStep::Providers
                            } else {
                                prev_step_before_providers(app)
                            };
                        }
                        KeyCode::Up | KeyCode::Char('k') => app.notify_cursor = wrap_cursor(app.notify_cursor, NOTIFY_SETUP_CHOICES.len(), false),
                        KeyCode::Down | KeyCode::Char('j') => app.notify_cursor = wrap_cursor(app.notify_cursor, NOTIFY_SETUP_CHOICES.len(), true),
                        KeyCode::Enter => {
                            let choice = NOTIFY_SETUP_CHOICES[app.notify_cursor.min(NOTIFY_SETUP_CHOICES.len() - 1)].0;
                            match choice {
                                "ntfy" => {
                                    let topic = crate::notify::generate_ntfy_topic();
                                    let url = format!("https://ntfy.sh/{}", topic);
                                    app.notify_channel = Some("ntfy".to_string());
                                    app.notify_url_input = url.clone();
                                    renderer.commit("Notifications", &format!("Phone push ({})", url))?;
                                    if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                        return Ok(());
                                    }
                                }
                                "slack" | "discord" | "webhook" => {
                                    app.notify_channel = Some(choice.to_string());
                                    app.notify_url_input.clear();
                                    app.notify_editing_url = true;
                                }
                                _ => {
                                    app.notify_channel = None;
                                    app.notify_url_input.clear();
                                    renderer.commit("Notifications", "Skipped (configure later with `bio notify`)")?;
                                    if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                        return Ok(());
                                    }
                                }
                            }
                        }
                        _ => {}
                    },

                    WizardStep::AgentPlugins | WizardStep::Confirm => match key.code {
                        KeyCode::Esc => {
                            app.step = if !app.skipped_provider_connect_step && !app.skipped_providers_step {
                                WizardStep::ProviderConnect
                            } else if !app.skipped_providers_step {
                                WizardStep::Providers
                            } else {
                                prev_step_before_providers(app)
                            };
                        }
                        KeyCode::Up | KeyCode::Char('k') => app.agent_cursor = app.agent_cursor.saturating_sub(1),
                        KeyCode::Down | KeyCode::Char('j') if app.agent_cursor + 1 < app.agents.len() => {
                            app.agent_cursor += 1;
                        }
                        KeyCode::Char(' ') => {
                            if let Some(a) = app.agents.get_mut(app.agent_cursor) { a.selected = !a.selected; }
                        }
                        KeyCode::Char('p') => {
                            if let Some(a) = app.agents.get(app.agent_cursor) { app.preferred_harness = Some(a.harness.clone()); }
                        }
                        KeyCode::Enter => {
                            if finish_tui_setup(renderer, app, opts, cfg_path).await? {
                                return Ok(());
                            }
                        }
                        _ => {}
                    },
                }
            }
            _ => {}
        }
    }
}

async fn finish_tui_setup(
    renderer: &mut InlineRenderer,
    app: &mut WizardApp,
    opts: &SetupOptions,
    cfg_path: &Path,
) -> Result<bool> {
    let chosen_plugins: Vec<String> = app.agents.iter().filter(|a| a.selected).map(|a| a.harness.clone()).collect();

    let (model_provider_keys, coordinator_model, scribe_model, selected_worker_model, embedding_model) =
        if app.skipped_ai_models_step {
            (Vec::new(), None, None, None, None)
        } else {
            let keys = app.collect_model_provider_keys();
            if keys.is_empty() {
                (Vec::new(), None, None, None, None)
            } else {
                let cli_only_harness = (keys.len() == 1 && keys[0].0 == "cli")
                    .then(|| app.active_cli_harness().unwrap_or_else(|| "auto".to_string()));
                let resolve_cli_role = |role_idx: usize, role: &str| -> String {
                    let val = app.selected_role_model_value(role_idx);
                    if val == "default" {
                        if role == "coordinator" && app.local_mode {
                            return "default".to_string();
                        }
                        if let Some(ref h) = cli_only_harness {
                            let m = app.default_model_preview_for_role(role);
                            if !m.is_empty() && !m.eq_ignore_ascii_case("auto") {
                                return format!("cli/{}:{}", h, m);
                            }
                        }
                    }
                    val
                };
                let raw_worker = app.selected_role_model_value(2);
                let resolved_worker = if raw_worker == "default" {
                    let preview = app.default_model_preview_for_role("worker");
                    (!preview.eq_ignore_ascii_case("auto")).then_some(preview)
                } else if let Some(rest) = raw_worker.strip_prefix("cli/") {
                    rest.split_once(':').map(|(_, m)| m.to_string()).filter(|m| !m.is_empty())
                } else {
                    Some(raw_worker)
                };
                (
                    keys,
                    Some(resolve_cli_role(0, "coordinator")),
                    Some(resolve_cli_role(1, "scribe")),
                    resolved_worker,
                    Some(app.selected_role_model_value(3)),
                )
            }
        };
    let exec_opts = SetupOptions {
        server_url: Some(app.server_url.clone()), local_mode: app.local_mode, custom: opts.custom, local_port: app.local_port,
        local_data_dir: app.local_data_dir.clone(), token: Some(app.token.clone()), dev_email: None,
        team_slug: if app.create_new_team {
            Some(app.new_team_slug.trim().to_string())
        } else {
            app.existing_teams.get(app.selected_team_idx).map(|t| t.team.slug.clone())
        },
        team_name: app.create_new_team.then(|| app.new_team_name.trim().to_string()),
        invite_code: None, model_provider: None, model_api_key: None,
        model_provider_keys, coordinator_model, scribe_model, embedding_model,
        auto_join_domain: opts.auto_join_domain.clone(),
        install_github_provider: app.install_github_provider,
        install_gitlab_provider: app.install_gitlab_provider,
        install_slack_provider: app.install_slack_provider,
        github_repo: app.install_github_provider.then(|| trimmed_non_empty(Some(&app.github_repo_input)).map(str::to_string)).flatten(),
        slack_signing_secret: app.install_slack_provider.then(|| trimmed_non_empty(Some(&app.slack_signing_secret_input)).map(str::to_string)).flatten(),
        plugins: if chosen_plugins.is_empty() { vec!["none".to_string()] } else { chosen_plugins },
        preferred_harness: app.preferred_harness.clone(),
        worker_model: selected_worker_model.or_else(|| trimmed_non_empty(Some(&app.worker_model_input)).map(str::to_string)),
        notify_channel: app.notify_channel.clone(),
        notify_url: trimmed_non_empty(Some(&app.notify_url_input)).map(str::to_string),
        plugin_root_override: opts.plugin_root_override.clone(),
        config_path_override: Some(cfg_path.to_path_buf()),
        home_override: opts.home_override.clone(),
        start_daemon: opts.start_daemon,
        with_router: opts.with_router,
        non_interactive: true,
    };
    if app.local_mode && opts.with_router {
        let _ = renderer.print_status("Setting up local Gemma 4 E2B router (downloads 3.2 GB GGUF + llama-server if not cached)...");
    }
    match execute_non_interactive_setup(exec_opts).await {
        Ok(res) => {
            renderer.print_finish(&res)?;
            app.result = Some(res);
            Ok(true)
        }
        Err(e) => {
            app.error_message = Some(format!("{:#}", e));
            Ok(false)
        }
    }
}

async fn resolve_auth(
    http: &reqwest::Client,
    server: &str,
    token_opt: Option<String>,
    dev_email_opt: Option<String>,
    local_login_secret: Option<&str>,
) -> Result<(String, String)> {
    if let Some(tok) = token_opt.filter(|t| !t.trim().is_empty()) {
        let resp = http.get(format!("{}/api/v1/me", server)).bearer_auth(&tok).send().await.context("failed connecting to Biome server")?;
        if !resp.status().is_success() {
            bail!("token authentication failed (HTTP {})", resp.status());
        }
        let me: biome_core::User = resp.json().await?;
        return Ok((tok, me.email));
    }
    if let Some(email) = dev_email_opt.filter(|e| !e.trim().is_empty()) {
        let local_client;
        let client = if local_login_secret.is_some() {
            local_client = local_http_client();
            &local_client
        } else {
            http
        };
        let mut req = client
            .post(format!("{}/auth/dev/login", server))
            .json(&DevLoginRequest { email, display_name: None, google_sub: None, cli_session: None });
        if let Some(sec) = local_login_secret {
            req = req.header("X-Biome-Local-Secret", sec);
        }
        let resp = req.send().await.context("failed connecting to Biome server")?;
        let auth: AuthResponse = check_resp_ctx(resp, "login failed").await?.json().await?;
        return Ok((auth.token, auth.user.email));
    }
    bail!("provide a valid Bearer token or --dev-email (or sign in via {}/auth/google/login)", server)
}

async fn get_json_opt(api: &Api, path: &str) -> Option<Value> {
    let resp = api.get(path).await.ok()?;
    resp.status().is_success().then_some(resp)?.json().await.ok()
}

async fn fetch_user_teams(api: &Api) -> Result<Vec<TeamWithRole>> {
    let resp = api.get("/api/v1/teams").await?;
    if !resp.status().is_success() {
        bail!("failed fetching teams (HTTP {})", resp.status());
    }
    let body: Value = resp.json().await?;
    Ok(serde_json::from_value(body.get("teams").cloned().unwrap_or(json!([])))?)
}

async fn create_team_remote(api: &Api, slug: &str, name: &str) -> Result<Team> {
    let resp = api
        .post("/api/v1/teams", &CreateTeamRequest {
            slug: slug.to_string(),
            name: name.to_string(),
            description: Some("Created via Biome setup wizard".to_string()),
        })
        .await?;
    Ok(check_resp_ctx(resp, &format!("failed creating team `{}`", slug)).await?.json().await?)
}

async fn fetch_team_providers_count(api: &Api, team_id: Uuid) -> usize {
    get_json_opt(api, &format!("/api/v1/teams/{}/providers", team_id))
        .await
        .and_then(|b| b.get("providers").and_then(Value::as_array).map(Vec::len))
        .unwrap_or(0)
}

async fn fetch_team_models_ready(api: &Api, team_id: Uuid) -> bool {
    get_json_opt(api, &format!("/api/v1/teams/{}/settings", team_id))
        .await
        .and_then(|b| b.pointer("/models/all_keys_ready").and_then(Value::as_bool))
        .unwrap_or(false)
}

async fn redeem_invite_remote(api: &Api, code: &str) -> Result<(Team, String)> {
    let resp = api.post("/api/v1/teams/join", &JoinTeamInviteRequest { code: code.to_string() }).await?;
    let body: Value = check_resp_ctx(resp, &format!("failed joining team with invite `{}`", code)).await?.json().await?;
    let team: Team = serde_json::from_value(body.get("team").cloned().ok_or_else(|| anyhow::anyhow!("missing `team` in invite join response"))?)?;
    Ok((team, body.get("role").and_then(Value::as_str).unwrap_or("member").to_string()))
}

async fn upsert_secret_remote(api: &Api, team_id: Uuid, name: &str, value: &str, description: Option<&str>) -> Result<()> {
    let resp = api
        .post(&format!("/api/v1/teams/{}/secrets", team_id), &UpsertTeamSecretRequest {
            name: name.to_string(), value: value.to_string(), description: description.map(str::to_string),
        })
        .await?;
    check_resp_ctx(resp, &format!("failed saving secret `{}`", name)).await?;
    Ok(())
}

async fn update_team_settings_remote(api: &Api, team_id: Uuid, req: &UpdateTeamSettingsRequest) -> Result<()> {
    check_resp_ctx(api.put(&format!("/api/v1/teams/{}/settings", team_id), req).await?, "failed updating team settings").await?;
    Ok(())
}

async fn connect_github_repo_remote(api: &Api, team_id: Uuid, provider_slug: &str, repo: &str) -> Result<()> {
    let gh_token = std::env::var("GITHUB_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::process::Command::new("gh")
                .args(["auth", "token"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let mut params = HashMap::new();
    params.insert("repo".to_string(), repo.to_string());
    let resp = api
        .post(&format!("/api/v1/teams/{}/providers/{}/connect", team_id, provider_slug), &json!({
            "params": params, "auth_token": gh_token,
            "save_auth_token": provider_slug == "github-poll", "manual": gh_token.is_none(),
        }))
        .await?;
    check_resp_ctx(resp, &format!("failed connecting github repo `{}`", repo)).await?;
    Ok(())
}

async fn apply_provider_yaml(api: &Api, team_id: Uuid, yaml: &str) -> Result<ProviderRecord> {
    let resp = api.post(&format!("/api/v1/teams/{}/providers", team_id), &UpsertYamlSpecRequest { yaml: yaml.to_string(), enabled: true }).await?;
    Ok(check_resp_ctx(resp, "failed installing provider").await?.json().await?)
}

fn load_config_from(path: &Path) -> Result<CliConfig> {
    if !path.exists() { return Ok(CliConfig::default()); }
    Ok(toml::from_str(&std::fs::read_to_string(path)?)?)
}

fn save_config_to(path: &Path, cfg: &CliConfig) -> Result<()> {
    cfg.save_to(path)
}
