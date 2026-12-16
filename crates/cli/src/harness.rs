use crate::api::check_resp_ctx;
use crate::config::CliConfig;
use anyhow::{Context, Result};
use biome_core::{AppendSessionTurnRequest, PresenceHeartbeatRequest, SyncSessionTurnRequest};
use biome_dsl::{ExtractedTranscript, HarnessSpec};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const BUILTIN_ANTIGRAVITY_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/antigravity.yaml");
pub const BUILTIN_CLAUDE_CODE_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/claude-code.yaml");
pub const BUILTIN_CODEX_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/codex.yaml");
pub const BUILTIN_PI_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/pi.yaml");
pub const BUILTIN_OPENCODE_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/opencode.yaml");

#[derive(Debug, Clone)]
pub struct LoadedHarness {
    pub spec: HarnessSpec,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatus {
    pub slug: String,
    pub name: String,
    pub source: String,
    pub detected: bool,
    pub running_processes: Vec<String>,
    pub detected_paths: Vec<String>,
    pub transcript_files: usize,
    pub glob: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileCursor {
    pub last_turn_number: i32,
    pub last_file_len: u64,
    pub session_key: String,
    pub harness: String,
    #[serde(default)] pub session_registered: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatcherState {
    #[serde(default)] pub files: HashMap<String, FileCursor>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarnessSyncReport {
    pub scanned_harnesses: usize,
    pub matched_files: usize,
    pub registered_sessions: usize,
    pub uploaded_turns: usize,
    pub skipped_turns: usize,
    pub active_sessions: Vec<ActiveSyncedSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSyncedSession {
    pub harness: String,
    pub session_key: String,
    pub agent_name: String,
    pub transcript_path: String,
    pub turns_total: usize,
    pub turns_uploaded: usize,
}

fn biome_config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("biome")
}

pub fn default_harnesses_dir() -> PathBuf {
    biome_config_dir().join("harnesses")
}

pub fn default_watcher_state_path() -> PathBuf {
    biome_config_dir().join("watcher_state.json")
}

fn insert_harness_file(by_slug: &mut BTreeMap<String, LoadedHarness>, path: &Path) -> Result<()> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("failed reading harness YAML {}", path.display()))?;
    let spec = HarnessSpec::from_yaml(&raw).with_context(|| format!("invalid harness YAML {}", path.display()))?;
    by_slug.insert(spec.metadata.slug.clone(), LoadedHarness { spec, source: path.display().to_string() });
    Ok(())
}

pub fn load_harnesses(extra_dirs: &[PathBuf], include_builtins: bool) -> Result<Vec<LoadedHarness>> {
    let mut by_slug: BTreeMap<String, LoadedHarness> = BTreeMap::new();
    if include_builtins {
        for (src, raw) in [
            ("builtin:antigravity", BUILTIN_ANTIGRAVITY_HARNESS_YAML),
            ("builtin:claude-code", BUILTIN_CLAUDE_CODE_HARNESS_YAML),
            ("builtin:codex", BUILTIN_CODEX_HARNESS_YAML),
            ("builtin:pi", BUILTIN_PI_HARNESS_YAML),
            ("builtin:opencode", BUILTIN_OPENCODE_HARNESS_YAML),
        ] {
            let spec = HarnessSpec::from_yaml(raw).with_context(|| format!("invalid built-in harness spec `{}`", src))?;
            by_slug.insert(spec.metadata.slug.clone(), LoadedHarness { spec, source: src.to_string() });
        }
    }

    let mut dirs_to_scan = Vec::new();
    let user_dir = default_harnesses_dir();
    if user_dir.is_dir() && (extra_dirs.is_empty() || include_builtins) {
        dirs_to_scan.push(user_dir);
    }
    for d in extra_dirs {
        if d.is_dir() { dirs_to_scan.push(d.clone()); } else if d.is_file() { insert_harness_file(&mut by_slug, d)?; }
    }

    for dir in dirs_to_scan {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| matches!(p.extension().and_then(|s| s.to_str()), Some("yaml" | "yml")))
            .collect();
        entries.sort();
        for p in entries { insert_harness_file(&mut by_slug, &p)?; }
    }
    Ok(by_slug.into_values().collect())
}

pub fn inspect_harnesses(harnesses: &[LoadedHarness], home_dir: &Path) -> Vec<HarnessStatus> {
    let running = detect_running_processes();
    harnesses
        .iter()
        .map(|h| {
            let running_processes: Vec<String> = h.spec.spec.detect.processes.iter()
                .filter(|p| running.contains(&p.to_lowercase())).cloned().collect();
            let detected_paths: Vec<String> = h.spec.spec.detect.paths.iter()
                .map(|p| expand_tilde(p, home_dir)).filter(|p| p.exists()).map(|p| p.display().to_string()).collect();
            let files = expand_glob_pattern(&h.spec.spec.transcripts.glob, home_dir);
            let detected = !running_processes.is_empty() || !detected_paths.is_empty() || !files.is_empty();
            HarnessStatus {
                slug: h.spec.metadata.slug.clone(), name: h.spec.metadata.name.clone(), source: h.source.clone(),
                detected, running_processes, detected_paths, transcript_files: files.len(), glob: h.spec.spec.transcripts.glob.clone(),
            }
        })
        .collect()
}

pub fn test_harness_on_transcript(spec: &HarnessSpec, transcript_path: &Path) -> Result<ExtractedTranscript> {
    let raw = std::fs::read_to_string(transcript_path)
        .with_context(|| format!("failed reading transcript file {}", transcript_path.display()))?;
    spec.extract_turns(transcript_path, &raw).map_err(|e| anyhow::anyhow!("harness extraction failed: {}", e))
}

async fn post_session_sync(
    http: &reqwest::Client,
    srv: &str,
    token: &str,
    body: &SyncSessionTurnRequest,
    send_err: String,
    reject_err: String,
) -> Result<()> {
    let resp = http.post(format!("{}/api/v1/sessions/sync", srv)).bearer_auth(token).json(body).send().await
        .with_context(|| send_err)?;
    check_resp_ctx(resp, &reject_err).await?;
    Ok(())
}

fn is_internal_biome_llm_transcript(extracted: &ExtractedTranscript) -> bool {
    if extracted.cwd.as_deref().is_some_and(|c| c.contains("biome-cli-cwd-")) {
        return true;
    }
    extracted.turns.iter().any(|t| {
        if t.cwd.as_deref().is_some_and(|c| c.contains("biome-cli-cwd-")) {
            return true;
        }
        t.prompt.as_deref().is_some_and(|p| {
            p.contains("You are a concise Biome Scribe")
                || p.contains("You are the Biome Coordinator Decider")
        })
    })
}

pub async fn sync_harnesses_once(
    http: &reqwest::Client,
    server: &str,
    token: &str,
    team_ids: &[Uuid],
    harnesses: &[LoadedHarness],
    home_dir: &Path,
    state_path: &Path,
    update_cli_config: bool,
) -> Result<HarnessSyncReport> {
    let mut state = load_watcher_state(state_path);
    let mut report = HarnessSyncReport { scanned_harnesses: harnesses.len(), ..Default::default() };
    let srv = server.trim_end_matches('/');

    for h in harnesses {
        let files = expand_glob_pattern(&h.spec.spec.transcripts.glob, home_dir);
        report.matched_files += files.len();

        for file_path in files {
            let Ok(meta) = std::fs::symlink_metadata(&file_path) else { continue };
            if !meta.is_file() {
                continue;
            }
            let file_len = meta.len();
            const MAX_TRANSCRIPT_BYTES: u64 = 32 * 1024 * 1024;
            if file_len > MAX_TRANSCRIPT_BYTES {
                continue;
            }
            let key = file_path.to_string_lossy().to_string();
            if state.files.get(&key).is_some_and(|c| c.last_file_len == file_len && c.session_registered) {
                continue;
            }
            let Ok(raw) = read_transcript_file_safe(&file_path, MAX_TRANSCRIPT_BYTES) else { continue };
            let Ok(extracted) = h.spec.extract_turns(&file_path, &raw) else { continue };
            if is_internal_biome_llm_transcript(&extracted) {
                let latest_turn = extracted.turns.iter().map(|t| t.turn_number).max().unwrap_or(0);
                report.skipped_turns += extracted.turns.len();
                state.files.insert(key.clone(), FileCursor {
                    last_turn_number: latest_turn,
                    last_file_len: file_len,
                    session_key: extracted.session_key.clone(),
                    harness: extracted.harness_slug.clone(),
                    session_registered: true,
                });
                continue;
            }

            let prev = state.files.get(&key);
            let prev_last_turn = prev.map(|c| c.last_turn_number).unwrap_or(0);
            let mut session_registered = prev.is_some_and(|c| c.session_registered);
            let (mut max_synced, mut uploaded_for_file) = (prev_last_turn, 0usize);
            const INITIAL_TAIL_TURNS: usize = 5;
            const INITIAL_MAX_FILE_AGE_SECS: u64 = 86_400;
            let file_is_stale_on_init = prev.is_none()
                && meta
                    .modified()
                    .ok()
                    .and_then(|m| std::time::SystemTime::now().duration_since(m).ok())
                    .is_some_and(|age| age.as_secs() > INITIAL_MAX_FILE_AGE_SECS);
            if file_is_stale_on_init {
                let latest_turn = extracted.turns.iter().map(|t| t.turn_number).max().unwrap_or(0);
                report.skipped_turns += extracted.turns.len();
                state.files.insert(key.clone(), FileCursor {
                    last_turn_number: latest_turn,
                    last_file_len: file_len,
                    session_key: extracted.session_key.clone(),
                    harness: extracted.harness_slug.clone(),
                    session_registered: true,
                });
                continue;
            }
            let min_turn_to_sync = if prev.is_none() && extracted.turns.len() > INITIAL_TAIL_TURNS {
                let tail_start = extracted.turns.len() - INITIAL_TAIL_TURNS;
                extracted.turns[tail_start].turn_number.saturating_sub(1)
            } else {
                prev_last_turn
            };
            let session_meta = serde_json::json!({
                "model": extracted.model, "cwd": extracted.cwd, "transcript_path": key, "source": "harness_watcher",
            });

            if !session_registered && extracted.turns.is_empty() {
                let reg_body = SyncSessionTurnRequest {
                    team_ids: team_ids.to_vec(), session_key: extracted.session_key.clone(),
                    agent_name: extracted.agent_name.clone(), harness: extracted.harness_slug.clone(),
                    turn: None, metadata: session_meta.clone(),
                };
                post_session_sync(
                    http, srv, token, &reg_body,
                    format!("failed registering harness `{}` session `{}`", extracted.harness_slug, extracted.session_key),
                    format!("server rejected harness `{}` session registration", extracted.harness_slug),
                ).await?;
                session_registered = true;
                report.registered_sessions += 1;
            }

            for turn in &extracted.turns {
                if turn.turn_number <= min_turn_to_sync {
                    max_synced = max_synced.max(turn.turn_number);
                    report.skipped_turns += 1;
                    continue;
                }
                let req_body = SyncSessionTurnRequest {
                    team_ids: team_ids.to_vec(), session_key: extracted.session_key.clone(),
                    agent_name: extracted.agent_name.clone(), harness: extracted.harness_slug.clone(),
                    turn: Some(AppendSessionTurnRequest {
                        turn_number: Some(turn.turn_number), role: turn.role.clone(), prompt: turn.prompt.clone(),
                        response: Some(turn.response.clone()), content: turn.entry.clone(),
                        metadata: serde_json::json!({
                            "model": turn.model, "cwd": turn.cwd, "transcript_path": key, "source": "harness_watcher",
                        }),
                    }),
                    metadata: session_meta.clone(),
                };
                post_session_sync(
                    http, srv, token, &req_body,
                    format!("failed syncing harness `{}` turn #{}", extracted.harness_slug, turn.turn_number),
                    format!("server rejected harness `{}` turn #{}", extracted.harness_slug, turn.turn_number),
                ).await?;

                if !session_registered { session_registered = true; report.registered_sessions += 1; }
                max_synced = max_synced.max(turn.turn_number);
                uploaded_for_file += 1;
                report.uploaded_turns += 1;
            }

            state.files.insert(key.clone(), FileCursor {
                last_turn_number: max_synced, last_file_len: file_len,
                session_key: extracted.session_key.clone(), harness: extracted.harness_slug.clone(), session_registered,
            });
            if (uploaded_for_file > 0 || session_registered) && update_cli_config {
                if let Ok(mut cfg) = CliConfig::load() {
                    cfg.record_active_session(&extracted.session_key, extracted.cwd.as_deref());
                    let _ = cfg.save();
                }
            }
            report.active_sessions.push(ActiveSyncedSession {
                harness: extracted.harness_slug, session_key: extracted.session_key, agent_name: extracted.agent_name,
                transcript_path: key, turns_total: extracted.turns.len(), turns_uploaded: uploaded_for_file,
            });
        }
    }

    save_watcher_state(state_path, &state)?;
    Ok(report)
}

pub async fn send_presence_heartbeat(
    http: &reqwest::Client,
    server: &str,
    token: &str,
    preferred_harness: Option<&str>,
    harnesses: &[LoadedHarness],
    home_dir: &Path,
) -> Result<biome_core::User> {
    let available: Vec<String> = inspect_harnesses(harnesses, home_dir).into_iter().filter(|s| s.detected).map(|s| s.slug).collect();
    let effective_pref = preferred_harness.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).or_else(|| available.first().cloned());
    let workspace_paths = std::env::current_dir().ok().map(|p| vec![p.to_string_lossy().to_string()]).unwrap_or_default();
    let resp = http
        .post(format!("{}/api/v1/me/presence", server.trim_end_matches('/')))
        .bearer_auth(token)
        .json(&PresenceHeartbeatRequest {
            preferred_harness: effective_pref, available_harnesses: available,
            hostname: std::env::var("HOSTNAME").ok(), workspace_paths,
        })
        .send()
        .await
        .context("failed sending presence heartbeat")?;
    Ok(check_resp_ctx(resp, "presence heartbeat failed").await?.json().await?)
}

pub fn load_watcher_state(path: &Path) -> WatcherState {
    std::fs::read_to_string(path).ok().and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

fn read_transcript_file_safe(path: &Path, max_bytes: u64) -> std::io::Result<String> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
        const O_NOFOLLOW: i32 = 0x8000;
        #[cfg(all(target_os = "linux", not(any(target_arch = "aarch64", target_arch = "arm"))))]
        const O_NOFOLLOW: i32 = 0x20000;
        #[cfg(target_os = "macos")]
        const O_NOFOLLOW: i32 = 0x0100;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        const O_NOFOLLOW: i32 = 0;
        opts.custom_flags(O_NOFOLLOW);
    }
    let f = opts.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut bytes = Vec::new();
    f.take(max_bytes.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "transcript exceeds size limit"));
    }
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn save_watcher_state(path: &Path, state: &WatcherState) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let mut db = std::fs::DirBuilder::new();
        db.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            db.mode(0o700);
        }
        db.create(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(state)?;
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let res = opts.open(&tmp).and_then(|mut f| {
        f.write_all(&bytes)?;
        std::fs::rename(&tmp, path)
    });
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res?;
    Ok(())
}

pub fn expand_tilde(pattern: &str, home_dir: &Path) -> PathBuf {
    if let Some(rest) = pattern.strip_prefix("~/") { home_dir.join(rest) }
    else if pattern == "~" { home_dir.to_path_buf() }
    else { PathBuf::from(pattern) }
}

pub fn expand_glob_pattern(pattern: &str, home_dir: &Path) -> Vec<PathBuf> {
    if pattern.split(['/', '\\']).any(|seg| seg == "..") {
        return Vec::new();
    }
    let expanded = expand_tilde(pattern, home_dir);
    let raw = expanded.to_string_lossy();
    let segments: Vec<&str> = raw.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() || segments.contains(&"..") { return Vec::new(); }
    let mut out = Vec::new();
    walk_glob(&PathBuf::from(if raw.starts_with('/') { "/" } else { "." }), &segments, 0, &mut out);
    out.sort_by(|a, b| {
        let ma = std::fs::symlink_metadata(a).and_then(|m| m.modified()).ok();
        let mb = std::fs::symlink_metadata(b).and_then(|m| m.modified()).ok();
        mb.cmp(&ma).then_with(|| a.cmp(b))
    });
    out
}

fn walk_glob(cur: &Path, segments: &[&str], idx: usize, out: &mut Vec<PathBuf>) {
    walk_glob_depth(cur, segments, idx, 0, out);
}

fn walk_glob_depth(cur: &Path, segments: &[&str], idx: usize, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 32 {
        return;
    }
    let Some(&seg) = segments.get(idx) else {
        if std::fs::symlink_metadata(cur).ok().is_some_and(|m| m.is_file()) {
            out.push(cur.to_path_buf());
        }
        return;
    };
    if seg == "**" {
        walk_glob_depth(cur, segments, idx + 1, depth + 1, out);
        if let Ok(rd) = std::fs::read_dir(cur) {
            for entry in rd.flatten() {
                if entry.file_type().ok().is_some_and(|ft| ft.is_dir()) {
                    walk_glob_depth(&entry.path(), segments, idx, depth + 1, out);
                }
            }
        }
    } else if !seg.contains('*') && !seg.contains('?') {
        let next = cur.join(seg);
        if std::fs::symlink_metadata(&next).ok().is_some_and(|m| !m.file_type().is_symlink()) {
            walk_glob_depth(&next, segments, idx + 1, depth + 1, out);
        }
    } else if let Ok(rd) = std::fs::read_dir(cur) {
        for entry in rd.flatten() {
            if entry.file_type().ok().is_some_and(|ft| !ft.is_symlink())
                && entry.file_name().to_str().is_some_and(|n| wildcard_match(seg, n))
            {
                walk_glob_depth(&entry.path(), segments, idx + 1, depth + 1, out);
            }
        }
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti, mut star_idx, mut match_idx) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) { pi += 1; ti += 1; }
        else if pi < p.len() && p[pi] == '*' { star_idx = Some(pi); match_idx = ti; pi += 1; }
        else if let Some(si) = star_idx { pi = si + 1; match_idx += 1; ti = match_idx; }
        else { return false; }
    }
    while pi < p.len() && p[pi] == '*' { pi += 1; }
    pi == p.len()
}

pub fn detect_running_processes() -> HashSet<String> {
    let mut names = HashSet::new();
    #[cfg(target_os = "linux")]
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for entry in rd.flatten() {
            if entry.file_name().to_str().is_some_and(|s| s.chars().all(|c| c.is_ascii_digit())) {
                if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
                    let t = comm.trim().to_lowercase();
                    if !t.is_empty() { names.insert(t); }
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    if let Ok(output) = std::process::Command::new("ps").args(["-eo", "comm="]).output() {
        if let Ok(text) = String::from_utf8(output.stdout) {
            names.extend(text.lines().map(|l| l.trim().to_lowercase()).filter(|s| !s.is_empty()));
        }
    }
    names
}
