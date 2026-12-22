use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RepoBiomeConfig {
    #[serde(default)] pub server_url: Option<String>,
    #[serde(default)] pub team_id: Option<Uuid>,
    #[serde(default)] pub team_slug: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ServerProfile {
    #[serde(default)] pub token: Option<String>,
    #[serde(default)] pub user_email: Option<String>,
    #[serde(default)] pub default_team_id: Option<Uuid>,
    #[serde(default)] pub connected_teams: Vec<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CliConfig {
    pub server_url: Option<String>,
    pub token: Option<String>,
    pub default_team_id: Option<Uuid>,
    #[serde(default)] pub connected_teams: Vec<Uuid>,
    #[serde(default)] pub workspace_teams: HashMap<String, Uuid>,
    #[serde(default)] pub servers: HashMap<String, ServerProfile>,
    pub user_email: Option<String>,
    #[serde(default)] pub preferred_harness: Option<String>,
    #[serde(default)] pub worker_model: Option<String>,
    #[serde(default)] pub worker_permissions: Option<String>,
    #[serde(default)] pub desktop_notifications: Option<bool>,
    #[serde(default)] pub worker_skill_sources: Vec<biome_core::WorkerSkillSource>,
    #[serde(default)] pub current_session_key: Option<String>,
    #[serde(default)] pub workspace_sessions: HashMap<String, String>,
    #[serde(default)] pub session_event_cursors: HashMap<String, String>,
    #[serde(default)] pub session_recalled_items: HashMap<String, Vec<Uuid>>,
    #[serde(default)] pub auto_download_attachments: Option<bool>,
    #[serde(default)] pub inbox_dir: Option<PathBuf>,
    #[serde(default)] pub max_auto_download_bytes: Option<i64>,
}

pub fn normalize_server_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

pub fn normalize_user_server_input(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let host_part = lower.split(['/', '?', '#']).next().unwrap_or("");
    let is_loopback = host_part == "localhost"
        || host_part.starts_with("localhost:")
        || host_part == "127.0.0.1"
        || host_part.starts_with("127.0.0.1:")
        || host_part == "[::1]"
        || host_part.starts_with("[::1]:");
    if is_loopback {
        format!("http://{}", trimmed)
    } else {
        format!("https://{}", trimmed)
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn strip_scheme(lower: &str) -> &str {
    lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")).unwrap_or(lower)
}

fn read_repo_config(dir: &Path) -> Option<RepoBiomeConfig> {
    let file = dir.join(".biome.toml");
    file.is_file().then(|| std::fs::read_to_string(&file).ok()).flatten().and_then(|t| toml::from_str(&t).ok())
}

fn walk_ancestors<T>(cwd: Option<&Path>, f: impl Fn(&Path) -> Option<T>) -> Option<T> {
    let owned_cwd;
    let mut cursor = Some(match cwd {
        Some(p) => p,
        None => {
            owned_cwd = std::env::current_dir().ok()?;
            owned_cwd.as_path()
        }
    });
    while let Some(dir) = cursor {
        if let Some(found) = f(dir) { return Some(found); }
        cursor = dir.parent();
    }
    None
}

impl CliConfig {
    pub fn config_path() -> PathBuf {
        non_empty_env("BIOME_CONFIG_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("biome").join("config.toml"))
    }

    pub fn load() -> Result<Self> {
        let path = Self::config_path();
        if !path.exists() { return Ok(Self::default()); }
        let text = std::fs::read_to_string(&path).with_context(|| format!("failed reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("failed parsing {}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            let existed = parent.exists();
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            if !existed || parent.file_name().and_then(|n| n.to_str()) == Some("biome") {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let body = toml::to_string_pretty(self)?;
        let tmp = path.with_extension(format!("toml.tmp.{}.{}", std::process::id(), Uuid::new_v4()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let res = (|| -> std::io::Result<()> {
            let mut f = opts.open(&tmp)?;
            f.write_all(body.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn effective_auto_download_attachments(&self) -> bool {
        if let Some(raw) = non_empty_env("BIOME_AUTO_DOWNLOAD_ATTACHMENTS") {
            match raw.to_ascii_lowercase().as_str() {
                "0" | "false" | "no" | "off" => return false,
                "1" | "true" | "yes" | "on" => return true,
                _ => {}
            }
        }
        self.auto_download_attachments.unwrap_or(true)
    }

    pub fn effective_desktop_notifications(&self) -> bool {
        if let Some(raw) = non_empty_env("BIOME_DESKTOP_NOTIFICATIONS") {
            match raw.to_ascii_lowercase().as_str() {
                "0" | "false" | "no" | "off" => return false,
                "1" | "true" | "yes" | "on" => return true,
                _ => {}
            }
        }
        self.desktop_notifications.unwrap_or(true)
    }

    pub fn effective_auto_recall(&self) -> bool {
        if let Some(raw) = non_empty_env("BIOME_AUTO_RECALL") {
            match raw.to_ascii_lowercase().as_str() {
                "0" | "false" | "no" | "off" => return false,
                "1" | "true" | "yes" | "on" => return true,
                _ => {}
            }
        }
        true
    }

    pub fn recalled_items_for_session(&self, session_key: &str) -> Vec<Uuid> {
        self.session_recalled_items.get(session_key).cloned().unwrap_or_default()
    }

    pub fn record_recalled_items(&mut self, session_key: &str, ids: &[Uuid]) {
        if session_key.trim().is_empty() || ids.is_empty() {
            return;
        }
        let entry = self.session_recalled_items.entry(session_key.to_string()).or_default();
        for id in ids {
            if !entry.contains(id) {
                entry.push(*id);
            }
        }
        if entry.len() > 64 {
            let excess = entry.len() - 64;
            entry.drain(0..excess);
        }
        if self.session_recalled_items.len() > 128 {
            let drop_keys: Vec<String> = self
                .session_recalled_items
                .keys()
                .filter(|k| k.as_str() != session_key)
                .take(self.session_recalled_items.len() - 128)
                .cloned()
                .collect();
            for k in drop_keys {
                self.session_recalled_items.remove(&k);
            }
        }
    }

    pub fn effective_inbox_dir(&self) -> PathBuf {
        non_empty_env("BIOME_INBOX_DIR")
            .map(PathBuf::from)
            .or_else(|| self.inbox_dir.clone())
            .unwrap_or_else(|| dirs::data_local_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")).join("biome").join("inbox"))
    }

    pub fn effective_max_auto_download_bytes(&self) -> i64 {
        self.max_auto_download_bytes.filter(|v| *v > 0).unwrap_or(25 * 1024 * 1024)
    }

    pub fn effective_server(&self, override_url: Option<String>) -> String {
        self.effective_server_for_dir(override_url, None)
    }

    pub fn resolve_trusted_pinned_server(&self, cwd: Option<&Path>) -> Option<(String, PathBuf)> {
        self.resolve_pinned_server(cwd).and_then(|(u, dir)| {
            let norm = normalize_server_url(&u);
            let known = self.servers.contains_key(&norm)
                || self.server_url.as_deref().map(normalize_server_url).as_deref() == Some(norm.as_str());
            known.then_some((norm, dir))
        })
    }

    pub fn effective_server_for_dir(&self, override_url: Option<String>, cwd: Option<&Path>) -> String {
        let trusted_pinned = self.resolve_trusted_pinned_server(cwd).map(|(u, _)| u);
        override_url
            .map(|s| normalize_server_url(&s))
            .filter(|s| !s.is_empty())
            .or(trusted_pinned)
            .or_else(|| self.server_url.as_deref().map(normalize_server_url).filter(|s| !s.is_empty()))
            .or_else(|| {
                let data_dir = crate::local::default_local_data_dir();
                (should_probe_local_data_dir() && has_local_biome_state(&data_dir))
                    .then(|| crate::local::local_server_url(crate::local::DEFAULT_LOCAL_PORT))
            })
            .unwrap_or_else(|| "http://127.0.0.1:8080".to_string())
    }

    pub fn require_token_for_server(&self, server_url: &str, override_token: Option<String>) -> Result<String> {
        if let Some(t) = override_token.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            return Ok(t);
        }
        let norm = normalize_server_url(server_url);
        if let Some(t) = self.servers.get(&norm).and_then(|p| p.token.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(t.to_string());
        }
        if self.server_url.as_deref().map(normalize_server_url).map(|u| u == norm).unwrap_or(false) {
            if let Some(t) = self.token.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return Ok(t.to_string());
            }
        }
        let cfg_path = Self::config_path();
        if !cfg_path.exists() {
            let local_dir = crate::local::default_local_data_dir();
            let probe_local = should_probe_local_data_dir();
            if probe_local && has_local_biome_state(&local_dir) {
                let local_url = crate::local::local_server_url(crate::local::DEFAULT_LOCAL_PORT);
                return Err(anyhow::anyhow!(
                    "Biome config `{}` is not accessible, but local Biome state exists in `{}` (`{}`). You are likely running inside a sandbox that hides ~/.config or blocks localhost — rerun this command outside the sandbox, or pass `--server` and `--token` / `BIOME_CONFIG_PATH`",
                    cfg_path.display(),
                    local_dir.display(),
                    local_url
                ));
            }
            if (probe_local && has_biome_data_dir_state(&local_dir))
                || (is_config_parent_empty(&cfg_path) && in_agent_harness_env())
            {
                return Err(anyhow::anyhow!(
                    "Biome config `{}` is not accessible (its parent config directory appears hidden or empty, which happens inside a terminal sandbox). Rerun this command outside the sandbox, or run `bio auth login --server {}` / `bio setup` if Biome is not yet configured",
                    cfg_path.display(),
                    norm
                ));
            }
        }
        Err(anyhow::anyhow!("not logged in to `{}`; run `bio auth login --server {}` or `bio setup` first", norm, norm))
    }

    fn apply_active_profile(&mut self, server_url: Option<String>, prof: ServerProfile) {
        self.server_url = server_url;
        self.token = prof.token;
        self.user_email = prof.user_email;
        self.default_team_id = prof.default_team_id;
        self.connected_teams = prof.connected_teams;
    }

    pub fn sync_active_to_servers_map(&mut self) {
        if let Some(srv) = self.server_url.as_deref().map(normalize_server_url).filter(|s| !s.is_empty()) {
            self.servers.insert(srv, ServerProfile {
                token: self.token.clone(),
                user_email: self.user_email.clone(),
                default_team_id: self.default_team_id,
                connected_teams: self.connected_teams.clone(),
            });
        }
    }

    pub fn save_server_profile(
        &mut self,
        server_url: &str,
        token: Option<String>,
        user_email: Option<String>,
        default_team_id: Option<Uuid>,
        connected_teams: Option<Vec<Uuid>>,
    ) {
        self.sync_active_to_servers_map();
        let norm = normalize_server_url(server_url);
        let existing = self.servers.get(&norm).cloned().unwrap_or_default();
        let next_team = default_team_id.or(existing.default_team_id);
        let profile = ServerProfile {
            token: token.or(existing.token),
            user_email: user_email.or(existing.user_email),
            default_team_id: next_team,
            connected_teams: connected_teams.unwrap_or_else(|| {
                if !existing.connected_teams.is_empty() { existing.connected_teams } else { next_team.into_iter().collect() }
            }),
        };
        self.servers.insert(norm.clone(), profile.clone());
        self.apply_active_profile(Some(norm), profile);
    }

    pub fn find_server_key(&self, query: &str) -> Option<String> {
        let norm = normalize_server_url(query);
        if self.servers.contains_key(&norm) { return Some(norm); }
        let lower = norm.to_lowercase();
        let stripped = strip_scheme(&lower);
        let mut keys: Vec<&String> = self.servers.keys().collect();
        keys.sort();
        if let Some(exact) = keys.iter().find(|k| strip_scheme(&k.to_lowercase()) == stripped) {
            return Some((*exact).clone());
        }
        let matches: Vec<&String> = keys.into_iter().filter(|k| k.to_lowercase().contains(&lower)).collect();
        (matches.len() == 1).then(|| matches[0].clone())
    }

    pub fn switch_server(&mut self, query: &str) -> Result<(String, ServerProfile)> {
        self.sync_active_to_servers_map();
        let key = self.find_server_key(query).ok_or_else(|| {
            anyhow::anyhow!("no saved server matching `{}`; run `bio server list` to see configured servers", query)
        })?;
        let profile = self.servers.get(&key).cloned().unwrap_or_default();
        self.apply_active_profile(Some(key.clone()), profile.clone());
        Ok((key, profile))
    }

    pub fn remove_server(&mut self, query: &str) -> Option<String> {
        self.sync_active_to_servers_map();
        let key = self.find_server_key(query)?;
        self.servers.remove(&key);
        if self.server_url.as_deref().map(normalize_server_url).as_deref() == Some(key.as_str()) {
            let (next_url, next_prof) = self.servers.iter().next()
                .map(|(k, v)| (Some(k.clone()), v.clone()))
                .unwrap_or((None, ServerProfile::default()));
            self.apply_active_profile(next_url, next_prof);
        }
        Some(key)
    }

    fn resolve_pinned_server(&self, cwd: Option<&Path>) -> Option<(String, PathBuf)> {
        walk_ancestors(cwd, |dir| {
            let url = read_repo_config(dir)?.server_url.as_deref().map(normalize_server_url).filter(|s| !s.is_empty())?;
            Some((url, dir.to_path_buf()))
        })
    }

    pub fn record_active_session(&mut self, session_key: &str, cwd: Option<&str>) {
        let key = session_key.trim();
        if key.is_empty() { return; }
        self.current_session_key = Some(key.to_string());
        if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
            self.workspace_sessions.insert(normalize_dir_key(dir), key.to_string());
        }
    }

    pub fn resolve_session_key(&self, explicit: Option<String>) -> Option<String> {
        if let Some(s) = explicit.map(|v| v.trim().to_string()).filter(|s| !s.is_empty()) { return Some(s); }
        for env_key in ["BIOME_SESSION_KEY", "ANTIGRAVITY_CONVERSATION_ID", "CLAUDE_SESSION_ID", "CONVERSATION_ID"] {
            if let Some(val) = non_empty_env(env_key) { return Some(val); }
        }
        walk_ancestors(None, |dir| {
            self.workspace_sessions.get(&normalize_dir_key(&dir.to_string_lossy())).filter(|s| !s.trim().is_empty()).cloned()
        })
        .or_else(|| self.current_session_key.clone().filter(|s| !s.trim().is_empty()))
    }

    pub fn set_active_team(&mut self, team_id: Uuid) {
        self.default_team_id = Some(team_id);
        self.connected_teams = vec![team_id];
        self.sync_active_to_servers_map();
    }

    pub fn connect_team(&mut self, team_id: Uuid) {
        if self.default_team_id.is_none() {
            self.default_team_id = Some(team_id);
        } else if let Some(def) = self.default_team_id {
            if self.connected_teams.is_empty() { self.connected_teams.push(def); }
        }
        if !self.connected_teams.contains(&team_id) { self.connected_teams.push(team_id); }
        self.sync_active_to_servers_map();
    }

    pub fn disconnect_team(&mut self, team_id: Uuid) {
        self.connected_teams.retain(|t| t != &team_id);
        self.sync_active_to_servers_map();
    }

    pub fn pin_workspace_team(&mut self, dir: &Path, team_id: Uuid) {
        self.workspace_teams.insert(normalize_dir_key(&dir.to_string_lossy()), team_id);
    }

    pub fn unpin_workspace_team(&mut self, dir: &Path) -> bool {
        self.workspace_teams.remove(&normalize_dir_key(&dir.to_string_lossy())).is_some()
    }

    pub fn write_repo_biome_file(dir: &Path, server_url: Option<&str>, team_id: Uuid, team_slug: Option<&str>) -> Result<PathBuf> {
        let path = dir.join(".biome.toml");
        let rec = RepoBiomeConfig {
            server_url: server_url.map(normalize_server_url).filter(|s| !s.is_empty()),
            team_id: Some(team_id),
            team_slug: team_slug.map(str::to_string),
        };
        std::fs::write(&path, toml::to_string_pretty(&rec)?)?;
        Ok(path)
    }

    pub fn remove_repo_biome_file(dir: &Path) -> Result<bool> {
        let path = dir.join(".biome.toml");
        if path.exists() { std::fs::remove_file(&path)?; Ok(true) } else { Ok(false) }
    }

    pub fn resolve_pinned_team(&self, cwd: Option<&Path>) -> Option<(Uuid, &'static str, PathBuf)> {
        if let Some(pin) = walk_ancestors(cwd, |dir| {
            self.workspace_teams
                .get(&normalize_dir_key(&dir.to_string_lossy()))
                .map(|&id| (id, "workspace_pin", dir.to_path_buf()))
        }) {
            return Some(pin);
        }
        walk_ancestors(cwd, |dir| {
            let id = read_repo_config(dir).and_then(|c| c.team_id)?;
            let is_known = self.default_team_id == Some(id)
                || self.connected_teams.contains(&id)
                || self.workspace_teams.values().any(|&v| v == id)
                || self.servers.values().any(|s| s.default_team_id == Some(id) || s.connected_teams.contains(&id));
            if is_known {
                Some((id, "repo_file", dir.to_path_buf()))
            } else {
                None
            }
        })
    }

    pub fn effective_event_teams(&self, cwd: Option<&Path>) -> Vec<Uuid> {
        if let Some((pinned, _, _)) = self.resolve_pinned_team(cwd) { return vec![pinned]; }
        if !self.connected_teams.is_empty() { return self.connected_teams.clone(); }
        self.default_team_id.into_iter().collect()
    }
}

fn normalize_dir_key(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() { "/".to_string() } else { trimmed.to_string() }
}

fn should_probe_local_data_dir() -> bool {
    non_empty_env("BIOME_CONFIG_PATH").is_none() || non_empty_env("BIOME_LOCAL_DATA_DIR").is_some()
}

fn has_local_biome_state(local_dir: &Path) -> bool {
    local_dir.join("local_secret.key").is_file()
        || local_dir.join("server.pid").is_file()
        || local_dir.join("metadata.json").is_file()
}

fn has_biome_data_dir_state(local_dir: &Path) -> bool {
    if has_local_biome_state(local_dir) {
        return true;
    }
    local_dir.parent().is_some_and(|base| {
        base.join("daemon.pid").is_file() || base.join("daemon.log").is_file()
    })
}

fn is_config_parent_empty(config_path: &Path) -> bool {
    let Some(biome_dir) = config_path.parent() else { return false };
    let target = if biome_dir.exists() {
        biome_dir
    } else if let Some(parent) = biome_dir.parent() {
        parent
    } else {
        return false;
    };
    let Ok(mut entries) = std::fs::read_dir(target) else { return false };
    entries.next().is_none()
}

fn in_agent_harness_env() -> bool {
    [
        "ANTIGRAVITY_CONVERSATION_ID",
        "ANTIGRAVITY_LS_ADDRESS",
        "CLAUDE_SESSION_ID",
        "CODEX_SANDBOX",
        "CODEX_THREAD_ID",
        "BIOME_SESSION_KEY",
    ]
    .iter()
    .any(|k| non_empty_env(k).is_some())
}
