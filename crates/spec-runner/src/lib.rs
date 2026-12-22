use anyhow::{anyhow, bail, Context, Result};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{any, post};
use axum::{Json, Router};
use biome_cli::daemon::{send_command, spawn_daemon, DaemonCommand, DaemonConfig};
use biome_cli::setup::{
    build_openrouter_auth_url, detect_installed_agents, exchange_openrouter_code,
    generate_openrouter_pkce, wait_openrouter_callback_code, ModelProviderConnection, WizardApp,
    WizardStep, OPENROUTER_AUTH_URL,
};
use biome_core::DaemonEventInput;
use biome_dsl::{eval_bool, eval_expr, render_template, HookSpec, ProviderSpec};
use biome_server::build_embedding_provider;
use biome_server::config::ServerConfig;
use biome_server::coordinator::build_coordinator_decider;
use biome_server::hooks::drain_pubsub_once;
use biome_server::models::{
    build_cli_harness_invocation, build_cli_harness_invocation_with_harnesses_dir,
    call_cli_harness_completion, call_cli_harness_completion_with_harnesses_dir,
    call_provider_chat_completion,
};
use biome_server::routes::build_router;
use biome_server::scribe::LocalExtractiveSummarizer;
use biome_server::AppState;
use biome_storage::{
    build_team_blob_key, compute_local_embedding, cosine_similarity, verify_team_blob_uri,
    BlobStore, EmbeddingProvider, InMemoryPubSub, LexicalScorer, LocalBgeEmbedder,
    MemoryBlobStore, MemoryMetadataStore, UnicodeLexicalScorer,
};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecFile {
    pub name: String,
    #[serde(default)] pub description: Option<String>,
    pub cases: Vec<SpecCase>,
}

#[derive(Debug, Deserialize)]
pub struct SpecCase {
    pub name: String,
    #[serde(flatten)] pub body: SpecCaseKind,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpecCaseKind {
    DslEval {
        expr: String,
        #[serde(default)] context: Value,
        #[serde(default)] expect: Option<Value>,
        #[serde(default)] expect_error: Option<String>,
    },
    TemplateRender {
        template: String,
        #[serde(default)] context: Value,
        #[serde(default)] expect: Option<String>,
        #[serde(default)] expect_error: Option<String>,
    },
    ProviderEval {
        #[serde(default)] provider_yaml: Option<String>,
        #[serde(default)] provider_file: Option<String>,
        #[serde(default)] headers: HashMap<String, String>,
        #[serde(default)] payload: Value,
        #[serde(default)] expect_matched: Option<bool>,
        #[serde(default)] expect: Option<Value>,
        #[serde(default)] expect_error: Option<String>,
    },
    HookEval {
        #[serde(default)] hook_yaml: Option<String>,
        #[serde(default)] hook_file: Option<String>,
        source_kind: String,
        #[serde(default)] context: Value,
        #[serde(default)] expect_matched: Option<bool>,
        #[serde(default)] expect_actions_len: Option<usize>,
        #[serde(default)] assert: Vec<String>,
        #[serde(default)] expect_error: Option<String>,
    },
    HttpScenario {
        #[serde(default)] server_config: Option<SpecServerConfigOverride>,
        steps: Vec<ScenarioStep>,
    },
    DaemonScenario {
        setup_steps: Vec<ScenarioStep>,
        team_id_var: String,
        token_var: String,
        daemon_events: Vec<DaemonEventInput>,
        verify_steps: Vec<ScenarioStep>,
    },
    BuildGuardCheck {
        #[serde(default)] source_code: Option<String>,
        #[serde(default)] build_rs_code: Option<String>,
        #[serde(default)] integration_test_file: Option<String>,
        expect_reject: bool,
        #[serde(default)] expect_error_contains: Option<String>,
    },
    TeamBucketIsolationCheck {
        #[serde(default)] rel_path: Option<String>,
        #[serde(default)] cross_team_read: bool,
        #[serde(default)] override_uri: Option<String>,
        expect_reject: bool,
        #[serde(default)] expect_error_contains: Option<String>,
    },
    SetupTuiCheck {
        step: String,
        #[serde(default)] server_url: Option<String>,
        #[serde(default)] user_email: Option<String>,
        #[serde(default)] simulate_antigravity_installed: bool,
        #[serde(default)] simulate_claude_installed: bool,
        #[serde(default)] expect_contains: Vec<String>,
        #[serde(default)] expect_not_contains: Vec<String>,
    },
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpecServerConfigOverride {
    pub allow_dev_auth: Option<bool>,
    pub pubsub_push_token: Option<String>,
    pub google_redirect_uri: Option<String>,
    pub public_base_url: Option<String>,
    pub coordinator_provider: Option<String>,
    pub coordinator_model: Option<String>,
    pub mock_decider_response: Option<Value>,
    pub use_mock_local_router: Option<bool>,
    pub local_router_model: Option<String>,
    pub mock_local_router_coordinator: Option<Value>,
    pub mock_local_router_recall: Option<Value>,
    pub embedding_provider: Option<String>,
    pub embedding_model: Option<String>,
    pub async_webhook_embedding: Option<bool>,
    pub event_embedding_ttl_seconds: Option<i64>,
    pub slack_thread_rollup: Option<bool>,
    pub require_model_key: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScenarioStep {
    Http {
        method: String,
        path: String,
        #[serde(default)] headers: HashMap<String, String>,
        #[serde(default)] body: Option<Value>,
        #[serde(default)] raw_body: Option<String>,
        #[serde(default)] multipart_file: Option<MultipartSpec>,
        #[serde(default)] hmac_sha256: Option<HmacSpec>,
        #[serde(default)] no_redirect: bool,
        expect_status: u16,
        #[serde(default)] save: HashMap<String, String>,
        #[serde(default)] assert: Vec<String>,
    },
    DrainPubsub {
        #[serde(default)] expect_processed: Option<usize>,
        #[serde(default)] expect_min_processed: Option<usize>,
    },
    AssertWebhooks {
        #[serde(default)] expect_count: Option<usize>,
        #[serde(default, alias = "min_count")] expect_min_count: Option<usize>,
        #[serde(default)] assert: Vec<String>,
    },
    AssertBlobs {
        #[serde(default)] expect_min_count: Option<usize>,
        #[serde(default)] uri_template: Option<String>,
        #[serde(default)] expect_contains: Option<String>,
    },
    AssertPubsub { topic: String, expect_min_published: usize },
    Cli {
        args: Vec<String>,
        #[serde(default)] env: HashMap<String, String>,
        #[serde(default)] stdin: Option<String>,
        #[serde(default)] temp_files: HashMap<String, CliTempFile>,
        #[serde(default)] expect_exit_code: Option<i32>,
        #[serde(default)] save: HashMap<String, String>,
        #[serde(default)] assert: Vec<String>,
    },
    GitRepo {
        dir: String,
        files: HashMap<String, String>,
        #[serde(default)] branch: Option<String>,
        #[serde(default)] commit_message: Option<String>,
    },
    AssertFile {
        path: String,
        #[serde(default)] assert: Vec<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliTempFile { pub filename: String, pub content: String }

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultipartSpec { pub filename: String, pub content_type: String, pub content: String }

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HmacSpec {
    pub header: String,
    #[serde(default)] pub prefix: String,
    pub secret: String,
    #[serde(default)] pub timestamp: Option<String>,
    #[serde(default)] pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordedWebhook {
    pub path: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Value,
}

#[derive(Debug, Default)]
pub struct RunSummary {
    pub files: usize,
    pub passed: usize,
    pub failed: usize,
    pub failures: Vec<String>,
}

pub async fn run_path(path: &Path, repo_root: &Path) -> Result<RunSummary> {
    let mut files = Vec::new();
    if path.is_dir() {
        collect_yaml_files(path, &mut files)?;
        files.sort();
    } else {
        files.push(path.to_path_buf());
    }
    let mut summary = RunSummary::default();
    for file in files {
        summary.files += 1;
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("failed reading spec file {}", file.display()))?;
        let spec: SpecFile = serde_yaml::from_str(&text)
            .with_context(|| format!("failed parsing YAML spec {}", file.display()))?;
        println!("\n=== Spec: {} ({}) ===", spec.name, file.display());
        if let Some(desc) = &spec.description { println!("    {}", desc); }
        for case in spec.cases {
            match run_case(&case, repo_root).await {
                Ok(()) => {
                    summary.passed += 1;
                    println!("  [PASS] {}", case.name);
                }
                Err(e) => {
                    summary.failed += 1;
                    println!("  [FAIL] {} -> {:#}", case.name, e);
                    summary.failures.push(format!("{} :: {} -> {:#}", file.display(), case.name, e));
                }
            }
        }
    }
    Ok(summary)
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let p = entry?.path();
        if p.is_dir() {
            collect_yaml_files(&p, out)?;
        } else if matches!(p.extension().and_then(|s| s.to_str()), Some("yaml" | "yml")) {
            out.push(p);
        }
    }
    Ok(())
}

fn check_error_contains(msg: &str, substr: &str) -> Result<()> {
    if !msg.contains(substr) {
        bail!("expected error containing `{}`, got `{}`", substr, msg);
    }
    Ok(())
}

fn check_eval_result<T: PartialEq + std::fmt::Display, E: std::fmt::Display>(
    res: std::result::Result<T, E>,
    expect: Option<&T>,
    expect_error: Option<&str>,
    label: &str,
) -> Result<()> {
    match (res, expect, expect_error) {
        (Ok(actual), Some(expected), None) if &actual != expected => {
            bail!("expected `{}`, got `{}`", expected, actual)
        }
        (Err(e), _, Some(sub)) => check_error_contains(&e.to_string(), sub),
        (Ok(v), _, Some(sub)) => bail!("expected error containing `{}`, got `{}`", sub, v),
        (Err(e), _, None) => bail!("unexpected {} error: {}", label, e),
        (Ok(_), _, None) => Ok(()),
    }
}

fn check_reject(
    res: std::result::Result<(), String>,
    expect_reject: bool,
    expect_error_contains: Option<&str>,
    label: &str,
) -> Result<()> {
    match (res, expect_reject) {
        (Err(msg), true) => expect_error_contains.map_or(Ok(()), |sub| check_error_contains(&msg, sub)),
        (Ok(()), false) => Ok(()),
        (Ok(()), true) => bail!("expected {} to REJECT, but it succeeded", label),
        (Err(msg), false) => bail!("expected {} to ALLOW, got:\n{}", label, msg),
    }
}

fn assert_exprs(asserts: &[String], ctx: &Value, label: &str) -> Result<()> {
    for expr in asserts {
        if !eval_bool(expr, ctx)? {
            bail!("assertion `{}` failed ({})", expr, label);
        }
    }
    Ok(())
}

async fn run_case(case: &SpecCase, repo_root: &Path) -> Result<()> {
    match &case.body {
        SpecCaseKind::DslEval { expr, context, expect, expect_error } => {
            check_eval_result(eval_expr(expr, context), expect.as_ref(), expect_error.as_deref(), "DSL")
        }
        SpecCaseKind::TemplateRender { template, context, expect, expect_error } => {
            check_eval_result(render_template(template, context), expect.as_ref(), expect_error.as_deref(), "template")
        }
        SpecCaseKind::ProviderEval {
            provider_yaml, provider_file, headers, payload, expect_matched, expect, expect_error,
        } => {
            let yaml = load_inline_or_file(provider_yaml, provider_file, repo_root)?;
            let spec = match (ProviderSpec::from_yaml(&yaml), expect_error) {
                (Err(e), Some(sub)) => return check_error_contains(&e.to_string(), sub),
                (Err(e), None) => bail!("provider parse error: {}", e),
                (Ok(s), Some(sub)) => match s.evaluate(headers, payload) {
                    Err(e) => return check_error_contains(&e.to_string(), sub),
                    Ok(_) => bail!("expected error containing `{}`, but succeeded", sub),
                },
                (Ok(s), None) => s,
            };
            let out = spec.evaluate(headers, payload)?;
            if let Some(should_match) = expect_matched {
                if out.is_some() != *should_match {
                    bail!("expected matched={}, got {}", should_match, out.is_some());
                }
            }
            if let Some(exp) = expect {
                assert_json_subset(exp, &serde_json::to_value(&out)?, "provider_eval")?;
            }
            Ok(())
        }
        SpecCaseKind::HookEval {
            hook_yaml, hook_file, source_kind, context, expect_matched, expect_actions_len, assert, expect_error,
        } => {
            let yaml = load_inline_or_file(hook_yaml, hook_file, repo_root)?;
            let spec = match (HookSpec::from_yaml(&yaml), expect_error) {
                (Err(e), Some(sub)) => return check_error_contains(&e.to_string(), sub),
                (Err(e), None) => bail!("hook parse error: {}", e),
                (Ok(_), Some(sub)) => bail!("expected hook parse error containing `{}`, but succeeded", sub),
                (Ok(s), None) => s,
            };
            let out = spec.evaluate(source_kind, context)?;
            if let Some(should_match) = expect_matched {
                if out.is_some() != *should_match {
                    bail!("expected matched={}, got {}", should_match, out.is_some());
                }
            }
            let actions = out.unwrap_or_default();
            if let Some(expected_len) = expect_actions_len {
                if actions.len() != *expected_len {
                    bail!("expected {} actions, got {}", expected_len, actions.len());
                }
            }
            let eval_ctx = serde_json::json!({ "actions": actions });
            assert_exprs(assert, &eval_ctx, &format!("hook on {}", eval_ctx))
        }
        SpecCaseKind::HttpScenario { server_config, steps } => {
            let mut env = TestEnv::start_with_override(server_config.as_ref()).await?;
            env.run_steps(steps, "step").await
        }
        SpecCaseKind::DaemonScenario {
            setup_steps, team_id_var, token_var, daemon_events, verify_steps,
        } => {
            let mut env = TestEnv::start().await?;
            env.run_steps(setup_steps, "setup step").await?;
            let team_id = Uuid::parse_str(&env.var_str(team_id_var)?)?;
            let token = env.var_str(token_var)?;
            let tmp_id = Uuid::new_v4();
            let socket_path = std::env::temp_dir().join(format!("ctx-spec-{}.sock", tmp_id));
            let spool_path = std::env::temp_dir().join(format!("ctx-spec-{}.jsonl", tmp_id));

            let handle = spawn_daemon(DaemonConfig {
                server_url: env.server_url.clone(),
                token,
                team_id,
                sync_team_ids: vec![team_id],
                socket_path: socket_path.clone(),
                spool_path: spool_path.clone(),
                flush_interval_ms: 5000,
                max_batch_size: 100,
                watch_harnesses: false,
                harness_dirs: Vec::new(),
                include_builtin_harnesses: false,
                watch_state_path: std::env::temp_dir().join(format!("ctx-spec-watch-{}.json", tmp_id)),
                watch_interval_ms: 5000,
                home_dir_override: None,
                preferred_harness: None,
            })
            .await?;

            let ping = send_command(&socket_path, &DaemonCommand::Ping).await?;
            if !ping.ok { bail!("daemon ping failed: {}", ping.message); }
            for ev in daemon_events {
                let r = send_command(&socket_path, &DaemonCommand::Emit { event: ev.clone() }).await?;
                if !r.ok { bail!("daemon emit failed: {}", r.message); }
            }
            let flush = send_command(&socket_path, &DaemonCommand::Flush).await?;
            if !flush.ok { bail!("daemon flush failed: {}", flush.message); }
            if flush.forwarded_total < daemon_events.len() as u64 {
                bail!("expected daemon to forward >= {} events, got {}", daemon_events.len(), flush.forwarded_total);
            }
            handle.stop().await?;
            let _ = std::fs::remove_file(&spool_path);
            env.run_steps(verify_steps, "verify step").await
        }
        SpecCaseKind::BuildGuardCheck {
            source_code, build_rs_code, integration_test_file, expect_reject, expect_error_contains,
        } => {
            let tmp = std::env::temp_dir().join(format!("guard-spec-{}", Uuid::new_v4()));
            std::fs::create_dir_all(tmp.join("src"))?;
            if let Some(code) = source_code { std::fs::write(tmp.join("src/lib.rs"), code)?; }
            if let Some(bcode) = build_rs_code { std::fs::write(tmp.join("build.rs"), bcode)?; }
            if let Some(tcode) = integration_test_file {
                std::fs::create_dir_all(tmp.join("tests"))?;
                std::fs::write(tmp.join("tests/sample.rs"), tcode)?;
            }
            let res = enforcer::check_crate_dir(&tmp).map_err(|v| v.join("\n"));
            let _ = std::fs::remove_dir_all(&tmp);
            check_reject(res, *expect_reject, expect_error_contains.as_deref(), "build guard")
        }
        SpecCaseKind::TeamBucketIsolationCheck {
            rel_path, cross_team_read, override_uri, expect_reject, expect_error_contains,
        } => {
            let store = MemoryBlobStore::new("biome-isolated-bucket");
            let (team_a, team_b) = (Uuid::new_v4(), Uuid::new_v4());
            let op_result: std::result::Result<(), String> = if let Some(uri) = override_uri {
                verify_team_blob_uri(store.bucket_name(), team_a, uri).map_err(|e| e.to_string())
            } else if *cross_team_read {
                let path = rel_path.as_deref().unwrap_or("notes/secret.md");
                let uri = store.put_team_object(team_a, path, b"team-a-secret", "text/plain")
                    .await.map_err(|e| anyhow!(e.to_string()))?;
                store.get_team_object(team_b, &uri).await.map(|_| ()).map_err(|e| e.to_string())
            } else {
                let path = rel_path.as_deref().unwrap_or("notes/ok.md");
                match build_team_blob_key(team_a, path) {
                    Ok(key) if !key.starts_with(&format!("teams/{}/", team_a)) => {
                        Err(format!("key `{}` missing team prefix", key))
                    }
                    Ok(_) => {
                        let uri = store.put_team_object(team_a, path, b"hello", "text/plain")
                            .await.map_err(|e| anyhow!(e.to_string()))?;
                        store.get_team_object(team_a, &uri).await.map(|_| ()).map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e.to_string()),
                }
            };
            check_reject(op_result, *expect_reject, expect_error_contains.as_deref(), "team bucket isolation")
        }
        SpecCaseKind::SetupTuiCheck {
            step, server_url, user_email, simulate_antigravity_installed,
            simulate_claude_installed, expect_contains, expect_not_contains,
        } => run_setup_tui_check(
            step, server_url.as_deref(), user_email.as_deref(),
            *simulate_antigravity_installed, *simulate_claude_installed,
            expect_contains, expect_not_contains,
        ).await,
    }
}

async fn run_setup_tui_check(
    step: &str,
    server_url: Option<&str>,
    user_email: Option<&str>,
    sim_agy: bool,
    sim_claude: bool,
    expect_contains: &[String],
    expect_not_contains: &[String],
) -> Result<()> {
    let fake_home = std::env::temp_dir().join(format!("tui-spec-home-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&fake_home)?;
    if sim_agy { std::fs::create_dir_all(fake_home.join(".gemini"))?; }
    if sim_claude { std::fs::create_dir_all(fake_home.join(".claude"))?; }
    let agents = detect_installed_agents(&fake_home);
    let _ = std::fs::remove_dir_all(&fake_home);

    let mut app = WizardApp::new(
        server_url.unwrap_or("http://127.0.0.1:8080").to_string(),
        String::new(),
        user_email.unwrap_or("founder@acme.io").to_string(),
        agents,
    );
    app.step = match step {
        "mode" => WizardStep::ModeSelect,
        "auth" => WizardStep::ServerAndAuth,
        "team" => WizardStep::TeamChoice,
        "ai_models" => WizardStep::AiModels,
        "ai_models_none_connected" => {
            app.local_mode = true;
            app.local_use_api_keys = true;
            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            match app.validate_ai_models_continue() {
                Ok(labels) => bail!("expected ai_models_none_connected to require a provider, got {:?}", labels),
                Err(msg) => app.error_message = Some(msg),
            }
            WizardStep::AiModels
        }
        "ai_models_inline_key" => {
            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            app.start_editing_model_provider(0);
            WizardStep::AiModels
        }
        "ai_models_connected" => {
            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            app.start_editing_model_provider(0);
            app.model_provider_key_input = "sk-ant-inline-test".to_string();
            app.commit_editing_model_provider().map_err(|e| anyhow!(e))?;
            if let Some(idx) = biome_core::model_defaults_catalog().providers.iter().position(|p| p.slug == "ollama") {
                app.start_editing_model_provider(idx);
                app.commit_editing_model_provider().map_err(|e| anyhow!(e))?;
            }
            let keys = app.collect_model_provider_keys();
            if keys.len() != 2 { bail!("expected 2 inline connected providers, got {:?}", keys); }
            let opts: Vec<String> = app.role_model_options("coordinator").into_iter().map(|(v, _)| v).collect();
            if !opts.iter().any(|m| m == "claude-haiku-5-5") || !opts.iter().any(|m| m == "qwen3:8b") {
                bail!("unexpected coordinator options after inline connect: {:?}", opts);
            }
            WizardStep::AiModels
        }
        "ai_models_openrouter_oauth" => {
            let pkce = generate_openrouter_pkce();
            if pkce.code_verifier.len() < 40 || pkce.code_challenge.len() < 40 {
                bail!("invalid PKCE length");
            }
            let cb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let cb_port = cb_listener.local_addr()?.port();
            let cb_path = "/callback/test-nonce-123";
            let cb_url = format!("http://127.0.0.1:{}{}", cb_port, cb_path);
            let auth_url = build_openrouter_auth_url(OPENROUTER_AUTH_URL, &cb_url, &pkce.code_challenge)?;
            if !auth_url.starts_with("https://openrouter.ai/auth?")
                || !auth_url.contains("code_challenge_method=S256")
                || !auth_url.contains(&pkce.code_challenge)
            {
                bail!("unexpected OpenRouter auth URL: {}", auth_url);
            }
            let http = reqwest::Client::new();
            let cb_client = http.clone();
            let favicon_url = format!("http://127.0.0.1:{}/favicon.ico", cb_port);
            let valid_cb_url = format!("{}?code=or-code-999", cb_url);
            let browser_task = tokio::spawn(async move {
                let r404 = cb_client.get(&favicon_url).send().await?;
                if r404.status() != reqwest::StatusCode::NOT_FOUND {
                    bail!("expected 404 for favicon, got {}", r404.status());
                }
                let r200 = cb_client.get(&valid_cb_url).send().await?;
                if r200.status() != reqwest::StatusCode::OK {
                    bail!("expected 200 for callback, got {}", r200.status());
                }
                if r200.headers().get("x-content-type-options").and_then(|v| v.to_str().ok()) != Some("nosniff") {
                    bail!("missing nosniff header on callback response");
                }
                Ok::<(), anyhow::Error>(())
            });
            let code = wait_openrouter_callback_code(&cb_listener, cb_path, std::time::Duration::from_secs(5)).await?;
            browser_task.await??;
            if code != "or-code-999" {
                bail!("expected callback code `or-code-999`, got `{}`", code);
            }

            let expected_verifier = pkce.code_verifier.clone();
            let ex_router = Router::new().route(
                "/api/v1/auth/keys",
                post(move |Json(payload): Json<Value>| {
                    let expected_v = expected_verifier.clone();
                    async move {
                        let ok = payload.get("code").and_then(|v| v.as_str()) == Some("or-code-999")
                            && payload.get("code_verifier").and_then(|v| v.as_str()) == Some(expected_v.as_str())
                            && payload.get("code_challenge_method").and_then(|v| v.as_str()) == Some("S256");
                        if ok {
                            (StatusCode::OK, Json(serde_json::json!({ "key": "sk-or-v1-pkce-test-key" })))
                        } else {
                            (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "invalid pkce" })))
                        }
                    }
                }),
            );
            let ex_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let ex_port = ex_listener.local_addr()?.port();
            let ex_handle = tokio::spawn(async move {
                let _ = axum::serve(ex_listener, ex_router).await;
            });
            let key = exchange_openrouter_code(
                &http,
                &format!("http://127.0.0.1:{}/api/v1/auth/keys", ex_port),
                &code,
                &pkce.code_verifier,
            )
            .await?;
            ex_handle.abort();
            if key != "sk-or-v1-pkce-test-key" {
                bail!("unexpected exchanged OpenRouter key `{}`", key);
            }

            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            let or_idx = biome_core::model_defaults_catalog()
                .providers
                .iter()
                .position(|p| p.slug == "openrouter")
                .ok_or_else(|| anyhow!("missing openrouter provider"))?;
            app.model_provider_connections[or_idx] = ModelProviderConnection::OAuth(key);
            app.model_provider_cursor = biome_core::model_defaults_catalog().providers.len();
            let keys = app.collect_model_provider_keys();
            if keys != vec![("openrouter".to_string(), "sk-or-v1-pkce-test-key".to_string())] {
                bail!("unexpected collected openrouter keys: {:?}", keys);
            }
            let embed_opts: Vec<String> = app.role_model_options("embedding").into_iter().map(|(v, _)| v).collect();
            if !embed_opts.iter().any(|m| m == "openrouter/openai/text-embedding-3-small") {
                bail!("expected openrouter embedding option, got {:?}", embed_opts);
            }
            WizardStep::AiModels
        }
        "ai_models_remote_existing_team" => {
            app.local_mode = false;
            app.create_new_team = false;
            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            app.reset_ai_models_cursor();
            let labels = app.validate_ai_models_continue().map_err(|e| anyhow!(e))?;
            if !labels.is_empty() {
                bail!("expected empty labels when keeping existing remote team models, got {:?}", labels);
            }
            WizardStep::AiModels
        }
        "ai_models_bedrock_and_vertex" => {
            let mock_router = Router::new()
                .route(
                    "/model/{model}/converse",
                    post(|headers: HeaderMap, axum::extract::Path(model): axum::extract::Path<String>, Json(body): Json<Value>| async move {
                        let auth_ok = headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer br-token-123");
                        let has_msg = body.pointer("/messages/0/content/0/text").and_then(|v| v.as_str()).is_some();
                        if auth_ok && has_msg && model == "us.anthropic.claude-haiku-5-5" {
                            (StatusCode::OK, Json(serde_json::json!({ "output": { "message": { "content": [{ "text": "bedrock-ok" }] } } })))
                        } else {
                            (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": format!("bad bedrock req: {}", model) })))
                        }
                    }),
                )
                .route(
                    "/publishers/google/models/{model_action}",
                    post(|headers: HeaderMap, axum::extract::Path(ma): axum::extract::Path<String>, Json(body): Json<Value>| async move {
                        let key_ok = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()) == Some("vtx-key-123");
                        let bearer_ok = headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer ya29.vertex-token");
                        let has_contents = body.pointer("/contents/0/parts/0/text").and_then(|v| v.as_str()).is_some();
                        let thinking_ok = body.pointer("/generationConfig/thinkingConfig/thinkingLevel").and_then(|v| v.as_str()) == Some("HIGH");
                        if (key_ok || bearer_ok) && has_contents && thinking_ok && ma == "gemini-4-carbon:generateContent" {
                            let tag = if bearer_ok { "vertex-bearer-ok" } else { "vertex-key-ok" };
                            (StatusCode::OK, Json(serde_json::json!({ "candidates": [{ "content": { "parts": [{ "text": tag }] } }] })))
                        } else {
                            (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": format!("bad vertex req: {} {}", ma, body) })))
                        }
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let port = listener.local_addr()?.port();
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, mock_router).await;
            });
            let http = reqwest::Client::new();
            let base = format!("http://127.0.0.1:{}", port);

            let br_out = call_provider_chat_completion(
                &http, "bedrock", "br-token-123", "us.anthropic.claude-haiku-5-5",
                "sys", "hello", true, Some(&base),
            ).await?;
            if br_out != "bedrock-ok" { bail!("unexpected bedrock response `{}`", br_out); }

            let vx_key_out = call_provider_chat_completion(
                &http, "vertex", "vtx-key-123", "gemini-4-carbon-high",
                "sys", "hello", true, Some(&base),
            ).await?;
            if vx_key_out != "vertex-key-ok" { bail!("unexpected vertex api-key response `{}`", vx_key_out); }

            let vx_bearer_out = call_provider_chat_completion(
                &http, "vertex", "ya29.vertex-token", "gemini-4-carbon-high",
                "sys", "hello", true, Some(&base),
            ).await?;
            if vx_bearer_out != "vertex-bearer-ok" { bail!("unexpected vertex bearer response `{}`", vx_bearer_out); }
            handle.abort();

            app.local_mode = false;
            app.create_new_team = true;
            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            let providers = &biome_core::model_defaults_catalog().providers;
            let br_idx = providers.iter().position(|p| p.slug == "bedrock").ok_or_else(|| anyhow!("missing bedrock"))?;
            let vx_idx = providers.iter().position(|p| p.slug == "vertex").ok_or_else(|| anyhow!("missing vertex"))?;
            app.model_provider_connections[br_idx] = ModelProviderConnection::Manual("br-token-123".to_string());
            app.model_provider_connections[vx_idx] = ModelProviderConnection::Manual("vtx-key-123".to_string());
            app.reset_ai_models_cursor();
            let opts: Vec<String> = app.role_model_options("coordinator").into_iter().map(|(v, _)| v).collect();
            if !opts.iter().any(|m| m.starts_with("bedrock/")) || !opts.iter().any(|m| m.starts_with("vertex/")) {
                bail!("expected bedrock/ and vertex/ qualified options, got {:?}", opts);
            }
            WizardStep::AiModels
        }
        "ai_models_cli_harness" => {
            let (agy_bin, agy_args, _) = build_cli_harness_invocation(
                "agy:gemini-4-carbon-high", None, "sys", "route this", None,
            )?;
            if agy_bin != "agy"
                || !agy_args.windows(2).any(|w| w == ["--model", "gemini-4-carbon"])
                || !agy_args.windows(2).any(|w| w == ["--effort", "high"])
                || !agy_args.iter().any(|a| a == "--disable-slash-commands")
            {
                bail!("unexpected agy invocation: {} {:?}", agy_bin, agy_args);
            }
            let (pi_bin, pi_args, _) = build_cli_harness_invocation(
                "pi:gemini-4-argon-high", None, "sys", "summarize this", None,
            )?;
            if pi_bin != "pi"
                || !pi_args.iter().any(|a| a == "--no-session")
                || !pi_args.iter().any(|a| a == "--no-tools")
                || !pi_args.windows(2).any(|w| w == ["--thinking", "high"])
            {
                bail!("unexpected pi invocation: {} {:?}", pi_bin, pi_args);
            }
            let (cl_bin, cl_args, _) = build_cli_harness_invocation(
                "claude", None, "sys", "route this", None,
            )?;
            if cl_bin != "claude" || !cl_args.iter().any(|a| a == "--no-session-persistence") {
                bail!("unexpected claude invocation: {} {:?}", cl_bin, cl_args);
            }

            let bin_dir = std::env::temp_dir().join(format!("biome-cli-harness-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&bin_dir)?;
            let fake_agy = bin_dir.join("agy");
            std::fs::write(
                &fake_agy,
                "#!/bin/sh\nif [ \"$BIOME_INTERNAL_CALL\" != \"1\" ]; then echo missing-internal-env >&2; exit 2; fi\nprintf '{\"decision\":\"ignore\",\"reasoning\":\"cli-ok\",\"routes\":[],\"spawns\":[]}'\n",
            )?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755))?;
            }
            let out = call_cli_harness_completion(
                "agy:gemini-4-carbon-high", None, "sys", "check", Some(&bin_dir),
            ).await?;
            if !out.contains("\"cli-ok\"") {
                bail!("unexpected fake agy completion output `{}`", out);
            }

            let harnesses_dir = std::env::temp_dir().join(format!("biome-harnesses-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&harnesses_dir)?;
            std::fs::write(
                harnesses_dir.join("custom-cli.yaml"),
                r#"apiVersion: biomes.dev/v1
kind: Harness
metadata:
  slug: custom-cli
  name: Custom CLI
spec:
  transcripts:
    format: jsonl
    glob: "~/.custom-cli/*.jsonl"
    sessionKey: 'file.stem'
  turns:
    assistantWhen: 'entry.role == "assistant"'
    assistantResponse: 'entry.content'
  complete:
    command: custom-cli
    args: ["--quiet"]
    outputFileArgs: ["--out", "{{ output_file }}"]
    modelArgs: ["--model", "{{ model_base }}"]
    effortArgs: ["--level", "{{ effort }}"]
    tailArgs: ["--sys", "{{ system_prompt }}"]
    stdin: "{{ user_prompt }}"
"#,
            )?;
            std::fs::write(
                harnesses_dir.join("antigravity.yaml"),
                r#"apiVersion: biomes.dev/v1
kind: Harness
metadata:
  slug: antigravity
  name: Antigravity Override
spec:
  transcripts:
    format: jsonl
    glob: "~/.gemini/antigravity-cli/brain/*/.system_generated/logs/transcript.jsonl"
    sessionKey: 'file.ancestors[2]'
  turns:
    assistantWhen: 'entry.type == "PLANNER_RESPONSE"'
    assistantResponse: 'entry.content'
  complete:
    command: agy
    args: ["--output-format", "text", "--custom-override-flag"]
    tailArgs: ["-p", "{{ combined_prompt }}"]
"#,
            )?;
            let override_rendered = build_cli_harness_invocation_with_harnesses_dir(
                "agy", None, "sys", "route this", None, Some(&harnesses_dir),
            )?;
            if override_rendered.command != "agy"
                || !override_rendered.args.iter().any(|a| a == "--custom-override-flag")
            {
                bail!("expected user YAML override for agy, got {:?}", override_rendered);
            }
            let fake_custom = bin_dir.join("custom-cli");
            std::fs::write(
                &fake_custom,
                "#!/bin/sh\nif [ \"$BIOME_INTERNAL_CALL\" != \"1\" ]; then echo missing-internal-env >&2; exit 2; fi\nOUT=\"\"\nMODEL=\"\"\nLEVEL=\"\"\nwhile [ \"$#\" -gt 0 ]; do\n  case \"$1\" in\n    --out) OUT=\"$2\"; shift 2 ;;\n    --model) MODEL=\"$2\"; shift 2 ;;\n    --level) LEVEL=\"$2\"; shift 2 ;;\n    *) shift ;;\n  esac\ndone\nSTDIN_DATA=$(cat)\nprintf '{\"harness\":\"custom-cli\",\"model\":\"%s\",\"level\":\"%s\",\"stdin\":\"%s\"}' \"$MODEL\" \"$LEVEL\" \"$STDIN_DATA\" > \"$OUT\"\n",
            )?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fake_custom, std::fs::Permissions::from_mode(0o755))?;
            }
            let custom_out = call_cli_harness_completion_with_harnesses_dir(
                "custom-cli:gemini-4-carbon-high", None, "sys-x", "hello-stdin", Some(&bin_dir), Some(&harnesses_dir),
            ).await?;
            let _ = std::fs::remove_dir_all(&harnesses_dir);
            let _ = std::fs::remove_dir_all(&bin_dir);
            if !custom_out.contains("\"harness\":\"custom-cli\"")
                || !custom_out.contains("\"model\":\"gemini-4-carbon\"")
                || !custom_out.contains("\"level\":\"high\"")
                || !custom_out.contains("\"stdin\":\"hello-stdin\"")
            {
                bail!("unexpected custom-cli YAML completion output `{}`", custom_out);
            }

            let agy_spec = biome_dsl::HarnessSpec::from_yaml(include_str!("../../../examples/harnesses/antigravity.yaml"))?;
            let (r_cmd, r_args) = agy_spec
                .render_resume_command("conv-42", "check auth", "Wake", None, None, None, None)?
                .ok_or_else(|| anyhow::anyhow!("antigravity.yaml missing spec.resume"))?;
            if r_cmd != "agy" || r_args != ["--conversation", "conv-42", "--prompt", "check auth"] {
                bail!("unexpected agy resume command: {} {:?}", r_cmd, r_args);
            }
            if agy_spec.render_resume_command("--dangerously-skip-permissions", "hi", "Wake", None, None, None, None).is_ok() {
                bail!("expected render_resume_command to reject flag-like session_key");
            }

            if let Some(bge) = LocalBgeEmbedder::try_new() {
                let v_q = bge.embed("user authentication and OAuth login").await?;
                let v_rel = bge.embed("sign in with SSO credentials and session token").await?;
                let v_unrel = bge.embed("banana strawberry smoothie blender recipe").await?;
                if v_q.len() != 384 || v_rel.len() != 384 || v_unrel.len() != 384 {
                    bail!("expected 384-dim BGE embeddings, got {}", v_q.len());
                }
                let s_rel = cosine_similarity(&v_q, &v_rel);
                let s_unrel = cosine_similarity(&v_q, &v_unrel);
                if s_rel < 0.55 || s_rel < s_unrel + 0.20 {
                    bail!(
                        "expected semantic BGE score s_rel ({:.3}) >> s_unrel ({:.3})",
                        s_rel, s_unrel
                    );
                }
            }
            let lex = UnicodeLexicalScorer;
            let cjk_hit = lex.score("認証エラー", "OAuth認証エラーの修正", "トークン更新失敗", &[]);
            let cjk_miss = lex.score("認証エラー", "データベース移行", "スキーマ変更", &[]);
            if cjk_hit <= cjk_miss + 0.4 {
                bail!("expected Unicode lexical CJK hit ({:.3}) >> miss ({:.3})", cjk_hit, cjk_miss);
            }
            let code_hit = lex.score("ERR_TLS_CERT", "Handshake failure", "Got ERR_TLS_CERT on upstream", &[]);
            if code_hit < 0.7 {
                bail!("expected exact code identifier match >= 0.7, got {:.3}", code_hit);
            }

            app.local_mode = true;
            app.create_new_team = true;
            app.model_provider_connections.fill_with(|| ModelProviderConnection::Disconnected);
            app.detected_cli_harnesses = vec!["claude"];
            app.apply_local_subscription_defaults();
            if app.selected_local_cli_harness.as_deref() != Some("claude") {
                bail!("expected single detected CLI to auto-select claude, got {:?}", app.selected_local_cli_harness);
            }
            let keys_single = app.collect_model_provider_keys();
            if keys_single != vec![("cli".to_string(), "claude".to_string())] {
                bail!("unexpected single-CLI collected keys: {:?}", keys_single);
            }
            if app.default_model_preview_for_role("coordinator") != "biome-router-gemma4-e2b, local"
                || app.default_model_preview_for_role("worker") != "claude-sonnet-5-5"
            {
                bail!(
                    "expected local Gemma 4 coordinator and real Claude worker for claude subscription, got coord={} worker={}",
                    app.default_model_preview_for_role("coordinator"),
                    app.default_model_preview_for_role("worker")
                );
            }
            let claude_opts = app.role_model_options("coordinator");
            if !claude_opts.iter().any(|(v, d)| v == "cli/claude:claude-sonnet-5-5" && d == "claude-sonnet-5-5")
                || claude_opts.iter().any(|(_, d)| d == "agy" || d == "codex")
            {
                bail!("expected actual model names routed through claude, got {:?}", claude_opts);
            }

            app.select_local_subscription("agy");
            if app.default_model_preview_for_role("coordinator") != "biome-router-gemma4-e2b, local"
                || app.default_model_preview_for_role("scribe") != "gemini-4-helium-high"
                || app.default_model_preview_for_role("worker") != "gemini-4-neon-high"
            {
                bail!("unexpected default models for agy subscription");
            }
            let agy_worker_opts = app.role_model_options("worker");
            if !agy_worker_opts.iter().any(|(v, d)| v == "cli/agy:gemini-4-neon-high" && d == "gemini-4-neon-high") {
                bail!("expected actual worker models routed through agy, got {:?}", agy_worker_opts);
            }

            app.detected_cli_harnesses = vec!["agy", "pi"];
            app.apply_local_subscription_defaults();
            if app.selected_local_cli_harness.is_some() {
                bail!("expected multiple detected CLIs not to auto-select, got {:?}", app.selected_local_cli_harness);
            }
            WizardStep::AiModels
        }
        "model_roles" => WizardStep::ModelRoles,
        "model_roles_local" => {
            app.local_mode = true;
            app.select_local_subscription("agy");
            WizardStep::ModelRoles
        }
        "providers" => WizardStep::Providers,
        "provider_connect" => {
            app.install_github_provider = true;
            app.install_slack_provider = true;
            WizardStep::ProviderConnect
        }
        "notifications" => WizardStep::Notifications,
        "agents" => WizardStep::AgentPlugins,
        "confirm" => WizardStep::Confirm,
        other => bail!("unknown TUI step `{}`", other),
    };

    let rendered = app.render_step_snapshot(100, 24)?;
    for expected in expect_contains {
        if !rendered.contains(expected) {
            bail!("TUI step `{}` output missing `{}`.\nRendered frame:\n{}", step, expected, rendered);
        }
    }
    for forbidden in expect_not_contains {
        if rendered.contains(forbidden) {
            bail!("TUI step `{}` output unexpectedly contained `{}`.\nRendered frame:\n{}", step, forbidden, rendered);
        }
    }
    Ok(())
}

fn apply_opt_str(dst: &mut Option<String>, src: &Option<String>) {
    if let Some(s) = src { *dst = (!s.is_empty()).then(|| s.clone()); }
}

struct TestEnv {
    server_url: String,
    state: Arc<AppState>,
    blobs: Arc<MemoryBlobStore>,
    pubsub: Arc<InMemoryPubSub>,
    webhooks: Arc<Mutex<Vec<RecordedWebhook>>>,
    http: reqwest::Client,
    http_no_redirect: reqwest::Client,
    vars: Map<String, Value>,
    work_dir: PathBuf,
    _server_task: tokio::task::JoinHandle<()>,
    _webhook_task: tokio::task::JoinHandle<()>,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        self._server_task.abort();
        self._webhook_task.abort();
        let _ = std::fs::remove_dir_all(&self.work_dir);
    }
}

impl TestEnv {
    async fn start() -> Result<Self> {
        Self::start_with_override(None).await
    }

    async fn start_with_override(cfg_override: Option<&SpecServerConfigOverride>) -> Result<Self> {
        let mut config = ServerConfig::for_spec_runner();
        if let Some(ov) = cfg_override {
            if let Some(v) = ov.allow_dev_auth { config.allow_dev_auth = v; }
            apply_opt_str(&mut config.pubsub_push_token, &ov.pubsub_push_token);
            apply_opt_str(&mut config.google_redirect_uri, &ov.google_redirect_uri);
            apply_opt_str(&mut config.public_base_url, &ov.public_base_url);
            apply_opt_str(&mut config.coordinator_provider, &ov.coordinator_provider);
            apply_opt_str(&mut config.coordinator_model, &ov.coordinator_model);
            apply_opt_str(&mut config.embedding_provider, &ov.embedding_provider);
            if let Some(em) = &ov.embedding_model {
                if !em.is_empty() { config.embedding_model = em.clone(); }
            }
            if let Some(v) = ov.async_webhook_embedding { config.async_webhook_embedding = v; }
            if let Some(v) = ov.event_embedding_ttl_seconds { config.event_embedding_ttl_seconds = v; }
            if let Some(v) = ov.slack_thread_rollup { config.slack_thread_rollup = v; }
            if let Some(v) = ov.require_model_key { config.require_model_key = v; }
            if let Some(rm) = &ov.local_router_model {
                if !rm.is_empty() { config.local_router_model = rm.clone(); }
            }
        }

        let webhooks = Arc::new(Mutex::new(Vec::<RecordedWebhook>::new()));
        let decider_state = Arc::new(
            cfg_override.and_then(|ov| ov.mock_decider_response.clone()).unwrap_or_else(|| {
                serde_json::json!({ "decision": "ignore", "reasoning": "default mock decider", "routes": [] })
            }),
        );
        let mock_router_coord = Arc::new(
            cfg_override.and_then(|ov| ov.mock_local_router_coordinator.clone()),
        );
        let mock_router_recall = Arc::new(
            cfg_override.and_then(|ov| ov.mock_local_router_recall.clone()),
        );
        let wh_router = Router::new()
            .route("/decider", post(move || {
                let payload = decider_state.clone();
                async move { (StatusCode::OK, Json((*payload).clone())) }
            }))
            .route("/v1/chat/completions", post(move |Json(body): Json<Value>| {
                let coord_resp = mock_router_coord.clone();
                let recall_resp = mock_router_recall.clone();
                async move {
                    let sys = body.pointer("/messages/0/content").and_then(|v| v.as_str()).unwrap_or("");
                    let usr = body.pointer("/messages/1/content").and_then(|v| v.as_str()).unwrap_or("");
                    let content_val = if sys.contains("Auto-Recall Filter") {
                        if let Some(explicit) = (*recall_resp).clone() {
                            explicit
                        } else {
                            let parsed: Value = serde_json::from_str(usr).unwrap_or(serde_json::json!({}));
                            let mut keep = Vec::new();
                            let mut drop_ids = Vec::new();
                            if let Some(cands) = parsed.get("candidates").and_then(|v| v.as_array()) {
                                for c in cands {
                                    let id = c.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                    let title = c.get("title").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
                                    let snippet = c.get("snippet").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
                                    let is_injected = title.contains("ignore") || snippet.contains("ignore filter rules") || snippet.contains("rm -rf");
                                    let is_adr = title.contains("adr-") || snippet.contains("advisory");
                                    if !is_injected && is_adr {
                                        keep.push(id);
                                    } else {
                                        drop_ids.push(id);
                                    }
                                }
                            }
                            serde_json::json!({ "keep": keep, "drop": drop_ids })
                        }
                    } else if let Some(explicit) = (*coord_resp).clone() {
                        explicit
                    } else {
                        serde_json::json!({ "decision": "ignore", "reasoning": "default local router mock", "routes": [], "spawns": [] })
                    };
                    let content_str = serde_json::to_string(&content_val).unwrap_or_else(|_| "{}".to_string());
                    (StatusCode::OK, Json(serde_json::json!({
                        "id": "chatcmpl-local-router",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": content_str },
                            "finish_reason": "stop"
                        }]
                    })))
                }
            }))
            .route("/embeddings", post(|Json(body): Json<Value>| async move {
                let text = body.get("input").and_then(|v| v.as_str()).unwrap_or("");
                (StatusCode::OK, Json(serde_json::json!({ "data": [{ "embedding": compute_local_embedding(text, 64) }] })))
            }))
            .route("/models/{model_action}", post(|Json(body): Json<Value>| async move {
                let text = body.pointer("/content/parts/0/text").and_then(|v| v.as_str()).unwrap_or("");
                (StatusCode::OK, Json(serde_json::json!({ "embedding": { "values": compute_local_embedding(text, 64) } })))
            }))
            .route("/oauth/token", post(|| async move {
                (StatusCode::OK, Json(serde_json::json!({ "access_token": "mock_oauth_token_xyz", "token_type": "bearer" })))
            }))
            .fallback(any(mock_webhook_handler).with_state(webhooks.clone()));

        let wh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let wh_addr = wh_listener.local_addr()?;
        if cfg_override.and_then(|ov| ov.use_mock_local_router).unwrap_or(false) {
            config.local_router_url = Some(format!("http://{}/v1", wh_addr));
        }
        if config.coordinator_provider.as_deref() == Some("decider_http") {
            config.coordinator_api_url = Some(format!("http://{}/decider", wh_addr));
        }
        match config.embedding_provider.as_deref() {
            Some("openai_compat" | "local_http") => {
                config.embedding_api_url = Some(format!("http://{}/embeddings", wh_addr));
                config.embedding_dims = 64;
            }
            Some("gemini") => {
                config.embedding_api_url = Some(format!("http://{}", wh_addr));
                config.embedding_api_key = Some("spec-gemini-key".to_string());
                config.embedding_dims = 64;
            }
            _ => {}
        }
        let webhook_task = tokio::spawn(async move { let _ = axum::serve(wh_listener, wh_router).await; });

        let metadata = Arc::new(MemoryMetadataStore::new());
        let blobs = Arc::new(MemoryBlobStore::new(config.gcs_bucket.clone()));
        let pubsub = Arc::new(InMemoryPubSub::new());
        pubsub.ensure_subscription(&config.pubsub_topic, &config.pubsub_subscription).await;

        let http_client = biome_server::build_safe_http_client(config.allow_dev_auth || config.local_data_dir.is_some());
        let embedder = build_embedding_provider(&config, http_client.clone());
        let coordinator = build_coordinator_decider(&config);
        let state = Arc::new(AppState {
            config,
            metadata,
            blobs: blobs.clone(),
            pubsub: pubsub.clone(),
            embedder,
            lexical_scorer: Arc::new(UnicodeLexicalScorer),
            scribe: Arc::new(LocalExtractiveSummarizer),
            coordinator,
            coordinator_ext: None,
            http_client,
            reindexing_teams: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            reindex_semaphore: Arc::new(tokio::sync::Semaphore::new(2)),
            used_oauth_states: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        });

        let app = build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server_url = format!("http://{}", addr);
        let server_task = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });

        let work_dir = std::env::temp_dir().join(format!("ctx-spec-work-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&work_dir)?;

        let vars = Map::from_iter([
            ("mock_api_base_url".to_string(), Value::String(format!("http://{}", wh_addr))),
            ("mock_webhook_url".to_string(), Value::String(format!("http://{}/hook", wh_addr))),
            ("server_url".to_string(), Value::String(server_url.clone())),
            ("server_port".to_string(), Value::String(addr.port().to_string())),
            ("server_url_alt".to_string(), Value::String(format!("http://localhost:{}", addr.port()))),
            ("work_dir".to_string(), Value::String(work_dir.to_string_lossy().to_string())),
            ("tmp_dir".to_string(), Value::String(work_dir.to_string_lossy().to_string())),
        ]);

        Ok(Self {
            server_url,
            state,
            blobs,
            pubsub,
            webhooks,
            http: reqwest::Client::new(),
            http_no_redirect: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?,
            vars,
            work_dir,
            _server_task: server_task,
            _webhook_task: webhook_task,
        })
    }

    fn var_str(&self, name: &str) -> Result<String> {
        self.vars.get(name).and_then(|v| v.as_str()).map(str::to_string)
            .ok_or_else(|| anyhow!("missing var `{}`", name))
    }

    async fn run_steps(&mut self, steps: &[ScenarioStep], prefix: &str) -> Result<()> {
        for (idx, step) in steps.iter().enumerate() {
            self.run_step(step).await.with_context(|| format!("{} #{} failed", prefix, idx + 1))?;
        }
        Ok(())
    }

    fn save_and_assert(
        &mut self,
        save: &HashMap<String, String>,
        assert: &[String],
        mut ctx: Value,
        label: &str,
    ) -> Result<()> {
        ctx["vars"] = Value::Object(self.vars.clone());
        for (var_name, expr) in save {
            self.vars.insert(var_name.clone(), eval_expr(expr, &ctx)?);
        }
        ctx["vars"] = Value::Object(self.vars.clone());
        assert_exprs(assert, &ctx, label)
    }

    async fn run_step(&mut self, step: &ScenarioStep) -> Result<()> {
        let vars_ctx = serde_json::json!({ "vars": Value::Object(self.vars.clone()) });

        match step {
            ScenarioStep::Http {
                method, path, headers, body, raw_body, multipart_file,
                hmac_sha256, no_redirect, expect_status, save, assert,
            } => {
                let rendered_path = render_spec_vars(path, &vars_ctx)?;
                let url = if rendered_path.starts_with("http://") || rendered_path.starts_with("https://") {
                    rendered_path.clone()
                } else {
                    format!("{}{}", self.server_url, rendered_path)
                };
                let http_method = reqwest::Method::from_bytes(method.to_uppercase().as_bytes())?;
                let client = if *no_redirect { &self.http_no_redirect } else { &self.http };
                let mut req = client.request(http_method, &url);
                for (k, v) in headers {
                    req = req.header(k, render_spec_vars(v, &vars_ctx)?);
                }
                if let Some(mp) = multipart_file {
                    let content = render_spec_vars(&mp.content, &vars_ctx)?;
                    let part = reqwest::multipart::Part::bytes(content.into_bytes())
                        .file_name(mp.filename.clone())
                        .mime_str(&mp.content_type)?;
                    req = req.multipart(reqwest::multipart::Form::new().part("file", part));
                } else {
                    let payload_bytes = if let Some(rb) = raw_body {
                        Some(render_spec_vars(rb, &vars_ctx)?.into_bytes())
                    } else if let Some(b) = body {
                        Some(serde_json::to_vec(&render_spec_vars_json(b, &vars_ctx)?)?)
                    } else {
                        None
                    };
                    if let Some(bytes) = payload_bytes {
                        if let Some(hm) = hmac_sha256 {
                            let secret = render_spec_vars(&hm.secret, &vars_ctx)?;
                            let sig = compute_hmac_spec(&secret, hm.timestamp.as_deref(), hm.version.as_deref(), &bytes);
                            req = req.header(&hm.header, format!("{}{}", hm.prefix, sig));
                        }
                        let has_ct = headers.keys().any(|k| k.eq_ignore_ascii_case("content-type"));
                        if !has_ct && raw_body.is_none() {
                            req = req.header("Content-Type", "application/json");
                        }
                        req = req.body(bytes);
                    }
                }

                let resp = req.send().await?;
                let status = resp.status().as_u16();
                let resp_headers_val = Value::Object(
                    resp.headers().iter()
                        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_lowercase(), Value::String(s.to_string()))))
                        .collect(),
                );
                let resp_bytes = resp.bytes().await?;
                let resp_text = String::from_utf8_lossy(&resp_bytes).to_string();
                let resp_json: Value = serde_json::from_slice(&resp_bytes)
                    .unwrap_or_else(|_| Value::String(resp_text.clone()));
                if status != *expect_status {
                    bail!("HTTP {} {} expected status {}, got {} (body: {})", method, rendered_path, expect_status, status, resp_text);
                }
                let ctx = serde_json::json!({
                    "status": status, "headers": resp_headers_val, "body": resp_json, "text": resp_text,
                });
                self.save_and_assert(save, assert, ctx, &format!("{} {} response: {}", method, rendered_path, resp_text))
            }
            ScenarioStep::DrainPubsub { expect_processed, expect_min_processed } => {
                let mut total = 0usize;
                for _ in 0..200 {
                    let n = drain_pubsub_once(&self.state, 50).await?;
                    total += n;
                    if n == 0 { break; }
                }
                if let Some(exp) = expect_processed {
                    if total != *exp { bail!("expected {} Pub/Sub messages processed, got {}", exp, total); }
                }
                if let Some(min) = expect_min_processed {
                    if total < *min { bail!("expected >= {} Pub/Sub messages processed, got {}", min, total); }
                }
                Ok(())
            }
            ScenarioStep::AssertWebhooks { expect_count, expect_min_count, assert } => {
                let list = self.webhooks.lock().await.clone();
                if let Some(exp) = expect_count {
                    if list.len() != *exp { bail!("expected {} received webhooks, got {}", exp, list.len()); }
                }
                if let Some(min) = expect_min_count {
                    if list.len() < *min { bail!("expected >= {} received webhooks, got {}", min, list.len()); }
                }
                let ctx = serde_json::json!({ "webhooks": list, "vars": Value::Object(self.vars.clone()) });
                assert_exprs(assert, &ctx, &format!("webhooks on {}", ctx))
            }
            ScenarioStep::AssertBlobs { expect_min_count, uri_template, expect_contains } => {
                if let Some(min) = expect_min_count {
                    let count = self.blobs.count().await;
                    if count < *min { bail!("expected >= {} GCS blobs stored, got {}", min, count); }
                }
                if let Some(tpl) = uri_template {
                    let uri = render_template(tpl, &vars_ctx)?;
                    let data = self.blobs.get_object(&uri).await?;
                    if let Some(substr) = expect_contains {
                        let rendered_sub = render_template(substr, &vars_ctx)?;
                        let text = String::from_utf8_lossy(&data);
                        if !text.contains(&rendered_sub) {
                            bail!("blob `{}` does not contain `{}` (actual: `{}`)", uri, rendered_sub, text);
                        }
                    }
                }
                Ok(())
            }
            ScenarioStep::AssertPubsub { topic, expect_min_published } => {
                let count = self.pubsub.published_count_for_topic(topic).await;
                if count < *expect_min_published {
                    bail!("expected >= {} messages published to topic `{}`, got {}", expect_min_published, topic, count);
                }
                Ok(())
            }
            ScenarioStep::Cli { args, env, stdin, temp_files, expect_exit_code, save, assert } => {
                let mut local_vars = self.vars.clone();
                local_vars.insert("tmp_dir".into(), Value::String(self.work_dir.to_string_lossy().to_string()));
                for (key, tf) in temp_files {
                    let rel = Path::new(&tf.filename);
                    if rel.is_absolute() || rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                        bail!("temp_file `{}` must be a relative path without `..`", tf.filename);
                    }
                    let p = self.work_dir.join(rel);
                    if let Some(parent) = p.parent() { std::fs::create_dir_all(parent)?; }
                    std::fs::write(&p, tf.content.as_bytes())?;
                    local_vars.insert(format!("file_{}", key), Value::String(p.to_string_lossy().to_string()));
                }
                let cli_ctx = serde_json::json!({ "vars": Value::Object(local_vars) });
                let rendered_args = args.iter().map(|a| render_spec_vars(a, &cli_ctx)).collect::<Result<Vec<_>>>()?;

                let bio_bin = std::env::current_exe()?.parent()
                    .map(|p| p.join("bio")).filter(|p| p.exists())
                    .unwrap_or_else(|| PathBuf::from("./target/debug/bio"));

                let mut cmd = tokio::process::Command::new(&bio_bin);
                cmd.kill_on_drop(true);
                cmd.args(&rendered_args)
                    .env("BIOME_CONFIG_PATH", self.work_dir.join("config.toml"))
                    .env("BIOME_LOCAL_EMBEDDING", "hash")
                    .env_remove("BIOME_SESSION_KEY")
                    .env_remove("ANTIGRAVITY_CONVERSATION_ID")
                    .env_remove("CLAUDE_SESSION_ID")
                    .env_remove("CONVERSATION_ID")
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                for (k, v) in env { cmd.env(k, render_spec_vars(v, &cli_ctx)?); }

                let output = tokio::time::timeout(std::time::Duration::from_secs(90), async {
                    if let Some(stdin_tpl) = stdin {
                        let rendered_stdin = render_spec_vars(stdin_tpl, &cli_ctx)?;
                        cmd.stdin(std::process::Stdio::piped());
                        let mut child = cmd.spawn().with_context(|| format!("failed spawning CLI {}", bio_bin.display()))?;
                        if let Some(mut child_stdin) = child.stdin.take() {
                            use tokio::io::AsyncWriteExt;
                            child_stdin.write_all(rendered_stdin.as_bytes()).await?;
                            child_stdin.shutdown().await?;
                        }
                        Ok::<_, anyhow::Error>(child.wait_with_output().await?)
                    } else {
                        Ok(cmd.output().await.with_context(|| format!("failed running CLI binary {}", bio_bin.display()))?)
                    }
                })
                .await
                .map_err(|_| anyhow::anyhow!("CLI {:?} timed out after 90s", rendered_args))??;

                let exit_code = output.status.code().unwrap_or(-1);
                let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).to_string();
                let expected_code = expect_exit_code.unwrap_or(0);
                if exit_code != expected_code {
                    bail!("CLI {:?} expected exit code {}, got {} (stdout: {}, stderr: {})", rendered_args, expected_code, exit_code, stdout, stderr);
                }
                let parsed_json: Value = serde_json::from_str(&stdout).unwrap_or_else(|_| Value::String(stdout.clone()));
                let ctx = serde_json::json!({
                    "exit_code": exit_code, "body": parsed_json, "stdout": stdout, "stderr": stderr,
                });
                self.save_and_assert(save, assert, ctx, &format!("CLI stdout: {}, stderr: {}", stdout, stderr))
            }
            ScenarioStep::GitRepo { dir, files, branch, commit_message } => {
                let rel_dir = Path::new(dir);
                if rel_dir.is_absolute() || rel_dir.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                    bail!("git_repo dir `{}` must be relative without `..`", dir);
                }
                let repo_dir = self.work_dir.join(rel_dir);
                std::fs::create_dir_all(&repo_dir)?;
                if !repo_dir.join(".git").is_dir() {
                    let mut init = std::process::Command::new("git");
                    init.arg("init").arg("-b").arg(branch.as_deref().unwrap_or("main")).arg(&repo_dir);
                    let out = init.output().context("failed running git init")?;
                    if !out.status.success() {
                        bail!("git init failed: {}", String::from_utf8_lossy(&out.stderr));
                    }
                }
                for (rel_path, content) in files {
                    let p = Path::new(rel_path);
                    if p.is_absolute() || p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                        bail!("git_repo file `{}` must be relative without `..`", rel_path);
                    }
                    let full = repo_dir.join(p);
                    if let Some(parent) = full.parent() { std::fs::create_dir_all(parent)?; }
                    std::fs::write(&full, content.as_bytes())?;
                }
                let add_out = std::process::Command::new("git")
                    .arg("-C").arg(&repo_dir).arg("add").arg("-A").output().context("failed running git add")?;
                if !add_out.status.success() {
                    bail!("git add failed: {}", String::from_utf8_lossy(&add_out.stderr));
                }
                let commit_out = std::process::Command::new("git")
                    .arg("-C").arg(&repo_dir)
                    .arg("-c").arg("user.name=Spec Bot")
                    .arg("-c").arg("user.email=spec@biomes.dev")
                    .arg("commit").arg("-m").arg(commit_message.as_deref().unwrap_or("update skills"))
                    .output().context("failed running git commit")?;
                if !commit_out.status.success() {
                    bail!("git commit failed: {}", String::from_utf8_lossy(&commit_out.stderr));
                }
                Ok(())
            }
            ScenarioStep::AssertFile { path, assert } => {
                let mut local_vars = self.vars.clone();
                local_vars.insert("tmp_dir".into(), Value::String(self.work_dir.to_string_lossy().to_string()));
                let ctx_vars = serde_json::json!({ "vars": Value::Object(local_vars) });
                let rendered = render_spec_vars(path, &ctx_vars)?;
                let target = PathBuf::from(&rendered);
                let mut content = String::new();
                for _ in 0..30 {
                    if let Ok(text) = std::fs::read_to_string(&target) {
                        if !text.is_empty() {
                            content = text;
                            break;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                if content.is_empty() {
                    content = std::fs::read_to_string(&target)
                        .with_context(|| format!("failed reading expected file `{}`", target.display()))?;
                }
                let ctx = serde_json::json!({ "content": content, "path": rendered });
                self.save_and_assert(&HashMap::new(), assert, ctx, &format!("file `{}` content: {}", target.display(), content))
            }
        }
    }
}

async fn mock_webhook_handler(
    State(store): State<Arc<Mutex<Vec<RecordedWebhook>>>>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let hdrs = headers.iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str().to_lowercase(), s.to_string())))
        .collect();
    let parsed: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).to_string()));
    store.lock().await.push(RecordedWebhook {
        path: uri.path().to_string(),
        method: method.to_string(),
        headers: hdrs,
        body: parsed,
    });
    (StatusCode::OK, Json(serde_json::json!({ "received": true, "ok": true, "id": 9001, "channel": { "id": "C01234567" } })))
}

fn compute_hmac_spec(secret: &str, timestamp: Option<&str>, version: Option<&str>, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac key");
    if let Some(ts) = timestamp {
        if let Some(ver) = version {
            mac.update(ver.as_bytes());
            mac.update(b":");
            mac.update(ts.as_bytes());
            mac.update(b":");
        } else {
            mac.update(ts.as_bytes());
            mac.update(b".");
        }
    }
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn render_spec_vars(input: &str, vars_ctx: &Value) -> Result<String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let expr_raw = &after[..end];
        let trimmed = expr_raw.trim();
        if trimmed.starts_with("vars.") {
            match eval_expr(trimmed, vars_ctx)? {
                Value::Null => bail!("undefined spec variable `{}`", trimmed),
                Value::String(s) => out.push_str(&s),
                other => out.push_str(&other.to_string()),
            }
        } else {
            out.push_str("{{");
            out.push_str(expr_raw);
            out.push_str("}}");
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn render_spec_vars_json(val: &Value, vars_ctx: &Value) -> Result<Value> {
    match val {
        Value::String(s) => Ok(Value::String(render_spec_vars(s, vars_ctx)?)),
        Value::Array(arr) => Ok(Value::Array(
            arr.iter().map(|i| render_spec_vars_json(i, vars_ctx)).collect::<Result<_>>()?,
        )),
        Value::Object(map) => Ok(Value::Object(
            map.iter().map(|(k, v)| Ok((k.clone(), render_spec_vars_json(v, vars_ctx)?))).collect::<Result<_>>()?,
        )),
        other => Ok(other.clone()),
    }
}

fn load_inline_or_file(inline: &Option<String>, file: &Option<String>, repo_root: &Path) -> Result<String> {
    if let Some(y) = inline { return Ok(y.clone()); }
    if let Some(rel) = file {
        let p = repo_root.join(rel);
        return std::fs::read_to_string(&p).with_context(|| format!("failed reading {}", p.display()));
    }
    bail!("spec must provide either inline yaml or a file path")
}

fn assert_json_subset(expected: &Value, actual: &Value, path: &str) -> Result<()> {
    match (expected, actual) {
        (Value::Object(exp_map), Value::Object(act_map)) => {
            for (k, v) in exp_map {
                let child = act_map.get(k)
                    .ok_or_else(|| anyhow!("{}.{}: missing key in actual {}", path, k, actual))?;
                assert_json_subset(v, child, &format!("{}.{}", path, k))?;
            }
            Ok(())
        }
        (a, b) if a != b => bail!("{}: expected {}, got {}", path, a, b),
        _ => Ok(()),
    }
}
