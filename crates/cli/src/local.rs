use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_LOCAL_PORT: u16 = 17420;

#[derive(Debug, Clone, Serialize)]
pub struct LocalServerInfo {
    pub url: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub log_path: PathBuf,
    pub pid_path: PathBuf,
    pub pid: Option<u32>,
    pub running: bool,
    pub already_running: bool,
}

pub fn default_local_data_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("BIOME_LOCAL_DATA_DIR") {
        if !raw.trim().is_empty() { return PathBuf::from(raw.trim()); }
    }
    dirs::data_local_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(".")).join("biome").join("local")
}

pub fn local_server_url(port: u16) -> String {
    format!("http://127.0.0.1:{}", port)
}

pub fn default_local_user_email() -> String {
    let raw = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_else(|_| "local".to_string());
    let clean: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let trimmed = clean.trim_matches('-');
    format!("{}@local.biome", if trimmed.is_empty() { "local" } else { trimmed })
}

pub fn read_pid_file(pid_path: &Path) -> Option<u32> {
    std::fs::read_to_string(pid_path).ok()?.trim().parse().ok()
}

pub async fn is_local_server_healthy(http: &reqwest::Client, port: u16) -> bool {
    let Ok(resp) = http
        .get(format!("{}/healthz", local_server_url(port)))
        .timeout(Duration::from_millis(800))
        .send()
        .await
    else { return false };
    if !resp.status().is_success() {
        return false;
    }
    resp.json::<serde_json::Value>()
        .await
        .ok()
        .is_some_and(|v| v.get("status").and_then(|s| s.as_str()) == Some("ok"))
}

fn ensure_data_dir(data_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("failed creating local Biome data directory `{}`", data_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub(crate) fn write_private_file(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), uuid::Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let res = opts.open(&tmp).and_then(|mut f| {
        f.write_all(content.as_bytes())?;
        std::fs::rename(&tmp, path)
    });
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn binary_fingerprint(bin: &Path) -> String {
    let meta = std::fs::metadata(bin).ok();
    let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}:{}:{}", env!("CARGO_PKG_VERSION"), mtime, len)
}

pub async fn run_local_server_foreground(port: u16, data_dir: PathBuf) -> Result<()> {
    ensure_data_dir(&data_dir)?;
    let pid_path = data_dir.join("server.pid");
    let ver_path = data_dir.join("server.version");
    let my_pid = std::process::id();
    let _ = write_private_file(&pid_path, &format!("{}\n", my_pid));
    if let Ok(bin) = resolve_bio_binary() {
        let _ = write_private_file(&ver_path, &format!("{}\n", binary_fingerprint(&bin)));
    }
    let res = biome_server::serve_local_mode(port, data_dir).await;
    if read_pid_file(&pid_path) == Some(my_pid) {
        let _ = std::fs::remove_file(&pid_path);
        let _ = std::fs::remove_file(&ver_path);
    }
    res
}

pub(crate) fn resolve_bio_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("failed locating current executable")?;
    if exe.file_stem().and_then(|s| s.to_str()) == Some("bio") { return Ok(exe); }
    if let Some(dir) = exe.parent() {
        let sibling = dir.join(if cfg!(windows) { "bio.exe" } else { "bio" });
        if sibling.exists() { return Ok(sibling); }
    }
    Ok(PathBuf::from("bio"))
}

fn local_paths(data_dir_override: Option<PathBuf>) -> (PathBuf, PathBuf, PathBuf) {
    let data_dir = data_dir_override.unwrap_or_else(default_local_data_dir);
    let log_path = data_dir.join("server.log");
    let pid_path = data_dir.join("server.pid");
    (data_dir, log_path, pid_path)
}

pub fn is_owned_bio_serve_process(pid: u32, target_port: u16) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let matches_argv = |argv: &[String]| -> bool {
        let port_str = target_port.to_string();
        let port_eq = format!("--port={}", port_str);
        let is_bio = argv.first().is_some_and(|a| a.ends_with("/bio") || a == "bio");
        let is_serve = argv.windows(2).any(|w| w[0] == "server" && w[1] == "serve");
        let has_any_port_flag = argv.iter().any(|a| a == "--port" || a.starts_with("--port="));
        let port_matches = argv.windows(2).any(|w| w[0] == "--port" && w[1] == port_str)
            || argv.iter().any(|a| a == &port_eq)
            || (!has_any_port_flag && target_port == DEFAULT_LOCAL_PORT);
        is_bio && is_serve && port_matches
    };
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(my_uid) = std::fs::metadata("/proc/self").map(|m| m.uid()) else { return false };
        let Ok(proc_uid) = std::fs::metadata(format!("/proc/{}", pid)).map(|m| m.uid()) else { return false };
        if proc_uid != my_uid {
            return false;
        }
        let Ok(cmdline) = std::fs::read(format!("/proc/{}/cmdline", pid)) else { return false };
        let argv: Vec<String> = cmdline
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect();
        return matches_argv(&argv);
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(id_out) = Command::new("id").arg("-u").output() else { return false };
        if !id_out.status.success() {
            return false;
        }
        let my_uid = String::from_utf8_lossy(&id_out.stdout).trim().to_string();
        let Ok(out) = Command::new("ps").args(["-p", &pid.to_string(), "-o", "uid=,command="]).output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split_whitespace();
        let Some(proc_uid) = parts.next() else { return false };
        if proc_uid != my_uid {
            return false;
        }
        let argv: Vec<String> = parts.map(str::to_string).collect();
        return matches_argv(&argv);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = target_port;
        false
    }
}

pub fn local_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn is_local_port_occupied(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

pub async fn verify_local_server_identity(http: &reqwest::Client, port: u16, expected_pid: u32, data_dir: &Path) -> bool {
    let Some(login_secret) = read_local_login_secret(data_dir) else {
        return false;
    };
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let expected = biome_core::derive_local_healthz_proof(&login_secret, port, expected_pid, &nonce);
    if expected.is_empty() {
        return false;
    }
    let Ok(resp) = http
        .get(format!("{}/healthz?nonce={}", local_server_url(port), nonce))
        .timeout(Duration::from_millis(800))
        .send()
        .await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(v) = resp.json::<serde_json::Value>().await else {
        return false;
    };
    if v.get("status").and_then(|s| s.as_str()) != Some("ok") {
        return false;
    }
    let Some(proof) = v.get("local_proof").and_then(|s| s.as_str()) else {
        return false;
    };
    let a = proof.as_bytes();
    let b = expected.as_bytes();
    a.len() == b.len() && a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn ensure_local_secret_file(data_dir: &Path) -> Result<()> {
    let key_path = data_dir.join("local_secret.key");
    if key_path.is_file() {
        return Ok(());
    }
    let mut raw = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
    let hex_key: String = raw.iter().map(|b| format!("{:02x}", b)).collect();
    write_private_file(&key_path, &format!("{}\n", hex_key))
        .with_context(|| format!("failed initializing `{}`", key_path.display()))
}

pub async fn ensure_local_server_running(port: u16, data_dir_override: Option<PathBuf>) -> Result<LocalServerInfo> {
    let (data_dir, log_path, pid_path) = local_paths(data_dir_override);
    let url = local_server_url(port);
    let http = local_http_client();

    let bio_bin = resolve_bio_binary()?;
    let current_fp = binary_fingerprint(&bio_bin);
    let ver_path = data_dir.join("server.version");

    if is_local_server_healthy(&http, port).await {
        let running_fp = std::fs::read_to_string(&ver_path).ok().map(|s| s.trim().to_string());
        let pid = read_pid_file(&pid_path);
        if running_fp.as_deref() == Some(current_fp.as_str()) {
            if let Some(p) = pid {
                if is_owned_bio_serve_process(p, port)
                    && verify_local_server_identity(&http, port, p, &data_dir).await
                {
                    return Ok(LocalServerInfo { url, port, data_dir, log_path, pid_path, pid, running: true, already_running: true });
                }
            }
        }
        let _ = stop_local_server(port, Some(data_dir.clone())).await;
    }

    if is_local_port_occupied(port) {
        bail!("port {} is already in use by another process; stop it or pass --port", port);
    }

    ensure_data_dir(&data_dir)?;
    ensure_local_secret_file(&data_dir)?;
    let mut log_opts = OpenOptions::new();
    log_opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_opts.mode(0o600);
    }
    let log_out = log_opts.open(&log_path)
        .with_context(|| format!("failed opening local server log `{}`", log_path.display()))?;
    let log_err = log_out.try_clone()?;

    let mut child = Command::new(&bio_bin)
        .args(["server", "serve", "--port", &port.to_string(), "--data-dir", &data_dir.to_string_lossy()])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .spawn()
        .with_context(|| format!("failed starting local Biome server via `{}`", bio_bin.display()))?;
    let pid = child.id();
    let _ = write_private_file(&pid_path, &format!("{}\n", pid));
    let _ = write_private_file(&ver_path, &format!("{}\n", current_fp));

    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&pid_path);
            let _ = std::fs::remove_file(&ver_path);
            let log_tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            bail!("local Biome server exited early ({}): {}", status, log_tail.trim());
        }
        if verify_local_server_identity(&http, port, pid, &data_dir).await
            && matches!(child.try_wait(), Ok(None))
        {
            return Ok(LocalServerInfo { url, port, data_dir, log_path, pid_path, pid: Some(pid), running: true, already_running: false });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&pid_path);
    let _ = std::fs::remove_file(&ver_path);
    let log_tail = std::fs::read_to_string(&log_path)
        .ok()
        .map(|s| { let lines: Vec<&str> = s.lines().collect(); lines[lines.len().saturating_sub(15)..].join("\n") })
        .unwrap_or_default();
    bail!("local Biome server did not become healthy at `{}` within 6s (log: {})\n{}", url, log_path.display(), log_tail)
}

pub async fn stop_local_server(port: u16, data_dir_override: Option<PathBuf>) -> Result<bool> {
    let (data_dir, _, pid_path) = local_paths(data_dir_override);
    let ver_path = data_dir.join("server.version");
    let Some(pid) = read_pid_file(&pid_path) else { return Ok(false) };
    if !is_owned_bio_serve_process(pid, port) {
        let _ = std::fs::remove_file(&pid_path);
        let _ = std::fs::remove_file(&ver_path);
        return Ok(false);
    }
    let pid_str = pid.to_string();
    #[cfg(unix)]
    let (cmd, args) = ("kill", vec!["-TERM", pid_str.as_str()]);
    #[cfg(windows)]
    let (cmd, args) = ("taskkill", vec!["/PID", pid_str.as_str(), "/F"]);
    let _ = Command::new(cmd).args(&args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();

    let _ = std::fs::remove_file(&pid_path);
    let _ = std::fs::remove_file(&ver_path);
    let http = local_http_client();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && is_local_server_healthy(&http, port).await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(true)
}

pub async fn local_server_status(port: u16, data_dir_override: Option<PathBuf>) -> LocalServerInfo {
    let (data_dir, log_path, pid_path) = local_paths(data_dir_override);
    let running = is_local_server_healthy(&local_http_client(), port).await;
    let pid = read_pid_file(&pid_path);
    LocalServerInfo { url: local_server_url(port), port, data_dir, log_path, pid_path, pid, running, already_running: running }
}

pub fn read_local_login_secret(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join("local_secret.key")).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| biome_core::derive_local_login_secret(trimmed))
}

pub async fn maybe_autostart_local_server(server_url: &str) {
    let Ok(parsed) = reqwest::Url::parse(server_url) else { return };
    if parsed.scheme() != "http" || parsed.port_or_known_default() != Some(DEFAULT_LOCAL_PORT) {
        return;
    }
    if parsed.host_str() != Some("127.0.0.1") {
        return;
    }
    let data_dir = default_local_data_dir();
    if !data_dir.join("local_secret.key").is_file() {
        return;
    }
    let _ = ensure_local_server_running(DEFAULT_LOCAL_PORT, Some(data_dir)).await;
}
