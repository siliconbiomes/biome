use biome_core::{sha256_hex, validate_skill_name, WorkerSkillSource};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};
use tracing::warn;

const MAX_SKILLS_TOTAL: usize = 64;
const MAX_SKILL_SOURCES: usize = 32;
const MAX_SKILL_FILE_BYTES: u64 = 64 * 1024;
const MAX_INLINE_SKILL_BYTES: usize = 16 * 1024;
const MAX_TOTAL_PROMPT_BYTES: usize = 48 * 1024;
const GIT_SYNC_TIMEOUT_SECS: u64 = 60;
const GIT_CACHE_TTL_SECS: u64 = 300;
const MAX_TEAM_SKILL_SOURCES: usize = 16;

const SCRUBBED_GIT_ENV_VARS: &[&str] = &[
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_PROXY_COMMAND",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SSH_AUTH_SOCK",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "NO_PROXY",
    "no_proxy",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSkill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub source: String,
    #[serde(skip_serializing)]
    pub body: String,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedWorkerSkills {
    pub skills: Vec<DiscoveredSkill>,
    pub skill_dirs: Vec<PathBuf>,
    pub missing_skills: Vec<String>,
    pub pinned: bool,
}

fn repo_sync_lock(dest: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 256 {
        guard.retain(|_, v| Arc::strong_count(v) > 1);
    }
    guard
        .entry(dest.to_path_buf())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        if let Some(home) = dirs::home_dir().or_else(|| std::env::var_os("HOME").map(PathBuf::from)) {
            let rest = trimmed.strip_prefix('~').unwrap_or("").trim_start_matches(['/', '\\']);
            return if rest.is_empty() { home } else { home.join(rest) };
        }
    }
    PathBuf::from(trimmed)
}

pub fn biome_config_path() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("BIOME_CONFIG_PATH") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    dirs::config_dir()
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|d| d.join("biome").join("config.toml"))
}

pub fn is_sensitive_dir_path(path: &Path) -> bool {
    let mut norm_segs: Vec<String> = Vec::new();
    let mut is_abs = false;
    for comp in path.components() {
        match comp {
            Component::RootDir => is_abs = true,
            Component::Normal(seg) => norm_segs.push(seg.to_string_lossy().to_ascii_lowercase()),
            _ => {}
        }
    }
    if is_abs {
        let first = norm_segs.first().map(String::as_str).unwrap_or("");
        let second = norm_segs.get(1).map(String::as_str).unwrap_or("");
        let third = norm_segs.get(2).map(String::as_str).unwrap_or("");
        if matches!(first, "etc" | "proc" | "sys" | "dev" | "root") {
            return true;
        }
        if first == "private" && matches!(second, "etc" | "var") {
            return true;
        }
        if (first == "run" && second == "secrets") || (first == "var" && second == "run" && third == "secrets") {
            return true;
        }
    }
    for (idx, seg) in norm_segs.iter().enumerate() {
        if matches!(
            seg.as_str(),
            ".ssh" | ".aws" | ".gnupg" | ".kube" | ".docker" | ".azure" | ".netrc" | ".git-credentials"
        ) {
            return true;
        }
        if seg == ".config" {
            let next = norm_segs.get(idx + 1).map(String::as_str).unwrap_or("");
            if matches!(next, "gcloud" | "gh") {
                return true;
            }
            if next == "biome" && norm_segs.get(idx + 2).map(String::as_str) != Some("skills") {
                return true;
            }
        }
    }
    false
}

pub fn validate_skills_dir_syntax(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err("skills directory path is empty or contains invalid characters".into());
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(format!("skills directory `{}` cannot contain `..` traversal", trimmed));
    }
    let expanded = expand_tilde_path(trimmed);
    if is_sensitive_dir_path(&expanded) {
        return Err(format!("skills directory `{}` points to a restricted location", trimmed));
    }
    Ok(expanded)
}

pub fn validate_skills_dir_path(raw: &str) -> Result<PathBuf, String> {
    let expanded = validate_skills_dir_syntax(raw)?;
    let canon = std::fs::canonicalize(&expanded)
        .map_err(|_| format!("skills directory `{}` does not exist", expanded.display()))?;
    if !canon.is_dir() {
        return Err(format!("skills path `{}` is not a directory", canon.display()));
    }
    if is_sensitive_dir_path(&canon) {
        return Err(format!("skills directory `{}` resolves to a restricted location", canon.display()));
    }
    Ok(canon)
}

pub fn validate_git_ref(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.ends_with(".lock")
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(format!("invalid git ref `{}`", raw));
    }
    Ok(trimmed.to_string())
}

pub fn validate_skills_subdir(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || Path::new(trimmed).is_absolute()
        || trimmed.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("invalid skills subdir `{}`", raw));
    }
    Ok(trimmed.to_string())
}

fn looks_like_numeric_ipv4(host: &str) -> bool {
    let trimmed = host.trim_end_matches('.');
    !trimmed.is_empty()
        && trimmed.split('.').all(|part| {
            !part.is_empty()
                && (part.bytes().all(|b| b.is_ascii_digit())
                    || part
                        .strip_prefix("0x")
                        .or_else(|| part.strip_prefix("0X"))
                        .is_some_and(|hex_part| !hex_part.is_empty() && hex_part.bytes().all(|b| b.is_ascii_hexdigit())))
        })
}

fn is_disallowed_git_host(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty()
        || lower.starts_with('-')
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower == "metadata.google.internal"
        || lower.ends_with(".internal")
    {
        return true;
    }
    if let Ok(ip) = lower.trim_matches(|c| c == '[' || c == ']').parse::<std::net::IpAddr>() {
        return crate::is_blocked_ip(ip, false);
    }
    if looks_like_numeric_ipv4(&lower) {
        return true;
    }
    false
}

fn is_scp_git_url(s: &str) -> bool {
    if s.contains("://") {
        return false;
    }
    let Some((user_host, repo_path)) = s.split_once(':') else {
        return false;
    };
    let Some((user, host)) = user_host.split_once('@') else {
        return false;
    };
    !user.is_empty()
        && !host.is_empty()
        && !repo_path.is_empty()
        && !user.contains('/')
        && !host.contains('/')
        && !repo_path.starts_with('/')
}

fn split_git_url_and_fragment(raw: &str) -> (&str, Option<&str>) {
    match raw.trim().split_once('#') {
        Some((u, f)) if !f.trim().is_empty() => (u.trim(), Some(f.trim())),
        _ => (raw.trim(), None),
    }
}

pub fn validate_skills_git_url(raw: &str, allow_local_file: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid git repository URL `{}`", raw));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.starts_with("fd::") {
        return Err("unsupported git transport protocol".into());
    }
    if is_scp_git_url(trimmed) {
        if !allow_local_file {
            return Err("SSH git URLs are only permitted in local mode; use https:// for shared servers".into());
        }
        let (user_host, repo_path) = trimmed.split_once(':').unwrap();
        let (user, host) = user_host.split_once('@').unwrap();
        if user.starts_with('-')
            || host.starts_with('-')
            || repo_path.starts_with('-')
            || repo_path.starts_with(':')
            || repo_path.contains("::")
            || !user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            || !repo_path.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
            || is_disallowed_git_host(host)
            || repo_path.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
        {
            return Err(format!("invalid SSH git URL `{}`", trimmed));
        }
        return Ok(trimmed.to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| format!("invalid git repository URL `{}`", trimmed))?;
    match parsed.scheme() {
        "https" => {
            if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some() {
                return Err("git HTTPS URL cannot contain embedded credentials or unstripped fragments".into());
            }
            if !allow_local_file && parsed.port_or_known_default() != Some(443) {
                return Err("git HTTPS URL must use port 443".into());
            }
            let host = parsed.host_str().ok_or_else(|| "git URL missing host".to_string())?;
            if is_disallowed_git_host(host) {
                return Err(format!("git host `{}` is not allowed", host));
            }
            if parsed.path().trim_matches('/').is_empty() {
                return Err("git URL must include a repository path".into());
            }
            Ok(parsed.as_str().to_string())
        }
        "ssh" if allow_local_file => {
            let user = parsed.username();
            let host = parsed.host_str().ok_or_else(|| "git SSH URL missing host".to_string())?;
            if parsed.password().is_some()
                || user.starts_with('-')
                || host.starts_with('-')
                || (!user.is_empty() && !user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
                || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err("invalid git SSH URL credentials or parameters".into());
            }
            if is_disallowed_git_host(host) {
                return Err(format!("git host `{}` is not allowed", host));
            }
            if parsed.path().trim_matches('/').is_empty() {
                return Err("git SSH URL must include a repository path".into());
            }
            Ok(parsed.as_str().to_string())
        }
        "file" if allow_local_file => {
            let file_path = parsed.to_file_path().map_err(|_| format!("invalid file:// git URL `{}`", trimmed))?;
            if file_path.to_string_lossy().split(['/', '\\']).any(|seg| seg == "..") || is_sensitive_dir_path(&file_path) {
                return Err(format!("disallowed local git path `{}`", trimmed));
            }
            if let Ok(canon) = std::fs::canonicalize(&file_path) {
                if is_sensitive_dir_path(&canon) {
                    return Err(format!("disallowed local git path `{}`", trimmed));
                }
            }
            Ok(trimmed.to_string())
        }
        other => Err(format!("unsupported git URL scheme `{}`", other)),
    }
}

async fn validate_git_remote_dns(url: &str) -> Result<(), String> {
    if url.to_ascii_lowercase().starts_with("file://") {
        return Ok(());
    }
    let (host, port) = if is_scp_git_url(url) {
        let user_host = url.split_once(':').map(|(u, _)| u).unwrap_or("");
        let h = user_host.split_once('@').map(|(_, h)| h).unwrap_or("");
        (h.to_string(), 22u16)
    } else {
        let parsed = url::Url::parse(url).map_err(|_| "invalid git repository URL".to_string())?;
        let h = parsed.host_str().ok_or_else(|| "git URL missing host".to_string())?;
        let p = parsed.port_or_known_default().unwrap_or(443);
        (h.to_string(), p)
    };
    if is_disallowed_git_host(&host) {
        return Err(format!("git host `{}` is not allowed", host));
    }
    let addrs = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| format!("git host `{}` DNS resolution failed", host))?;
    let mut resolved = 0usize;
    for addr in addrs {
        resolved += 1;
        if crate::is_blocked_ip(addr.ip(), false) {
            return Err(format!("git host `{}` resolves to a restricted IP address", host));
        }
    }
    if resolved == 0 {
        return Err(format!("git host `{}` did not resolve to any address", host));
    }
    Ok(())
}

pub fn is_likely_git_source(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("ssh://")
        || lower.starts_with("git://")
        || lower.starts_with("file://")
        || lower.starts_with("ext::")
        || lower.starts_with("fd::")
        || is_scp_git_url(trimmed)
}

fn sanitize_slug_component(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let trimmed = clean.trim_matches(['-', '_', '.']);
    if trimmed.is_empty() { "skills".to_string() } else { trimmed.chars().take(40).collect() }
}

pub fn derive_source_label(source: &WorkerSkillSource) -> String {
    if let Some(name) = source.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(valid) = validate_skill_name(name) {
            return valid;
        }
        return sanitize_slug_component(name);
    }
    let tail = source
        .source
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("skills")
        .trim_end_matches(".git");
    sanitize_slug_component(tail)
}

pub fn parse_skill_source_input(
    raw: &str,
    ref_name: Option<&str>,
    subdir: Option<&str>,
    name: Option<&str>,
    allow_local_file: bool,
) -> Result<WorkerSkillSource, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("skill source cannot be empty".into());
    }
    let validated_name = match name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => Some(validate_skill_name(n)?),
        None => None,
    };
    let validated_subdir = match subdir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(validate_skills_subdir(s)?),
        None => None,
    };
    if is_likely_git_source(trimmed) {
        let (base_url, frag_ref) = split_git_url_and_fragment(trimmed);
        let validated_url = validate_skills_git_url(base_url, allow_local_file)?;
        let effective_ref = match ref_name.map(str::trim).filter(|s| !s.is_empty()).or(frag_ref) {
            Some(r) => Some(validate_git_ref(r)?),
            None => None,
        };
        Ok(WorkerSkillSource {
            kind: "git".to_string(),
            source: validated_url,
            name: validated_name,
            ref_name: effective_ref,
            subdir: validated_subdir,
        })
    } else {
        if !allow_local_file {
            return Err("local folder skill sources are only permitted in local mode; provide an https:// git repository URL".into());
        }
        if ref_name.map(str::trim).is_some_and(|s| !s.is_empty()) {
            return Err("`--ref` is only supported for git repository skill sources".into());
        }
        let canon = validate_skills_dir_path(trimmed)?;
        let final_dir = match validated_subdir {
            Some(ref sub) => {
                let joined = canon.join(sub);
                let canon_sub = std::fs::canonicalize(&joined)
                    .map_err(|_| format!("skills subdir `{}` does not exist inside `{}`", sub, canon.display()))?;
                if !canon_sub.starts_with(&canon) || !canon_sub.is_dir() || is_sensitive_dir_path(&canon_sub) {
                    return Err(format!("skills subdir `{}` escapes root directory or targets a sensitive path", sub));
                }
                canon_sub
            }
            None => canon,
        };
        Ok(WorkerSkillSource {
            kind: "dir".to_string(),
            source: final_dir.to_string_lossy().to_string(),
            name: validated_name,
            ref_name: None,
            subdir: None,
        })
    }
}

pub fn validate_worker_skill_sources(
    sources: &[WorkerSkillSource],
    allow_local: bool,
) -> Result<Vec<WorkerSkillSource>, String> {
    if sources.len() > MAX_TEAM_SKILL_SOURCES {
        return Err(format!("worker_skills cannot exceed {} sources", MAX_TEAM_SKILL_SOURCES));
    }
    let mut out = Vec::with_capacity(sources.len());
    for src in sources {
        let kind = src.kind.trim().to_ascii_lowercase();
        let validated_name = match src.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => Some(validate_skill_name(n)?),
            None => None,
        };
        let validated_subdir = match src.subdir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => Some(validate_skills_subdir(s)?),
            None => None,
        };
        match kind.as_str() {
            "git" => {
                let (base_url, frag_ref) = split_git_url_and_fragment(&src.source);
                let url = validate_skills_git_url(base_url, allow_local)?;
                let ref_name = match src.ref_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).or(frag_ref) {
                    Some(r) => Some(validate_git_ref(r)?),
                    None => None,
                };
                out.push(WorkerSkillSource {
                    kind: "git".to_string(),
                    source: url,
                    name: validated_name,
                    ref_name,
                    subdir: validated_subdir,
                });
            }
            "dir" => {
                if !allow_local {
                    return Err("local folder `dir` worker_skills sources are only allowed in local mode; use a `git` repository URL for shared servers".into());
                }
                let path = validate_skills_dir_syntax(&src.source)?;
                out.push(WorkerSkillSource {
                    kind: "dir".to_string(),
                    source: path.to_string_lossy().to_string(),
                    name: validated_name,
                    ref_name: None,
                    subdir: validated_subdir,
                });
            }
            other => {
                return Err(format!("unsupported worker_skills source kind `{}` (expected `dir` or `git`)", other));
            }
        }
    }
    Ok(out)
}

pub fn skills_repos_root(data_dir: &Path) -> PathBuf {
    data_dir.join("skills").join("repos")
}

pub fn repo_checkout_dir(data_dir: &Path, source: &WorkerSkillSource) -> PathBuf {
    let (base_url, frag_ref) = split_git_url_and_fragment(&source.source);
    let eff_ref = source.ref_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).or(frag_ref).unwrap_or("");
    let key = format!("{}|{}", base_url, eff_ref);
    let hash = sha256_hex(key.as_bytes());
    let slug = sanitize_slug_component(&derive_source_label(source));
    skills_repos_root(data_dir).join(format!("{}-{}", slug, &hash[..12]))
}

pub fn remove_managed_repo_checkout(data_dir: &Path, source: &WorkerSkillSource) -> bool {
    let repos_root = skills_repos_root(data_dir);
    let checkout = repo_checkout_dir(data_dir, source);
    if checkout.parent() != Some(repos_root.as_path()) {
        return false;
    }
    let stamp = sync_stamp_path(&checkout);
    let _ = std::fs::remove_file(&stamp);
    let Ok(meta) = std::fs::symlink_metadata(&checkout) else { return false };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    std::fs::remove_dir_all(&checkout).is_ok()
}

fn sync_stamp_path(dest: &Path) -> PathBuf {
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    dest.with_file_name(format!(".{}.sync-stamp", name))
}

fn build_hardened_git_command(allow_file_proto: bool, allow_ssh_proto: bool) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("-c").arg("core.hooksPath=/dev/null")
        .arg("-c").arg("core.symlinks=false")
        .arg("-c").arg("core.fsmonitor=false")
        .arg("-c").arg("submodule.recurse=false")
        .arg("-c").arg("credential.helper=")
        .arg("-c").arg("http.followRedirects=false")
        .arg("-c").arg("protocol.allow=never")
        .arg("-c").arg("protocol.https.allow=always")
        .arg("-c").arg("protocol.http.allow=never")
        .arg("-c").arg("protocol.ext.allow=never")
        .arg("-c").arg(if allow_file_proto { "protocol.file.allow=always" } else { "protocol.file.allow=never" })
        .arg("-c").arg(if allow_ssh_proto { "protocol.ssh.allow=always" } else { "protocol.ssh.allow=never" });
    for var in crate::models::SCRUBBED_SERVER_ENV_VARS {
        cmd.env_remove(var);
    }
    for var in SCRUBBED_GIT_ENV_VARS {
        cmd.env_remove(var);
    }
    if allow_ssh_proto {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ProxyCommand=none --");
    }
    cmd
}

struct SafeConnectProxyGuard {
    proxy_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for SafeConnectProxyGuard {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_connect_client(mut client: tokio::net::TcpStream, allow_non_443: bool) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = [0u8; 4096];
    let mut n = 0usize;
    loop {
        match tokio::time::timeout(Duration::from_secs(5), client.read(&mut buf[n..])).await {
            Ok(Ok(0)) | Err(_) | Ok(Err(_)) => return,
            Ok(Ok(k)) => {
                n += k;
                if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") || n >= buf.len() {
                    break;
                }
            }
        }
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    if parts.next() != Some("CONNECT") {
        let _ = client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n").await;
        return;
    }
    let Some(target) = parts.next() else {
        let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
        return;
    };
    let (host, port_str) = if let Some(rest) = target.strip_prefix('[') {
        let Some((h, p)) = rest.split_once("]:") else {
            let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
            return;
        };
        (h, p)
    } else {
        let Some((h, p)) = target.rsplit_once(':') else {
            let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
            return;
        };
        (h, p)
    };
    let Ok(port) = port_str.parse::<u16>() else {
        let _ = client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
        return;
    };
    if (!allow_non_443 && port != 443) || port == 0 || is_disallowed_git_host(host) {
        let _ = client.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
        return;
    }
    let Ok(addrs) = tokio::net::lookup_host((host, port)).await else {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        return;
    };
    let mut chosen: Option<std::net::SocketAddr> = None;
    for addr in addrs {
        if crate::is_blocked_ip(addr.ip(), false) {
            let _ = client.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
            return;
        }
        if chosen.is_none() {
            chosen = Some(addr);
        }
    }
    let Some(target_addr) = chosen else {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        return;
    };
    let Ok(Ok(mut upstream)) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::TcpStream::connect(target_addr),
    )
    .await
    else {
        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
        return;
    };
    if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_err() {
        return;
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(GIT_SYNC_TIMEOUT_SECS + 5),
        tokio::io::copy_bidirectional(&mut client, &mut upstream),
    )
    .await;
}

async fn spawn_safe_https_connect_proxy(allow_non_443: bool) -> Result<SafeConnectProxyGuard, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed starting safe git egress proxy: {}", e))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("failed reading safe git egress proxy address: {}", e))?;
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle_connect_client(stream, allow_non_443));
        }
    });
    Ok(SafeConnectProxyGuard {
        proxy_url: format!("http://127.0.0.1:{}", addr.port()),
        handle,
    })
}

async fn run_git_checked(mut cmd: tokio::process::Command, action: &str) -> Result<(), String> {
    use tokio::io::AsyncReadExt;
    const MAX_GIT_STDERR_BYTES: usize = 64 * 1024;
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed spawning git {}: {}", action, e))?;
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = (&mut pipe).take(MAX_GIT_STDERR_BYTES as u64).read_to_end(&mut buf).await;
            buf
        })
    });
    let status = match tokio::time::timeout(Duration::from_secs(GIT_SYNC_TIMEOUT_SECS), child.wait()).await {
        Ok(res) => res.map_err(|e| format!("failed waiting on git {}: {}", action, e))?,
        Err(_) => {
            let _ = child.kill().await;
            return Err(format!("git {} timed out after {}s", action, GIT_SYNC_TIMEOUT_SECS));
        }
    };
    let stderr_bytes = match stderr_handle {
        Some(h) => tokio::time::timeout(Duration::from_secs(2), h).await.ok().and_then(|r| r.ok()).unwrap_or_default(),
        None => Vec::new(),
    };
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        let msg = if stderr.is_empty() {
            format!("git {} exited with {:?}", action, status.code())
        } else {
            format!("git {} failed: {}", action, crate::truncate_chars(&stderr, 200))
        };
        return Err(msg);
    }
    Ok(())
}

fn is_sync_fresh(dest: &Path) -> bool {
    let stamp = sync_stamp_path(dest);
    let Ok(meta) = std::fs::metadata(stamp) else { return false };
    let Ok(modified) = meta.modified() else { return false };
    SystemTime::now()
        .duration_since(modified)
        .map(|d| d.as_secs() < GIT_CACHE_TTL_SECS)
        .unwrap_or(false)
}

fn touch_sync_stamp(dest: &Path) {
    let _ = std::fs::write(sync_stamp_path(dest), format!("{}\n", chrono::Utc::now().to_rfc3339()));
}

pub async fn sync_git_skill_source(
    data_dir: &Path,
    source: &WorkerSkillSource,
    allow_local_file: bool,
    force_refresh: bool,
) -> Result<PathBuf, String> {
    if let Some(n) = source.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_skill_name(n)?;
    }
    let (base_url, frag_ref) = split_git_url_and_fragment(&source.source);
    let url = validate_skills_git_url(base_url, allow_local_file)?;
    let ref_name = match source.ref_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).or(frag_ref) {
        Some(r) => Some(validate_git_ref(r)?),
        None => None,
    };
    let subdir = match source.subdir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(validate_skills_subdir(s)?),
        None => None,
    };
    let lower_url = url.to_ascii_lowercase();
    let allow_file_proto = allow_local_file && lower_url.starts_with("file://");
    let allow_ssh_proto = allow_local_file && (lower_url.starts_with("ssh://") || is_scp_git_url(&url));
    let is_https = lower_url.starts_with("https://");

    let repos_root = skills_repos_root(data_dir);
    let dest = repo_checkout_dir(data_dir, source);
    if dest.parent() != Some(repos_root.as_path()) {
        return Err("resolved skills checkout path escaped managed repos directory".into());
    }

    let lock = repo_sync_lock(&dest);
    let _guard = lock.lock().await;

    validate_git_remote_dns(&url).await?;
    let proxy_guard = if is_https {
        Some(spawn_safe_https_connect_proxy(allow_local_file).await?)
    } else {
        None
    };

    std::fs::create_dir_all(&repos_root)
        .map_err(|e| format!("failed creating skills repos directory: {}", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::symlink_metadata(&repos_root) {
            if meta.file_type().is_symlink() {
                return Err("refusing to use symlinked skills repos directory".into());
            }
            let _ = std::fs::set_permissions(&repos_root, std::fs::Permissions::from_mode(0o700));
        }
    }

    let has_valid_checkout = dest.join(".git").is_dir() && sync_stamp_path(&dest).is_file();
    if !has_valid_checkout {
        let tmp_dest = repos_root.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
        let mut cmd = build_hardened_git_command(allow_file_proto, allow_ssh_proto);
        if let Some(ref pg) = proxy_guard {
            cmd.arg("-c").arg(format!("http.proxy={}", pg.proxy_url));
        }
        cmd.arg("clone").arg("--depth").arg("1").arg("--no-tags");
        if let Some(ref r) = ref_name {
            cmd.arg("--branch").arg(r);
        }
        cmd.arg("--").arg(&url).arg(&tmp_dest);
        if let Err(e) = run_git_checked(cmd, "clone").await {
            let _ = std::fs::remove_dir_all(&tmp_dest);
            return Err(e);
        }
        if let Ok(meta) = std::fs::symlink_metadata(&dest) {
            if !meta.file_type().is_symlink() && meta.is_dir() {
                let _ = std::fs::remove_dir_all(&dest);
            }
        }
        if let Err(e) = std::fs::rename(&tmp_dest, &dest) {
            let _ = std::fs::remove_dir_all(&tmp_dest);
            return Err(format!("failed finalizing cloned skills repository: {}", e));
        }
        touch_sync_stamp(&dest);
    } else if force_refresh || !is_sync_fresh(&dest) {
        let mut fetch_cmd = build_hardened_git_command(allow_file_proto, allow_ssh_proto);
        if let Some(ref pg) = proxy_guard {
            fetch_cmd.arg("-c").arg(format!("http.proxy={}", pg.proxy_url));
        }
        fetch_cmd.arg("-C").arg(&dest).arg("fetch").arg("--depth").arg("1").arg("--no-tags").arg("--").arg("origin");
        if let Some(ref r) = ref_name {
            fetch_cmd.arg(r);
        }
        run_git_checked(fetch_cmd, "fetch").await?;
        let mut checkout_cmd = build_hardened_git_command(allow_file_proto, allow_ssh_proto);
        checkout_cmd.arg("-C").arg(&dest).arg("checkout").arg("--force").arg("--detach").arg("FETCH_HEAD");
        run_git_checked(checkout_cmd, "checkout").await?;
        touch_sync_stamp(&dest);
    }

    let canon_root = std::fs::canonicalize(&dest)
        .map_err(|e| format!("failed resolving cloned skills repository: {}", e))?;
    match subdir {
        Some(sub) => {
            let candidate = canon_root.join(&sub);
            let canon_sub = std::fs::canonicalize(&candidate)
                .map_err(|_| format!("skills subdir `{}` not found in repository `{}`", sub, url))?;
            if !canon_sub.starts_with(&canon_root) || !canon_sub.is_dir() || is_sensitive_dir_path(&canon_sub) {
                return Err(format!("skills subdir `{}` escapes repository root", sub));
            }
            Ok(canon_sub)
        }
        None => Ok(canon_root),
    }
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    crate::truncate_chars(cleaned.trim(), max_chars)
}

fn parse_skill_frontmatter(raw: &str, fallback_name: &str) -> (String, String, String) {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;

    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    if lines.first().map(|l| l.trim()) == Some("---") {
        if let Some(end_idx) = lines.iter().skip(1).position(|l| l.trim() == "---").map(|i| i + 1) {
            let fm_lines = &lines[1..end_idx];
            let mut i = 0usize;
            while i < fm_lines.len() {
                let line = fm_lines[i];
                let trimmed = line.trim();
                if let Some((k, v)) = trimmed.split_once(':') {
                    let key = k.trim().to_ascii_lowercase();
                    let val = v.trim();
                    if key == "name" {
                        let cleaned = val.trim_matches('"').trim_matches('\'').trim();
                        if !cleaned.is_empty() {
                            name = Some(cleaned.to_string());
                        }
                    } else if key == "description" {
                        if matches!(val, ">" | ">-" | "|" | "|-") {
                            let mut block = Vec::new();
                            i += 1;
                            while i < fm_lines.len() {
                                let next = fm_lines[i];
                                if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                                    if !next.trim().is_empty() {
                                        block.push(next.trim());
                                    }
                                    i += 1;
                                } else {
                                    break;
                                }
                            }
                            if !block.is_empty() {
                                description = Some(block.join(" "));
                            }
                            continue;
                        } else {
                            let cleaned = val.trim_matches('"').trim_matches('\'').trim();
                            if !cleaned.is_empty() {
                                description = Some(cleaned.to_string());
                            }
                        }
                    }
                }
                i += 1;
            }
            let body_joined = lines[end_idx + 1..].join("\n");
            let final_name = name
                .and_then(|n| validate_skill_name(&n).ok())
                .or_else(|| validate_skill_name(fallback_name).ok())
                .unwrap_or_else(|| "skill".to_string());
            let final_desc = description.unwrap_or_else(|| extract_fallback_description(&body_joined));
            return (final_name, sanitize_single_line(&final_desc, 240), body_joined.trim().to_string());
        }
    }

    let body_text = normalized.trim();
    let final_name = validate_skill_name(fallback_name).unwrap_or_else(|_| "skill".to_string());
    let final_desc = extract_fallback_description(body_text);
    (final_name, sanitize_single_line(&final_desc, 240), body_text.to_string())
}

fn extract_fallback_description(body: &str) -> String {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("```") {
            continue;
        }
        return trimmed.trim_start_matches(['-', '*', '>']).trim().to_string();
    }
    "Worker skill instructions".to_string()
}

fn read_regular_file_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
        const O_NOFOLLOW_VAL: i32 = 0x0100;
        #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
        const O_NOFOLLOW_VAL: i32 = 0o100000;
        #[cfg(all(target_os = "linux", not(any(target_arch = "aarch64", target_arch = "arm"))))]
        const O_NOFOLLOW_VAL: i32 = 0o400000;
        opts.custom_flags(O_NOFOLLOW_VAL);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if (buf.len() as u64) > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn read_skill_file_checked(canon_root: &Path, skill_dir: &Path, source_label: &str) -> Option<DiscoveredSkill> {
    let dir_meta = std::fs::symlink_metadata(skill_dir).ok()?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return None;
    }
    let skill_file = skill_dir.join("SKILL.md");
    let file_meta = std::fs::symlink_metadata(&skill_file).ok()?;
    if file_meta.file_type().is_symlink() || !file_meta.is_file() || file_meta.len() > MAX_SKILL_FILE_BYTES {
        return None;
    }
    let canon_dir = std::fs::canonicalize(skill_dir).ok()?;
    let canon_file = std::fs::canonicalize(&skill_file).ok()?;
    if !canon_dir.starts_with(canon_root) || !canon_file.starts_with(canon_root) {
        return None;
    }
    let raw = read_regular_file_capped(&canon_file, MAX_SKILL_FILE_BYTES)?;
    let fallback_name = canon_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("skill");
    let (name, description, body) = parse_skill_frontmatter(&raw, fallback_name);
    Some(DiscoveredSkill {
        name,
        description,
        path: canon_file,
        dir: canon_dir,
        source: sanitize_single_line(source_label, 64),
        body,
    })
}

fn sorted_child_dirs(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') {
                return None;
            }
            let path = e.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            (!meta.file_type().is_symlink() && meta.is_dir()).then_some(path)
        })
        .collect();
    dirs.sort();
    dirs
}

pub fn discover_skills_in_dir(root: &Path, source_label: &str) -> Vec<DiscoveredSkill> {
    let Ok(canon_root) = std::fs::canonicalize(root) else { return Vec::new() };
    if !canon_root.is_dir() || is_sensitive_dir_path(&canon_root) {
        return Vec::new();
    }
    let mut found = Vec::new();
    if let Some(skill) = read_skill_file_checked(&canon_root, &canon_root, source_label) {
        found.push(skill);
    }
    for child in sorted_child_dirs(&canon_root) {
        if found.len() >= MAX_SKILLS_TOTAL {
            break;
        }
        if let Some(skill) = read_skill_file_checked(&canon_root, &child, source_label) {
            found.push(skill);
        }
    }
    let nested = canon_root.join("skills");
    if let Ok(meta) = std::fs::symlink_metadata(&nested) {
        if !meta.file_type().is_symlink() && meta.is_dir() {
            for child in sorted_child_dirs(&nested) {
                if found.len() >= MAX_SKILLS_TOTAL {
                    break;
                }
                if let Some(skill) = read_skill_file_checked(&canon_root, &child, source_label) {
                    found.push(skill);
                }
            }
        }
    }
    found
}

pub fn default_user_skills_dir() -> Option<PathBuf> {
    biome_config_path().and_then(|p| p.parent().map(|dir| dir.join("skills")))
}

pub fn load_local_config_skill_sources() -> Vec<WorkerSkillSource> {
    let Some(path) = biome_config_path() else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(&path) else { return Vec::new() };
    let Ok(val) = toml::from_str::<toml::Value>(&text) else { return Vec::new() };
    let Some(arr) = val.get("worker_skill_sources") else { return Vec::new() };
    let parsed: Vec<WorkerSkillSource> = arr.clone().try_into().unwrap_or_default();
    validate_worker_skill_sources(&parsed, true).unwrap_or_default()
}

pub fn env_skills_dirs() -> Vec<PathBuf> {
    let Some(raw) = std::env::var_os("BIOME_WORKER_SKILLS_DIRS") else { return Vec::new() };
    std::env::split_paths(&raw)
        .filter(|p| !p.as_os_str().is_empty())
        .filter_map(|p| validate_skills_dir_path(&p.to_string_lossy()).ok())
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub async fn resolve_worker_skills(
    data_dir: &Path,
    rule_skills_dirs: &[String],
    rule_skills_repo: Option<&str>,
    rule_skills_repo_ref: Option<&str>,
    rule_skills_repo_subdir: Option<&str>,
    team_sources: &[WorkerSkillSource],
    requested_skills: &[String],
    allow_local_file: bool,
) -> ResolvedWorkerSkills {
    let mut ordered_sources: Vec<WorkerSkillSource> = Vec::new();

    if allow_local_file {
        for raw_dir in rule_skills_dirs {
            let trimmed = raw_dir.trim();
            if !trimmed.is_empty() {
                ordered_sources.push(WorkerSkillSource {
                    kind: "dir".to_string(),
                    source: trimmed.to_string(),
                    name: None,
                    ref_name: None,
                    subdir: None,
                });
            }
        }
    }
    if let Some(repo) = rule_skills_repo.map(str::trim).filter(|s| !s.is_empty()) {
        match parse_skill_source_input(repo, rule_skills_repo_ref, rule_skills_repo_subdir, None, allow_local_file) {
            Ok(src) => ordered_sources.push(src),
            Err(e) => warn!("ignoring invalid rule skillsRepo `{}`: {}", repo, e),
        }
    }
    for src in team_sources {
        if src.kind.eq_ignore_ascii_case("git") || allow_local_file {
            ordered_sources.push(src.clone());
        }
    }
    if allow_local_file {
        for dir in env_skills_dirs() {
            ordered_sources.push(WorkerSkillSource {
                kind: "dir".to_string(),
                source: dir.to_string_lossy().to_string(),
                name: Some("env".to_string()),
                ref_name: None,
                subdir: None,
            });
        }
        ordered_sources.extend(load_local_config_skill_sources());
        if let Some(default_dir) = default_user_skills_dir() {
            if default_dir.is_dir() {
                ordered_sources.push(WorkerSkillSource {
                    kind: "dir".to_string(),
                    source: default_dir.to_string_lossy().to_string(),
                    name: Some("default".to_string()),
                    ref_name: None,
                    subdir: None,
                });
            }
        }
    }
    ordered_sources.truncate(MAX_SKILL_SOURCES);

    let mut skill_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut by_name: HashMap<String, DiscoveredSkill> = HashMap::new();
    let mut ordered_names: Vec<String> = Vec::new();

    for src in &ordered_sources {
        if ordered_names.len() >= MAX_SKILLS_TOTAL {
            break;
        }
        let label = derive_source_label(src);
        let resolved_dir = match src.kind.trim().to_ascii_lowercase().as_str() {
            "git" => match sync_git_skill_source(data_dir, src, allow_local_file, false).await {
                Ok(dir) => Some(dir),
                Err(e) => {
                    warn!("failed syncing worker skills repo `{}`: {}", src.source, e);
                    None
                }
            },
            "dir" if allow_local_file => match validate_skills_dir_path(&src.source) {
                Ok(dir) => match src.subdir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(sub) => match validate_skills_subdir(sub) {
                        Ok(clean_sub) => {
                            let joined = dir.join(&clean_sub);
                            std::fs::canonicalize(&joined)
                                .ok()
                                .filter(|c| c.starts_with(&dir) && c.is_dir() && !is_sensitive_dir_path(c))
                        }
                        Err(e) => {
                            warn!("invalid skills subdir `{}`: {}", sub, e);
                            None
                        }
                    },
                    None => Some(dir),
                },
                Err(e) => {
                    warn!("skipping invalid worker skills dir `{}`: {}", src.source, e);
                    None
                }
            },
            _ => None,
        };
        let Some(dir) = resolved_dir else { continue };
        if seen_dirs.insert(dir.clone()) {
            skill_dirs.push(dir.clone());
        }
        for skill in discover_skills_in_dir(&dir, &label) {
            if ordered_names.len() >= MAX_SKILLS_TOTAL {
                break;
            }
            let key = skill.name.to_ascii_lowercase();
            if !by_name.contains_key(&key) {
                ordered_names.push(key.clone());
                by_name.insert(key, skill);
            }
        }
    }

    let cleaned_req: Vec<String> = requested_skills
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    if !cleaned_req.is_empty() {
        let mut selected = Vec::new();
        let mut missing = Vec::new();
        let mut seen_sel = HashSet::new();
        for req in cleaned_req {
            let key = req.to_ascii_lowercase();
            if !seen_sel.insert(key.clone()) {
                continue;
            }
            if let Some(skill) = by_name.get(&key) {
                selected.push(skill.clone());
            } else {
                warn!("requested worker skill `{}` was not found in configured skills sources", req);
                missing.push(req);
            }
        }
        return ResolvedWorkerSkills {
            skills: selected,
            skill_dirs,
            missing_skills: missing,
            pinned: true,
        };
    }

    let all_skills = ordered_names
        .into_iter()
        .filter_map(|k| by_name.remove(&k))
        .collect();
    ResolvedWorkerSkills {
        skills: all_skills,
        skill_dirs,
        missing_skills: Vec::new(),
        pinned: false,
    }
}

pub fn augment_worker_prompt(base_prompt: &str, resolved: &ResolvedWorkerSkills) -> String {
    if resolved.skills.is_empty() {
        return base_prompt.to_string();
    }
    let mut section = String::new();
    let mut remaining = MAX_TOTAL_PROMPT_BYTES;
    if resolved.pinned {
        section.push_str("\n\n## Assigned Worker Skills\n");
        section.push_str("Follow the assigned skill instructions below. Each skill directory may contain additional scripts or reference files.\n");
        for skill in &resolved.skills {
            let header = format!(
                "\n### Skill: {} ({})\nSource: {}\nSkill file: {}\nSkill directory: {}\n\n",
                sanitize_single_line(&skill.name, 64),
                sanitize_single_line(&skill.description, 240),
                sanitize_single_line(&skill.source, 64),
                skill.path.display(),
                skill.dir.display()
            );
            if remaining <= header.len() + 64 {
                let fallback = format!(
                    "\n- {} ({}): read `{}`\n",
                    sanitize_single_line(&skill.name, 64),
                    sanitize_single_line(&skill.description, 120),
                    skill.path.display()
                );
                if remaining >= fallback.len() {
                    section.push_str(&fallback);
                    remaining = remaining.saturating_sub(fallback.len());
                }
                continue;
            }
            section.push_str(&header);
            remaining = remaining.saturating_sub(header.len());
            let budget = remaining.min(MAX_INLINE_SKILL_BYTES);
            if skill.body.len() > budget {
                section.push_str(biome_core::truncate_utf8_prefix(&skill.body, budget));
                let notice = format!(
                    "\n...[truncated; read full instructions at `{}`]\n",
                    skill.path.display()
                );
                section.push_str(&notice);
                remaining = remaining.saturating_sub(budget.saturating_add(notice.len()));
            } else {
                section.push_str(&skill.body);
                section.push('\n');
                remaining = remaining.saturating_sub(skill.body.len() + 1);
            }
        }
    } else {
        section.push_str("\n\n## Available Worker Skills\n");
        section.push_str("The following skills are available for this task. If a skill matches your work, read its `SKILL.md` file before proceeding and follow its instructions:\n");
        for skill in &resolved.skills {
            let line = format!(
                "- `{}` ({}): {} — `{}`\n",
                sanitize_single_line(&skill.name, 64),
                sanitize_single_line(&skill.source, 64),
                sanitize_single_line(&skill.description, 240),
                skill.path.display()
            );
            if remaining < line.len() {
                break;
            }
            section.push_str(&line);
            remaining = remaining.saturating_sub(line.len());
        }
    }
    format!("{}{}", base_prompt.trim_end(), section)
}
