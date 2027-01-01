use crate::local::{default_local_data_dir, local_http_client, read_pid_file, write_private_file};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_ROUTER_PORT: u16 = 17421;
pub const DEFAULT_ROUTER_MODEL_ID: &str = "biome-router-gemma4-e2b";
pub const DEFAULT_ROUTER_HF_REPO: &str = "siliconbiomes/biome-router-gemma4-e2b-gguf";
pub const DEFAULT_ROUTER_GGUF_FILE: &str = "biome-router-q4_k_m.gguf";
pub const DEFAULT_ROUTER_DOWNLOAD_URL: &str =
    "https://huggingface.co/siliconbiomes/biome-router-gemma4-e2b-gguf/resolve/main/biome-router-q4_k_m.gguf";
pub const LLAMA_CPP_RELEASES_API: &str =
    "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=8";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouterSetupProgress {
    pub pid: u32,
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub error: Option<String>,
    pub updated_at_epoch_secs: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouterBootstrapResult {
    pub url: String,
    pub running: bool,
    pub downloading: bool,
    pub pid: Option<u32>,
    pub log_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalRouterStatus {
    pub model_id: String,
    pub hf_repo: String,
    pub gguf_filename: String,
    pub download_url: String,
    pub model_path: PathBuf,
    pub model_downloaded: bool,
    pub model_size_bytes: Option<u64>,
    pub llama_server_bin: Option<PathBuf>,
    pub gpu_detected: bool,
    pub ollama_installed: bool,
    pub ollama_model_ref: String,
    pub url: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub pid_path: PathBuf,
    pub log_path: PathBuf,
    pub pid: Option<u32>,
    pub running: bool,
    pub registered_url: Option<String>,
    pub setup_in_progress: bool,
    pub setup_phase: Option<String>,
    pub setup_downloaded_bytes: Option<u64>,
    pub setup_total_bytes: Option<u64>,
    pub setup_percent: Option<u8>,
    pub setup_error: Option<String>,
    pub setup_log_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouterPullResult {
    pub model_id: String,
    pub url: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub already_present: bool,
    pub llama_server_bin: Option<PathBuf>,
    pub runtime_downloaded: bool,
}

pub fn default_router_models_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("BIOME_MODELS_DIR") {
        if !raw.trim().is_empty() {
            return PathBuf::from(raw.trim()).join(DEFAULT_ROUTER_MODEL_ID);
        }
    }
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("biome")
        .join("models")
        .join(DEFAULT_ROUTER_MODEL_ID)
}

pub fn default_router_model_path() -> PathBuf {
    default_router_models_dir().join(DEFAULT_ROUTER_GGUF_FILE)
}

pub fn default_llama_cpp_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("biome")
        .join("bin")
        .join("llama.cpp")
}

pub fn router_base_url(port: u16) -> String {
    format!("http://127.0.0.1:{}/v1", port)
}

fn find_binary_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

pub fn has_nvidia_gpu() -> bool {
    if Path::new("/dev/nvidiactl").exists() {
        return true;
    }
    Command::new("nvidia-smi")
        .arg("-L")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn has_gpu_acceleration() -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    has_nvidia_gpu()
}

fn find_file_recursive(root: &Path, filename: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 || !root.is_dir() {
        return None;
    }
    let direct = root.join(filename);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, filename, max_depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

pub fn find_llama_server_binary() -> Option<PathBuf> {
    let name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    if let Ok(raw) = std::env::var("BIOME_LLAMA_SERVER_BIN") {
        let p = PathBuf::from(raw.trim());
        if !raw.trim().is_empty() && is_executable_file(&p) {
            return Some(p);
        }
    }
    let managed_dir = default_llama_cpp_dir();
    if let Some(found) = find_file_recursive(&managed_dir, name, 4) {
        if is_executable_file(&found) {
            return Some(found);
        }
    }
    if let Some(local_bin) = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .map(|d| d.join("biome").join("bin").join(name))
    {
        if is_executable_file(&local_bin) {
            return Some(local_bin);
        }
    }
    find_binary_on_path(name)
}

fn select_llama_cpp_asset_names(os: &str, arch: &str, nvidia: bool, names: &[String]) -> Vec<String> {
    let find_matching = |prefix: &str, suffix: &str| -> Option<String> {
        names
            .iter()
            .find(|n| n.starts_with(prefix) && n.ends_with(suffix))
            .cloned()
    };
    match (os, arch) {
        ("macos", "aarch64") => find_matching("llama-", "-bin-macos-arm64.tar.gz")
            .or_else(|| find_matching("llama-", "-bin-macos-arm64.zip"))
            .into_iter()
            .collect(),
        ("macos", "x86_64") => find_matching("llama-", "-bin-macos-x64.tar.gz")
            .or_else(|| find_matching("llama-", "-bin-macos-x64.zip"))
            .into_iter()
            .collect(),
        ("linux", "x86_64") => {
            if nvidia {
                if let Some(main_asset) = find_matching("llama-", "-bin-ubuntu-cuda-12.8-x64.tar.gz") {
                    let mut out = vec![main_asset];
                    if let Some(cudart) = find_matching("cudart-llama-", "-bin-ubuntu-cuda-12.8-x64.tar.gz") {
                        out.push(cudart);
                    }
                    return out;
                }
                if let Some(vk) = find_matching("llama-", "-bin-ubuntu-vulkan-x64.tar.gz") {
                    return vec![vk];
                }
            }
            find_matching("llama-", "-bin-ubuntu-x64.tar.gz")
                .into_iter()
                .collect()
        }
        ("linux", "aarch64") => find_matching("llama-", "-bin-ubuntu-arm64.tar.gz")
            .into_iter()
            .collect(),
        ("windows", "x86_64") => {
            if nvidia {
                if let Some(vk) = find_matching("llama-", "-bin-win-vulkan-x64.zip") {
                    return vec![vk];
                }
            }
            find_matching("llama-", "-bin-win-cpu-x64.zip")
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{}", pid)).exists()
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn router_setup_files(data_dir: &Path) -> (PathBuf, PathBuf) {
    (data_dir.join("router.setup.json"), data_dir.join("router-setup.log"))
}

fn write_setup_progress(path: &Path, progress: &RouterSetupProgress) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(progress) {
        let tmp = path.with_extension("json.tmp");
        if write_private_file(&tmp, &json).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

fn read_setup_progress(path: &Path) -> Option<RouterSetupProgress> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn compute_percent(downloaded: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|&t| t > 0)?;
    let pct = ((downloaded as u128).saturating_mul(100) / (total as u128)).min(100) as u8;
    Some(pct)
}

fn format_bytes_human(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if (bytes as f64) >= GIB {
        format!("{:.2} GiB", (bytes as f64) / GIB)
    } else {
        format!("{:.1} MiB", (bytes as f64) / MIB)
    }
}

async fn download_to_file_with_progress(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    label: &str,
    show_tty_progress: bool,
    mut on_progress: Option<&mut dyn FnMut(u64, Option<u64>)>,
) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed creating directory `{}`", parent.display()))?;
    }
    let part = dest.with_extension("download.part");
    let mut resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed downloading `{}`", url))?;
    if !resp.status().is_success() {
        bail!("download from `{}` failed with HTTP {}", url, resp.status());
    }
    let content_length = resp.content_length();
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&part)
        .with_context(|| format!("failed creating temporary download file `{}`", part.display()))?;
    let mut total: u64 = 0;
    let tty = show_tty_progress && std::io::stderr().is_terminal();
    let mut last_report = Instant::now() - Duration::from_secs(1);
    if let Some(cb) = on_progress.as_mut() {
        cb(0, content_length);
    }
    while let Some(chunk) = resp.chunk().await.context("failed reading download stream")? {
        file.write_all(&chunk).context("failed writing downloaded bytes")?;
        total = total.saturating_add(chunk.len() as u64);
        if last_report.elapsed() >= Duration::from_millis(250) {
            last_report = Instant::now();
            if let Some(cb) = on_progress.as_mut() {
                cb(total, content_length);
            }
            if tty {
                if let Some(pct) = compute_percent(total, content_length) {
                    let tot_str = content_length.map(format_bytes_human).unwrap_or_default();
                    let _ = write!(std::io::stderr(), "\rDownloading {}: {} / {} ({}%)   ", label, format_bytes_human(total), tot_str, pct);
                } else {
                    let _ = write!(std::io::stderr(), "\rDownloading {}: {}   ", label, format_bytes_human(total));
                }
                let _ = std::io::stderr().flush();
            }
        }
    }
    if let Some(cb) = on_progress.as_mut() {
        cb(total, content_length.or(Some(total)));
    }
    if tty {
        let _ = writeln!(std::io::stderr(), "\rDownloaded {}: {}          ", label, format_bytes_human(total));
    }
    file.sync_all().context("failed syncing downloaded file")?;
    drop(file);
    std::fs::rename(&part, dest)
        .with_context(|| format!("failed moving `{}` into `{}`", part.display(), dest.display()))?;
    Ok(total)
}

async fn download_to_file(client: &reqwest::Client, url: &str, dest: &Path) -> Result<u64> {
    let label = dest.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    download_to_file_with_progress(client, url, dest, label, true, None).await
}

fn extract_archive(archive_path: &Path, dest_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dest_dir)
        .with_context(|| format!("failed creating `{}`", dest_dir.display()))?;
    let name = archive_path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let status = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Command::new("tar")
            .args(["-xzf", &archive_path.to_string_lossy(), "-C", &dest_dir.to_string_lossy()])
            .status()
            .context("failed launching `tar` to extract llama.cpp release")?
    } else if name.ends_with(".zip") {
        let tar_try = Command::new("tar")
            .args(["-xf", &archive_path.to_string_lossy(), "-C", &dest_dir.to_string_lossy()])
            .status();
        match tar_try {
            Ok(st) if st.success() => st,
            _ => Command::new("unzip")
                .args(["-o", "-q", &archive_path.to_string_lossy(), "-d", &dest_dir.to_string_lossy()])
                .status()
                .context("failed launching `tar` or `unzip` to extract llama.cpp release")?,
        }
    } else {
        bail!("unsupported llama.cpp archive format `{}`", name);
    };
    if !status.success() {
        bail!("extracting `{}` exited with {}", archive_path.display(), status);
    }
    Ok(())
}

pub async fn ensure_llama_server_installed(force: bool) -> Result<(PathBuf, bool)> {
    if !force {
        if let Some(existing) = find_llama_server_binary() {
            return Ok((existing, false));
        }
    }
    let client = reqwest::Client::builder()
        .user_agent("biome-cli")
        .connect_timeout(Duration::from_secs(20))
        .build()
        .context("failed building HTTP client for llama.cpp release lookup")?;
    let api_url = std::env::var("BIOME_LLAMA_RELEASES_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| LLAMA_CPP_RELEASES_API.to_string());
    let resp = client
        .get(&api_url)
        .send()
        .await
        .with_context(|| format!("failed querying `{}`", api_url))?;
    if !resp.status().is_success() {
        bail!("llama.cpp release lookup failed with HTTP {}", resp.status());
    }
    let releases: Vec<Value> = resp.json().await.context("failed parsing llama.cpp releases JSON")?;
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let nvidia = has_nvidia_gpu();

    let mut chosen_urls: Vec<(String, String)> = Vec::new();
    for rel in releases {
        let tag = rel.get("tag_name").and_then(Value::as_str).unwrap_or("");
        if !tag.starts_with('b') {
            continue;
        }
        let Some(assets) = rel.get("assets").and_then(Value::as_array) else { continue };
        let names: Vec<String> = assets
            .iter()
            .filter_map(|a| a.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        let wanted = select_llama_cpp_asset_names(os, arch, nvidia, &names);
        if wanted.is_empty() {
            continue;
        }
        for name in wanted {
            if let Some(url) = assets
                .iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(name.as_str()))
                .and_then(|a| a.get("browser_download_url").and_then(Value::as_str))
            {
                chosen_urls.push((name, url.to_string()));
            }
        }
        if !chosen_urls.is_empty() {
            break;
        }
    }
    if chosen_urls.is_empty() {
        bail!(
            "no prebuilt llama.cpp release found for {}/{}; install `llama-server` manually or use Ollama (`ollama run hf.co/{}:Q4_K_M`)",
            os, arch, DEFAULT_ROUTER_HF_REPO
        );
    }

    let install_dir = default_llama_cpp_dir();
    if force && install_dir.exists() {
        let _ = std::fs::remove_dir_all(&install_dir);
    }
    std::fs::create_dir_all(&install_dir)
        .with_context(|| format!("failed creating `{}`", install_dir.display()))?;
    let tmp_dir = install_dir.join(".tmp-dl");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir)?;

    for (asset_name, url) in &chosen_urls {
        let archive = tmp_dir.join(asset_name);
        download_to_file(&client, url, &archive).await?;
        extract_archive(&archive, &install_dir)?;
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let bin_name = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
    let Some(bin_path) = find_file_recursive(&install_dir, bin_name, 4) else {
        bail!("downloaded llama.cpp archive did not contain `{}` in `{}`", bin_name, install_dir.display());
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755));
    }
    Ok((bin_path, true))
}

pub async fn is_router_healthy(http: &reqwest::Client, port: u16) -> bool {
    let health_url = format!("http://127.0.0.1:{}/health", port);
    if let Ok(resp) = http.get(&health_url).timeout(Duration::from_millis(600)).send().await {
        if resp.status().is_success() {
            return true;
        }
    }
    let models_url = format!("http://127.0.0.1:{}/v1/models", port);
    if let Ok(resp) = http.get(&models_url).timeout(Duration::from_millis(600)).send().await {
        return resp.status().is_success();
    }
    false
}

pub async fn pull_router_model(
    url_override: Option<String>,
    model_path_override: Option<PathBuf>,
    force: bool,
    with_runtime: bool,
) -> Result<RouterPullResult> {
    pull_router_model_internal(url_override, model_path_override, force, with_runtime, None, true).await
}

async fn pull_router_model_internal(
    url_override: Option<String>,
    model_path_override: Option<PathBuf>,
    force: bool,
    with_runtime: bool,
    progress_file: Option<&Path>,
    show_tty_progress: bool,
) -> Result<RouterPullResult> {
    let url = url_override
        .or_else(|| std::env::var("BIOME_ROUTER_MODEL_URL").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| DEFAULT_ROUTER_DOWNLOAD_URL.to_string());
    let dest = model_path_override.unwrap_or_else(default_router_model_path);
    let my_pid = std::process::id();

    let needs_model_download = if force {
        true
    } else {
        !std::fs::metadata(&dest).is_ok_and(|m| m.is_file() && m.len() > 1024 * 1024)
    };

    let (size_bytes, already_present) = if !needs_model_download {
        let len = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        (len, true)
    } else {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .build()
            .context("failed building download HTTP client")?;
        let mut cb = |downloaded: u64, total: Option<u64>| {
            if let Some(pf) = progress_file {
                write_setup_progress(
                    pf,
                    &RouterSetupProgress {
                        pid: my_pid,
                        phase: "downloading_model".to_string(),
                        downloaded_bytes: downloaded,
                        total_bytes: total,
                        percent: compute_percent(downloaded, total),
                        error: None,
                        updated_at_epoch_secs: now_epoch_secs(),
                    },
                );
            }
        };
        let total = download_to_file_with_progress(
            &client,
            &url,
            &dest,
            DEFAULT_ROUTER_GGUF_FILE,
            show_tty_progress,
            Some(&mut cb),
        )
        .await?;
        (total, false)
    };

    let (llama_server_bin, runtime_downloaded) = if with_runtime {
        if let Some(pf) = progress_file {
            if force || find_llama_server_binary().is_none() {
                write_setup_progress(
                    pf,
                    &RouterSetupProgress {
                        pid: my_pid,
                        phase: "downloading_runtime".to_string(),
                        downloaded_bytes: size_bytes,
                        total_bytes: Some(size_bytes),
                        percent: Some(100),
                        error: None,
                        updated_at_epoch_secs: now_epoch_secs(),
                    },
                );
            }
        }
        match ensure_llama_server_installed(force).await {
            Ok((bin, dl)) => (Some(bin), dl),
            Err(_) => (find_llama_server_binary(), false),
        }
    } else {
        (find_llama_server_binary(), false)
    };

    Ok(RouterPullResult {
        model_id: DEFAULT_ROUTER_MODEL_ID.to_string(),
        url,
        path: dest,
        size_bytes,
        already_present,
        llama_server_bin,
        runtime_downloaded,
    })
}

pub async fn run_router_bootstrap(
    port: u16,
    model_path_override: Option<PathBuf>,
    data_dir_override: Option<PathBuf>,
    ctx_size: u32,
) -> Result<LocalRouterStatus> {
    let (data_dir, _pid_path, _log_path, _url_path, _model_file_path) = router_files(data_dir_override.clone());
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("failed creating local Biome data directory `{}`", data_dir.display()))?;
    let (progress_path, _) = router_setup_files(&data_dir);
    let my_pid = std::process::id();

    let pull_res = pull_router_model_internal(
        None,
        model_path_override.clone(),
        false,
        true,
        Some(&progress_path),
        false,
    )
    .await;

    let pull_info = match pull_res {
        Ok(info) => info,
        Err(e) => {
            write_setup_progress(
                &progress_path,
                &RouterSetupProgress {
                    pid: my_pid,
                    phase: "failed".to_string(),
                    downloaded_bytes: 0,
                    total_bytes: None,
                    percent: None,
                    error: Some(format!("{:#}", e)),
                    updated_at_epoch_secs: now_epoch_secs(),
                },
            );
            return Err(e);
        }
    };

    write_setup_progress(
        &progress_path,
        &RouterSetupProgress {
            pid: my_pid,
            phase: "starting".to_string(),
            downloaded_bytes: pull_info.size_bytes,
            total_bytes: Some(pull_info.size_bytes),
            percent: Some(100),
            error: None,
            updated_at_epoch_secs: now_epoch_secs(),
        },
    );

    match start_local_router(port, model_path_override, Some(data_dir), ctx_size).await {
        Ok(st) => {
            let _ = std::fs::remove_file(&progress_path);
            Ok(st)
        }
        Err(e) => {
            write_setup_progress(
                &progress_path,
                &RouterSetupProgress {
                    pid: my_pid,
                    phase: "failed".to_string(),
                    downloaded_bytes: pull_info.size_bytes,
                    total_bytes: Some(pull_info.size_bytes),
                    percent: Some(100),
                    error: Some(format!("{:#}", e)),
                    updated_at_epoch_secs: now_epoch_secs(),
                },
            );
            Err(e)
        }
    }
}

pub async fn spawn_local_router_bootstrap(
    port: u16,
    model_path_override: Option<PathBuf>,
    data_dir_override: Option<PathBuf>,
    ctx_size: u32,
) -> Result<RouterBootstrapResult> {
    let (data_dir, pid_path, _log_path, url_path, model_file_path) = router_files(data_dir_override);
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("failed creating local Biome data directory `{}`", data_dir.display()))?;
    let (progress_path, setup_log_path) = router_setup_files(&data_dir);
    let url = router_base_url(port);

    if is_router_healthy(&local_http_client(), port).await {
        let _ = write_private_file(&url_path, &format!("{}\n", url));
        let _ = write_private_file(&model_file_path, &format!("{}\n", DEFAULT_ROUTER_MODEL_ID));
        let _ = std::fs::remove_file(&progress_path);
        return Ok(RouterBootstrapResult {
            url,
            running: true,
            downloading: false,
            pid: read_pid_file(&pid_path),
            log_path: setup_log_path,
        });
    }

    if let Some(existing) = read_setup_progress(&progress_path) {
        let active_phase = matches!(
            existing.phase.as_str(),
            "downloading_model" | "downloading_runtime" | "starting"
        );
        if active_phase && is_pid_alive(existing.pid) {
            return Ok(RouterBootstrapResult {
                url,
                running: false,
                downloading: true,
                pid: Some(existing.pid),
                log_path: setup_log_path,
            });
        }
    }

    let bio_bin = std::env::current_exe().context("failed locating current `bio` binary")?;
    let mut log_opts = OpenOptions::new();
    log_opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_opts.mode(0o600);
    }
    let log_out = log_opts
        .open(&setup_log_path)
        .with_context(|| format!("failed opening router setup log `{}`", setup_log_path.display()))?;
    let log_err = log_out.try_clone()?;

    let mut args = vec![
        "router".to_string(),
        "bootstrap".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--data-dir".to_string(),
        data_dir.to_string_lossy().to_string(),
        "--ctx-size".to_string(),
        ctx_size.max(2048).to_string(),
    ];
    if let Some(mp) = &model_path_override {
        args.push("--model-path".to_string());
        args.push(mp.to_string_lossy().to_string());
    }

    let child = Command::new(&bio_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .spawn()
        .with_context(|| format!("failed spawning background router setup via `{}`", bio_bin.display()))?;
    let child_pid = child.id();

    let model_path = model_path_override.unwrap_or_else(default_router_model_path);
    let model_cached = std::fs::metadata(&model_path).is_ok_and(|m| m.is_file() && m.len() > 1024 * 1024);
    let initial_phase = if model_cached { "starting" } else { "downloading_model" };
    write_setup_progress(
        &progress_path,
        &RouterSetupProgress {
            pid: child_pid,
            phase: initial_phase.to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            percent: None,
            error: None,
            updated_at_epoch_secs: now_epoch_secs(),
        },
    );

    Ok(RouterBootstrapResult {
        url,
        running: false,
        downloading: true,
        pid: Some(child_pid),
        log_path: setup_log_path,
    })
}

fn router_files(data_dir_override: Option<PathBuf>) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let data_dir = data_dir_override.unwrap_or_else(default_local_data_dir);
    let pid_path = data_dir.join("router.pid");
    let log_path = data_dir.join("router.log");
    let url_path = data_dir.join("router.url");
    let model_file_path = data_dir.join("router.model");
    (data_dir, pid_path, log_path, url_path, model_file_path)
}

pub async fn router_status(
    port: u16,
    model_path_override: Option<PathBuf>,
    data_dir_override: Option<PathBuf>,
) -> LocalRouterStatus {
    let (data_dir, pid_path, log_path, url_path, _) = router_files(data_dir_override);
    let (setup_progress_path, setup_log_path) = router_setup_files(&data_dir);
    let model_path = model_path_override.unwrap_or_else(default_router_model_path);
    let model_size_bytes = std::fs::metadata(&model_path).ok().filter(|m| m.is_file()).map(|m| m.len());
    let running = is_router_healthy(&local_http_client(), port).await;
    let registered_url = std::fs::read_to_string(&url_path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let setup_progress = if running {
        None
    } else {
        read_setup_progress(&setup_progress_path)
    };
    let (setup_in_progress, setup_phase, setup_downloaded_bytes, setup_total_bytes, setup_percent, setup_error) =
        match setup_progress {
            Some(p) => {
                let active_phase = matches!(
                    p.phase.as_str(),
                    "downloading_model" | "downloading_runtime" | "starting"
                );
                let in_progress = active_phase && is_pid_alive(p.pid);
                if in_progress || p.phase == "failed" {
                    (
                        in_progress,
                        Some(p.phase),
                        Some(p.downloaded_bytes),
                        p.total_bytes,
                        p.percent,
                        p.error,
                    )
                } else {
                    (false, None, None, None, None, None)
                }
            }
            None => (false, None, None, None, None, None),
        };
    LocalRouterStatus {
        model_id: DEFAULT_ROUTER_MODEL_ID.to_string(),
        hf_repo: DEFAULT_ROUTER_HF_REPO.to_string(),
        gguf_filename: DEFAULT_ROUTER_GGUF_FILE.to_string(),
        download_url: DEFAULT_ROUTER_DOWNLOAD_URL.to_string(),
        model_path,
        model_downloaded: model_size_bytes.is_some_and(|n| n > 0),
        model_size_bytes,
        llama_server_bin: find_llama_server_binary(),
        gpu_detected: has_gpu_acceleration(),
        ollama_installed: find_binary_on_path(if cfg!(windows) { "ollama.exe" } else { "ollama" }).is_some(),
        ollama_model_ref: format!("hf.co/{}:Q4_K_M", DEFAULT_ROUTER_HF_REPO),
        url: router_base_url(port),
        port,
        data_dir,
        pid_path: pid_path.clone(),
        log_path,
        pid: read_pid_file(&pid_path),
        running,
        registered_url,
        setup_in_progress,
        setup_phase,
        setup_downloaded_bytes,
        setup_total_bytes,
        setup_percent,
        setup_error,
        setup_log_path,
    }
}

pub async fn start_local_router(
    port: u16,
    model_path_override: Option<PathBuf>,
    data_dir_override: Option<PathBuf>,
    ctx_size: u32,
) -> Result<LocalRouterStatus> {
    let (data_dir, pid_path, log_path, url_path, model_file_path) = router_files(data_dir_override.clone());
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("failed creating local Biome data directory `{}`", data_dir.display()))?;
    let http = local_http_client();
    if is_router_healthy(&http, port).await {
        let _ = write_private_file(&url_path, &format!("{}\n", router_base_url(port)));
        let _ = write_private_file(&model_file_path, &format!("{}\n", DEFAULT_ROUTER_MODEL_ID));
        return Ok(router_status(port, model_path_override, Some(data_dir)).await);
    }

    let model_path = model_path_override.clone().unwrap_or_else(default_router_model_path);
    if !model_path.is_file() {
        bail!(
            "local router model not found at `{}`; run `bio router pull` first (or pass `--model-path <path>`)",
            model_path.display()
        );
    }
    let llama_bin = match find_llama_server_binary() {
        Some(b) => b,
        None => ensure_llama_server_installed(false).await.map_err(|e| {
            anyhow::anyhow!(
                "{}\nAlternatively, run with Ollama: `ollama run hf.co/{}:Q4_K_M`",
                e, DEFAULT_ROUTER_HF_REPO
            )
        })?.0,
    };

    let mut log_opts = OpenOptions::new();
    log_opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        log_opts.mode(0o600);
    }
    let log_out = log_opts
        .open(&log_path)
        .with_context(|| format!("failed opening router log `{}`", log_path.display()))?;
    let log_err = log_out.try_clone()?;

    let mut args = vec![
        "--model".to_string(),
        model_path.to_string_lossy().to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--alias".to_string(),
        DEFAULT_ROUTER_MODEL_ID.to_string(),
        "--jinja".to_string(),
        "--ctx-size".to_string(),
        ctx_size.max(2048).to_string(),
        "--parallel".to_string(),
        "2".to_string(),
    ];
    if has_gpu_acceleration() {
        args.push("-ngl".to_string());
        args.push("99".to_string());
    }

    let mut cmd = Command::new(&llama_bin);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));
    if let Some(lib_dir) = llama_bin.parent() {
        let managed_root = default_llama_cpp_dir();
        let combined = if managed_root != lib_dir && managed_root.is_dir() {
            format!("{}:{}", lib_dir.display(), managed_root.display())
        } else {
            lib_dir.display().to_string()
        };
        #[cfg(target_os = "linux")]
        {
            let next = match std::env::var("LD_LIBRARY_PATH") {
                Ok(prev) if !prev.is_empty() => format!("{}:{}", combined, prev),
                _ => combined,
            };
            cmd.env("LD_LIBRARY_PATH", next);
        }
        #[cfg(target_os = "macos")]
        {
            let next = match std::env::var("DYLD_LIBRARY_PATH") {
                Ok(prev) if !prev.is_empty() => format!("{}:{}", combined, prev),
                _ => combined,
            };
            cmd.env("DYLD_LIBRARY_PATH", next);
        }
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed starting `llama-server` at `{}`", llama_bin.display()))?;

    let pid = child.id();
    let _ = write_private_file(&pid_path, &format!("{}\n", pid));

    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&pid_path);
            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            bail!("local router `llama-server` exited early ({}): {}", status, tail.trim());
        }
        if is_router_healthy(&http, port).await {
            let _ = write_private_file(&url_path, &format!("{}\n", router_base_url(port)));
            let _ = write_private_file(&model_file_path, &format!("{}\n", DEFAULT_ROUTER_MODEL_ID));
            return Ok(router_status(port, Some(model_path), Some(data_dir)).await);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&pid_path);
    let tail = std::fs::read_to_string(&log_path)
        .ok()
        .map(|s| {
            let lines: Vec<&str> = s.lines().collect();
            lines[lines.len().saturating_sub(20)..].join("\n")
        })
        .unwrap_or_default();
    bail!("local router did not become healthy on port {} within 45s (log: {})\n{}", port, log_path.display(), tail)
}

pub async fn stop_local_router(port: u16, data_dir_override: Option<PathBuf>) -> Result<bool> {
    let (data_dir, pid_path, _log_path, url_path, model_file_path) = router_files(data_dir_override);
    let (setup_progress_path, _) = router_setup_files(&data_dir);
    let _ = std::fs::remove_file(&url_path);
    let _ = std::fs::remove_file(&model_file_path);
    let mut stopped_any = false;
    if let Some(progress) = read_setup_progress(&setup_progress_path) {
        if is_pid_alive(progress.pid) {
            let pid_str = progress.pid.to_string();
            #[cfg(unix)]
            let (cmd, args) = ("kill", vec!["-TERM", pid_str.as_str()]);
            #[cfg(windows)]
            let (cmd, args) = ("taskkill", vec!["/PID", pid_str.as_str(), "/F"]);
            let _ = Command::new(cmd)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            stopped_any = true;
        }
        let _ = std::fs::remove_file(&setup_progress_path);
    }
    let Some(pid) = read_pid_file(&pid_path) else {
        return Ok(stopped_any);
    };
    let pid_str = pid.to_string();
    #[cfg(unix)]
    let (cmd, args) = ("kill", vec!["-TERM", pid_str.as_str()]);
    #[cfg(windows)]
    let (cmd, args) = ("taskkill", vec!["/PID", pid_str.as_str(), "/F"]);
    let _ = Command::new(cmd)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = std::fs::remove_file(&pid_path);
    let http = local_http_client();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && is_router_healthy(&http, port).await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(true)
}
