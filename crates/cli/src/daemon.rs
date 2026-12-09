use crate::api::check_resp_ctx;
use crate::config::CliConfig;
use crate::harness::{
    default_watcher_state_path, load_harnesses, send_presence_heartbeat, sync_harnesses_once,
    ActiveSyncedSession, LoadedHarness,
};
use anyhow::{Context, Result};
use biome_core::DaemonEventInput;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Notify};
use tracing::{error, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub server_url: String,
    pub token: String,
    pub team_id: Uuid,
    pub sync_team_ids: Vec<Uuid>,
    pub socket_path: PathBuf,
    pub spool_path: PathBuf,
    pub flush_interval_ms: u64,
    pub max_batch_size: usize,
    pub watch_harnesses: bool,
    pub harness_dirs: Vec<PathBuf>,
    pub include_builtin_harnesses: bool,
    pub watch_state_path: PathBuf,
    pub watch_interval_ms: u64,
    pub home_dir_override: Option<PathBuf>,
    pub preferred_harness: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum DaemonCommand {
    Ping,
    Emit { event: DaemonEventInput },
    Flush,
    SyncHarnesses,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: bool,
    pub message: String,
    pub queued: usize,
    pub forwarded_total: u64,
    #[serde(default)] pub watched_harnesses: usize,
    #[serde(default)] pub synced_turns_total: u64,
    #[serde(default)] pub active_sessions: Vec<ActiveSyncedSession>,
}

struct DaemonState {
    next_seq: u64,
    queue: Vec<(u64, DaemonEventInput)>,
    forwarded_total: u64,
    watched_harnesses: usize,
    synced_turns_total: u64,
    active_sessions: Vec<ActiveSyncedSession>,
}

pub struct DaemonHandle {
    pub socket_path: PathBuf,
    shutdown: Arc<Notify>,
    join: tokio::task::JoinHandle<Result<()>>,
}

impl DaemonHandle {
    pub async fn stop(self) -> Result<()> {
        self.shutdown.notify_waiters();
        let _ = send_command(&self.socket_path, &DaemonCommand::Shutdown).await;
        self.join.await??;
        Ok(())
    }
}

fn is_within_unix_socket_limit(path: &Path) -> bool {
    path.as_os_str().len() <= 95
}

fn short_user_socket_fallback() -> PathBuf {
    #[cfg(unix)]
    let suffix = {
        let user = std::env::var("USER").unwrap_or_else(|_| "u".to_string());
        let clean: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();
        if clean.is_empty() { "u".to_string() } else { clean }
    };
    #[cfg(not(unix))]
    let suffix = "u".to_string();
    std::env::temp_dir().join(format!("biome-{}", suffix)).join("daemon.sock")
}

pub fn default_daemon_socket_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = xdg.trim();
        let xdg_path = Path::new(trimmed);
        if !trimmed.is_empty() && xdg_path.is_absolute() {
            let candidate = xdg_path.join("biome").join("daemon.sock");
            if is_within_unix_socket_limit(&candidate) {
                return candidate;
            }
        }
    }
    let data_candidate = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("biome")
        .join("daemon.sock");
    if is_within_unix_socket_limit(&data_candidate) {
        data_candidate
    } else {
        short_user_socket_fallback()
    }
}

pub fn default_daemon_spool_path() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("biome")
        .join("daemon.spool.jsonl")
}

pub fn default_daemon_log_path() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("biome")
        .join("daemon.log")
}

pub fn default_daemon_pid_path() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("biome")
        .join("daemon.pid")
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonBackgroundInfo {
    pub socket_path: PathBuf,
    pub log_path: PathBuf,
    pub pid_path: PathBuf,
    pub pid: Option<u32>,
    pub running: bool,
    pub already_running: bool,
}

#[derive(Debug, Clone)]
pub struct DaemonSpawnOptions {
    pub server_url: Option<String>,
    pub token: Option<String>,
    pub team: Option<Uuid>,
    pub socket: Option<PathBuf>,
    pub spool: Option<PathBuf>,
    pub flush_ms: u64,
    pub max_batch: usize,
    pub no_watch_harnesses: bool,
    pub harness_dirs: Vec<PathBuf>,
    pub no_builtin_harnesses: bool,
    pub watch_state: Option<PathBuf>,
    pub watch_ms: u64,
    pub home_dir: Option<PathBuf>,
    pub config_path_override: Option<PathBuf>,
    pub restart: bool,
}

impl Default for DaemonSpawnOptions {
    fn default() -> Self {
        Self {
            server_url: None,
            token: None,
            team: None,
            socket: None,
            spool: None,
            flush_ms: 1000,
            max_batch: 20,
            no_watch_harnesses: false,
            harness_dirs: Vec::new(),
            no_builtin_harnesses: false,
            watch_state: None,
            watch_ms: 2000,
            home_dir: None,
            config_path_override: None,
            restart: false,
        }
    }
}

pub async fn ensure_daemon_running(opts: DaemonSpawnOptions) -> Result<DaemonBackgroundInfo> {
    use std::fs::OpenOptions;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let socket_path = opts.socket.clone().unwrap_or_else(default_daemon_socket_path);
    let (log_path, pid_path) = if opts.socket.is_some() {
        (socket_path.with_extension("log"), socket_path.with_extension("pid"))
    } else {
        (default_daemon_log_path(), default_daemon_pid_path())
    };

    if let Ok(ping) = send_command(&socket_path, &DaemonCommand::Ping).await {
        if ping.ok {
            if !opts.restart {
                let pid = crate::local::read_pid_file(&pid_path);
                return Ok(DaemonBackgroundInfo {
                    socket_path,
                    log_path,
                    pid_path,
                    pid,
                    running: true,
                    already_running: true,
                });
            }
            let _ = send_command(&socket_path, &DaemonCommand::Shutdown).await;
            let stop_deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < stop_deadline {
                if send_command(&socket_path, &DaemonCommand::Ping).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }
    }

    ensure_private_parent_dir(&socket_path)?;
    ensure_private_parent_dir(&log_path)?;
    ensure_private_parent_dir(&pid_path)?;
    if let Ok(meta) = std::fs::symlink_metadata(&log_path) {
        if meta.file_type().is_symlink() {
            anyhow::bail!("refusing to write daemon log to symlink `{}`", log_path.display());
        }
    }

    let mut log_opts = OpenOptions::new();
    log_opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_opts.mode(0o600);
    }
    let log_out = log_opts
        .open(&log_path)
        .with_context(|| format!("failed opening daemon log `{}`", log_path.display()))?;
    let log_err = log_out.try_clone()?;

    let bio_bin = crate::local::resolve_bio_binary()?;
    let mut cmd = Command::new(&bio_bin);
    if let Some(ref srv) = opts.server_url {
        if !srv.trim().is_empty() {
            cmd.args(["--server", srv.trim()]);
        }
    }
    cmd.args(["daemon", "start", "--foreground"]);
    if let Some(tid) = opts.team {
        cmd.args(["--team", &tid.to_string()]);
    }
    cmd.args(["--socket", &socket_path.to_string_lossy()]);
    if let Some(ref spool) = opts.spool {
        cmd.args(["--spool", &spool.to_string_lossy()]);
    }
    cmd.args(["--flush-ms", &opts.flush_ms.to_string()]);
    cmd.args(["--max-batch", &opts.max_batch.to_string()]);
    if opts.no_watch_harnesses {
        cmd.arg("--no-watch-harnesses");
    }
    for dir in &opts.harness_dirs {
        cmd.args(["--harness-dir", &dir.to_string_lossy()]);
    }
    if opts.no_builtin_harnesses {
        cmd.arg("--no-builtin-harnesses");
    }
    if let Some(ref ws) = opts.watch_state {
        cmd.args(["--watch-state", &ws.to_string_lossy()]);
    }
    cmd.args(["--watch-ms", &opts.watch_ms.to_string()]);
    if let Some(ref home) = opts.home_dir {
        cmd.args(["--home-dir", &home.to_string_lossy()]);
    }
    if let Some(ref cfg_path) = opts.config_path_override {
        cmd.env("BIOME_CONFIG_PATH", cfg_path);
    }
    if let Some(ref tok) = opts.token {
        if !tok.trim().is_empty() {
            cmd.env("BIOME_TOKEN", tok.trim());
        }
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .spawn()
        .with_context(|| format!("failed starting biome daemon via `{}`", bio_bin.display()))?;
    let pid = child.id();
    let _ = crate::local::write_private_file(&pid_path, &format!("{}\n", pid));

    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&pid_path);
            let log_tail = std::fs::read_to_string(&log_path)
                .ok()
                .map(|s| {
                    let lines: Vec<&str> = s.lines().collect();
                    lines[lines.len().saturating_sub(15)..].join("\n")
                })
                .unwrap_or_default();
            anyhow::bail!("biome daemon exited early ({}): {}", status, log_tail.trim());
        }
        if let Ok(ping) = send_command(&socket_path, &DaemonCommand::Ping).await {
            if ping.ok && matches!(child.try_wait(), Ok(None)) {
                return Ok(DaemonBackgroundInfo {
                    socket_path,
                    log_path,
                    pid_path,
                    pid: Some(pid),
                    running: true,
                    already_running: false,
                });
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&pid_path);
    let log_tail = std::fs::read_to_string(&log_path)
        .ok()
        .map(|s| {
            let lines: Vec<&str> = s.lines().collect();
            lines[lines.len().saturating_sub(15)..].join("\n")
        })
        .unwrap_or_default();
    anyhow::bail!(
        "biome daemon did not become ready at `{}` within 6s (log: {})\n{}",
        socket_path.display(),
        log_path.display(),
        log_tail
    )
}

fn ensure_private_parent_dir(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else { return Ok(()) };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    let existed = match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                anyhow::bail!("refusing to use symlinked parent directory `{}`", parent.display());
            }
            if !meta.is_dir() {
                anyhow::bail!("parent path `{}` is not a directory", parent.display());
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e).with_context(|| format!("failed inspecting `{}`", parent.display())),
    };
    if !existed {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed creating daemon directory `{}`", parent.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_biome_dir = parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "biome" || n.starts_with("biome-"));
        if !existed || is_biome_dir {
            let meta = std::fs::symlink_metadata(parent)?;
            if meta.file_type().is_symlink() {
                anyhow::bail!("refusing to chmod symlinked parent directory `{}`", parent.display());
            }
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("failed securing daemon directory `{}`", parent.display()))?;
        }
    }
    Ok(())
}

pub async fn spawn_daemon(cfg: DaemonConfig) -> Result<DaemonHandle> {
    for p in [&cfg.socket_path, &cfg.spool_path] {
        ensure_private_parent_dir(p)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&cfg.socket_path) {
        if meta.file_type().is_symlink() {
            anyhow::bail!("refusing to bind daemon socket over symlink `{}`", cfg.socket_path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            if !meta.file_type().is_socket() {
                anyhow::bail!("refusing to overwrite non-socket file at `{}`", cfg.socket_path.display());
            }
        }
        if UnixStream::connect(&cfg.socket_path).await.is_ok() {
            anyhow::bail!("a biome daemon is already listening at `{}`", cfg.socket_path.display());
        }
        std::fs::remove_file(&cfg.socket_path)
            .with_context(|| format!("failed removing stale daemon socket `{}`", cfg.socket_path.display()))?;
    }
    let listener = UnixListener::bind(&cfg.socket_path)
        .with_context(|| format!("failed binding daemon Unix socket at {}", cfg.socket_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg.socket_path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed securing daemon socket `{}`", cfg.socket_path.display()))?;
    }

    let harnesses: Arc<Vec<LoadedHarness>> = Arc::new(if cfg.watch_harnesses {
        load_harnesses(&cfg.harness_dirs, cfg.include_builtin_harnesses)?
    } else {
        Vec::new()
    });
    let initial_events = load_spool(&cfg.spool_path);
    let initial_queue: Vec<(u64, DaemonEventInput)> = initial_events
        .into_iter()
        .enumerate()
        .map(|(i, ev)| ((i as u64) + 1, ev))
        .collect();
    let next_seq = (initial_queue.len() as u64) + 1;
    let state = Arc::new(Mutex::new(DaemonState {
        next_seq,
        queue: initial_queue,
        forwarded_total: 0,
        watched_harnesses: harnesses.len(),
        synced_turns_total: 0,
        active_sessions: Vec::new(),
    }));
    let shutdown = Arc::new(Notify::new());
    let flush_notify = Arc::new(Notify::new());
    let flush_lock = Arc::new(Mutex::new(()));
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let (socket_path_ret, shutdown_ret) = (cfg.socket_path.clone(), shutdown.clone());

    let join = tokio::spawn(async move {
        let (fc, fs, fh, fl, fn_sig, fsh) = (cfg.clone(), state.clone(), http.clone(), flush_lock.clone(), flush_notify.clone(), shutdown.clone());
        let flusher = tokio::spawn(async move {
            let interval = Duration::from_millis(fc.flush_interval_ms.max(50));
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => { let _ = flush_queue(&fc, &fh, &fs, &fl).await; }
                    _ = fn_sig.notified() => { let _ = flush_queue(&fc, &fh, &fs, &fl).await; }
                    _ = fsh.notified() => { let _ = flush_queue(&fc, &fh, &fs, &fl).await; break; }
                }
            }
        });

        let watcher = cfg.watch_harnesses.then(|| {
            let (wc, ws, wh, whs, wsh) = (cfg.clone(), state.clone(), http.clone(), harnesses.clone(), shutdown.clone());
            tokio::spawn(async move {
                let interval = Duration::from_millis(wc.watch_interval_ms.max(250));
                let _ = run_harness_sync_tick(&wc, &wh, &whs, &ws).await;
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(interval) => { let _ = run_harness_sync_tick(&wc, &wh, &whs, &ws).await; }
                        _ = wsh.notified() => { let _ = run_harness_sync_tick(&wc, &wh, &whs, &ws).await; break; }
                    }
                }
            })
        });

        info!("biome daemon listening on {} (watching {} harness config(s))", cfg.socket_path.display(), harnesses.len());

        loop {
            tokio::select! {
                _ = shutdown.notified() => break,
                accept_res = listener.accept() => match accept_res {
                    Ok((stream, _)) => {
                        let (c, h, st, fl, hs, sig, sh) = (cfg.clone(), http.clone(), state.clone(), flush_lock.clone(), harnesses.clone(), flush_notify.clone(), shutdown.clone());
                        tokio::spawn(async move {
                            if let Err(e) = handle_client(stream, c, h, st, fl, hs, sig, sh).await {
                                warn!("daemon client connection error: {}", e);
                            }
                        });
                    }
                    Err(e) => error!("daemon accept error: {}", e),
                }
            }
        }

        let _ = flusher.await;
        if let Some(w) = watcher { let _ = w.await; }
        let _ = std::fs::remove_file(&cfg.socket_path);
        Ok(())
    });

    Ok(DaemonHandle { socket_path: socket_path_ret, shutdown: shutdown_ret, join })
}

pub async fn run_daemon_foreground(cfg: DaemonConfig) -> Result<()> {
    let default_sock = default_daemon_socket_path();
    let pid_path = if cfg.socket_path == default_sock {
        default_daemon_pid_path()
    } else {
        cfg.socket_path.with_extension("pid")
    };
    let my_pid = std::process::id();
    let mut handle = spawn_daemon(cfg).await?;
    let res = tokio::select! {
        res = &mut handle.join => res?,
        sig = tokio::signal::ctrl_c() => {
            sig?;
            info!("received Ctrl-C, flushing and stopping daemon...");
            handle.stop().await?;
            Ok(())
        }
    };
    if crate::local::read_pid_file(&pid_path) == Some(my_pid) {
        let _ = std::fs::remove_file(&pid_path);
    }
    res
}

async fn run_harness_sync_tick(
    cfg: &DaemonConfig,
    http: &reqwest::Client,
    harnesses: &[LoadedHarness],
    state: &Arc<Mutex<DaemonState>>,
) -> Result<usize> {
    if !cfg.watch_harnesses || harnesses.is_empty() { return Ok(0); }
    let home = cfg.home_dir_override.clone().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
    let team_ids: Vec<Uuid> = if !cfg.sync_team_ids.is_empty() {
        cfg.sync_team_ids.clone()
    } else if cfg.home_dir_override.is_none() {
        let live = CliConfig::load().ok().map(|c| c.effective_event_teams(None)).unwrap_or_default();
        if live.is_empty() { vec![cfg.team_id] } else { live }
    } else {
        vec![cfg.team_id]
    };
    let state_path = if cfg.watch_state_path.as_os_str().is_empty() { default_watcher_state_path() } else { cfg.watch_state_path.clone() };
    let update_cfg = cfg.home_dir_override.is_none();
    let _ = send_presence_heartbeat(http, &cfg.server_url, &cfg.token, cfg.preferred_harness.as_deref(), harnesses, &home).await;
    let report = sync_harnesses_once(http, &cfg.server_url, &cfg.token, &team_ids, harnesses, &home, &state_path, update_cfg).await?;

    let mut st = state.lock().await;
    st.synced_turns_total += report.uploaded_turns as u64;
    if !report.active_sessions.is_empty() { st.active_sessions = report.active_sessions; }
    Ok(report.uploaded_turns)
}

fn daemon_resp(ok: bool, message: String, st: &DaemonState) -> DaemonResponse {
    DaemonResponse {
        ok, message, queued: st.queue.len(), forwarded_total: st.forwarded_total,
        watched_harnesses: st.watched_harnesses, synced_turns_total: st.synced_turns_total,
        active_sessions: st.active_sessions.clone(),
    }
}

async fn write_json_line<W: AsyncWriteExt + Unpin, T: Serialize>(w: &mut W, val: &T) -> Result<()> {
    let mut out = serde_json::to_string(val)?;
    out.push('\n');
    w.write_all(out.as_bytes()).await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_client(
    stream: UnixStream,
    cfg: DaemonConfig,
    http: reqwest::Client,
    state: Arc<Mutex<DaemonState>>,
    flush_lock: Arc<Mutex<()>>,
    harnesses: Arc<Vec<LoadedHarness>>,
    flush_notify: Arc<Notify>,
    shutdown: Arc<Notify>,
) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(cred) = stream.peer_cred() else {
            return Ok(());
        };
        let expected_uid = std::fs::metadata("/proc/self")
            .or_else(|_| std::fs::metadata(&cfg.socket_path))
            .map(|m| m.uid())
            .ok();
        let Some(expected_uid) = expected_uid else {
            return Ok(());
        };
        if cred.uid() != expected_uid {
            return Ok(());
        }
    }
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    const MAX_CMD_BYTES: usize = 2 * 1024 * 1024;
    const MAX_DAEMON_QUEUE: usize = 5_000;

    loop {
        use tokio::io::AsyncReadExt;
        line.clear();
        let n = (&mut reader).take((MAX_CMD_BYTES + 1) as u64).read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        if line.len() > MAX_CMD_BYTES {
            let resp = daemon_resp(false, "command exceeds 2 MiB limit".to_string(), &*state.lock().await);
            write_json_line(&mut write_half, &resp).await?;
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let resp = match serde_json::from_str::<DaemonCommand>(trimmed) {
            Ok(DaemonCommand::Ping) => daemon_resp(true, "pong".to_string(), &*state.lock().await),
            Ok(DaemonCommand::Emit { event }) => {
                let (should_flush, resp) = {
                    let mut st = state.lock().await;
                    if st.queue.len() >= MAX_DAEMON_QUEUE {
                        st.queue.remove(0);
                    }
                    let seq = st.next_seq;
                    st.next_seq = st.next_seq.saturating_add(1);
                    st.queue.push((seq, event));
                    save_spool(&cfg.spool_path, &st.queue);
                    (st.queue.len() >= cfg.max_batch_size, daemon_resp(true, "queued".to_string(), &st))
                };
                if should_flush { flush_notify.notify_one(); }
                resp
            }
            Ok(DaemonCommand::Flush) => {
                let (ok, msg) = match flush_queue(&cfg, &http, &state, &flush_lock).await {
                    Ok(n) => (true, format!("flushed {} event(s)", n)),
                    Err(e) => (false, format!("flush failed: {}", e)),
                };
                daemon_resp(ok, msg, &*state.lock().await)
            }
            Ok(DaemonCommand::SyncHarnesses) => {
                let (ok, msg) = match run_harness_sync_tick(&cfg, &http, &harnesses, &state).await {
                    Ok(n) => (true, format!("synced {} turn(s)", n)),
                    Err(e) => (false, format!("harness sync failed: {}", e)),
                };
                daemon_resp(ok, msg, &*state.lock().await)
            }
            Ok(DaemonCommand::Shutdown) => {
                let _ = flush_queue(&cfg, &http, &state, &flush_lock).await;
                let resp = daemon_resp(true, "shutting down".to_string(), &*state.lock().await);
                write_json_line(&mut write_half, &resp).await?;
                shutdown.notify_waiters();
                return Ok(());
            }
            Err(e) => daemon_resp(false, format!("invalid command JSON: {}", e), &*state.lock().await),
        };
        write_json_line(&mut write_half, &resp).await?;
        line.clear();
    }
    Ok(())
}

async fn flush_queue(
    cfg: &DaemonConfig,
    http: &reqwest::Client,
    state: &Arc<Mutex<DaemonState>>,
    flush_lock: &Arc<Mutex<()>>,
) -> Result<usize> {
    let _guard = flush_lock.lock().await;
    let batch_limit = cfg.max_batch_size.clamp(1, 500);
    let mut total_flushed = 0usize;
    loop {
        let (batch, max_seq) = {
            let st = state.lock().await;
            if st.queue.is_empty() { break; }
            let take_n = st.queue.len().min(batch_limit);
            let max_seq = st.queue[take_n - 1].0;
            let events: Vec<DaemonEventInput> = st.queue[..take_n].iter().map(|(_, ev)| ev.clone()).collect();
            (events, max_seq)
        };
        let url = format!("{}/api/v1/teams/{}/events", cfg.server_url.trim_end_matches('/'), cfg.team_id);
        let resp = http.post(&url).bearer_auth(&cfg.token).json(&serde_json::json!({ "events": batch })).send().await
            .with_context(|| format!("failed forwarding events to {}", url))?;
        check_resp_ctx(resp, "server rejected forwarded events").await?;

        let mut st = state.lock().await;
        let before = st.queue.len();
        st.queue.retain(|(seq, _)| *seq > max_seq);
        let removed = before.saturating_sub(st.queue.len());
        let flushed_count = batch.len().max(removed);
        st.forwarded_total += flushed_count as u64;
        total_flushed += flushed_count;
        save_spool(&cfg.spool_path, &st.queue);
        if st.queue.is_empty() {
            break;
        }
    }
    Ok(total_flushed)
}

fn load_spool(path: &Path) -> Vec<DaemonEventInput> {
    std::fs::read_to_string(path)
        .map(|text| text.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

fn save_spool(path: &Path, queue: &[(u64, DaemonEventInput)]) {
    use std::io::Write;
    let out: String = queue.iter().filter_map(|(_, ev)| serde_json::to_string(ev).ok()).map(|l| format!("{}\n", l)).collect();
    let tmp = path.with_extension(format!("spool.tmp.{}.{}", std::process::id(), Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let ok = opts.open(&tmp).and_then(|mut f| {
        f.write_all(out.as_bytes())?;
        std::fs::rename(&tmp, path)
    });
    if ok.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub async fn send_command(socket_path: &Path, cmd: &DaemonCommand) -> Result<DaemonResponse> {
    use tokio::io::AsyncReadExt;
    const MAX_RESP_BYTES: u64 = 4 * 1024 * 1024;
    let mut stream = tokio::time::timeout(Duration::from_secs(5), UnixStream::connect(socket_path))
        .await
        .map_err(|_| anyhow::anyhow!("timed out connecting to biome daemon at {}", socket_path.display()))?
        .with_context(|| format!("could not connect to biome daemon at {}", socket_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let cred = stream.peer_cred().context("failed reading daemon peer credentials")?;
        let my_uid = std::fs::metadata("/proc/self")
            .or_else(|_| std::fs::metadata(socket_path))
            .map(|m| m.uid())
            .context("failed verifying daemon socket owner UID")?;
        if cred.uid() != my_uid {
            anyhow::bail!("refusing to talk to biome daemon owned by different UID ({})", cred.uid());
        }
    }
    write_json_line(&mut stream, cmd).await?;
    stream.flush().await?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    tokio::time::timeout(
        Duration::from_secs(15),
        (&mut reader).take(MAX_RESP_BYTES + 1).read_line(&mut resp_line),
    )
    .await
    .map_err(|_| anyhow::anyhow!("timed out reading response from biome daemon"))??;
    if resp_line.len() as u64 > MAX_RESP_BYTES {
        anyhow::bail!("daemon response exceeded 4 MiB limit");
    }
    serde_json::from_str(resp_line.trim()).with_context(|| format!("invalid daemon response: `{}`", resp_line.trim()))
}
