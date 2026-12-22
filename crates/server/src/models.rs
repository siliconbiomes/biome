use crate::secrets::resolve_team_secret;
use crate::AppState;
use biome_core::{
    default_base_url_for_model_provider, default_model_for_role, format_configured_model_spec,
    normalize_model_provider, parse_provider_model_spec, provider_requires_api_key,
    required_secret_for_model_provider, BiomeError, BiomeResult, TeamModelConfig,
    UpdateTeamModelConfigRequest,
};
use biome_storage::{EmbeddingProvider, GeminiEmbeddingProvider, HttpEmbeddingProvider};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

pub fn allows_local_model_providers(state: &AppState) -> bool {
    state.config.local_data_dir.is_some() || state.config.allow_dev_auth
}

pub fn resolve_local_router_endpoint(config: &crate::config::ServerConfig) -> Option<(String, String)> {
    let default_model = if config.local_router_model.trim().is_empty() {
        "biome-router-gemma4-e2b".to_string()
    } else {
        config.local_router_model.trim().to_string()
    };
    if let Some(raw) = config.local_router_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(norm) = normalize_local_openai_base_url(raw) {
            return Some((norm, default_model));
        }
    }
    if let Some(dir) = config.local_data_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let base_dir = std::path::Path::new(dir);
        if let Ok(raw) = std::fs::read_to_string(base_dir.join("router.url")) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if let Ok(norm) = normalize_local_openai_base_url(trimmed) {
                    let model = std::fs::read_to_string(base_dir.join("router.model"))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(default_model);
                    return Some((norm, model));
                }
            }
        }
    }
    None
}

fn normalize_local_openai_base_url(raw: &str) -> BiomeResult<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok("http://127.0.0.1:11434/v1".to_string());
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{}", trimmed)
    };
    let mut parsed = reqwest::Url::parse(&with_scheme)
        .map_err(|_| BiomeError::BadRequest(format!("invalid local model base URL `{}`", raw)))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BiomeError::BadRequest("local model base URL must use http:// or https://".into()));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BiomeError::BadRequest("local model base URL must not contain credentials".into()));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(BiomeError::BadRequest("local model base URL must not contain query or fragment".into()));
    }
    let clean_path = parsed.path().trim_end_matches('/');
    let next_path = if clean_path.ends_with("/v1") {
        clean_path.to_string()
    } else if clean_path.is_empty() {
        "/v1".to_string()
    } else {
        format!("{}/v1", clean_path)
    };
    parsed.set_path(&next_path);
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

async fn resolve_secret_or_env(state: &Arc<AppState>, team_id: Uuid, name: &str) -> Option<(String, &'static str)> {
    if let Ok(val) = resolve_team_secret(state, team_id, name).await {
        if !val.trim().is_empty() {
            return Some((val, "team_secret"));
        }
    }
    if let Ok(val) = std::env::var(name) {
        if !val.trim().is_empty() {
            return Some((val, "server_env"));
        }
    }
    None
}

async fn resolve_local_model_base_url_with_source(
    state: &Arc<AppState>, team_id: Uuid, provider: &str,
) -> BiomeResult<(String, &'static str)> {
    if !allows_local_model_providers(state) {
        return Err(BiomeError::BadRequest(format!(
            "local model provider `{}` is only available in local mode",
            provider
        )));
    }
    let (candidate, src) = if let Some((val, src)) = resolve_secret_or_env(state, team_id, "LOCAL_MODEL_BASE_URL").await {
        (normalize_local_openai_base_url(&val)?, src)
    } else if normalize_model_provider(provider) == Some("local") {
        if let Some((router_url, _)) = resolve_local_router_endpoint(&state.config) {
            (router_url, "local_router")
        } else {
            (default_base_url_for_model_provider(provider).unwrap_or("http://127.0.0.1:17421/v1").to_string(), "default")
        }
    } else if normalize_model_provider(provider) == Some("ollama") {
        if let Ok(val) = std::env::var("OLLAMA_HOST") {
            if !val.trim().is_empty() {
                (normalize_local_openai_base_url(&val)?, "server_env")
            } else {
                (default_base_url_for_model_provider(provider).unwrap_or("http://127.0.0.1:11434/v1").to_string(), "default")
            }
        } else {
            (default_base_url_for_model_provider(provider).unwrap_or("http://127.0.0.1:11434/v1").to_string(), "default")
        }
    } else {
        (default_base_url_for_model_provider(provider).unwrap_or("http://127.0.0.1:11434/v1").to_string(), "default")
    };
    crate::validate_egress_url(&state.config, &candidate).await?;
    Ok((candidate, src))
}

pub async fn resolve_provider_api_key(
    state: &Arc<AppState>, team_id: Uuid, provider: &str,
) -> Option<(String, &'static str)> {
    let norm = normalize_model_provider(provider)?;
    if norm == "cli" {
        if state.config.local_data_dir.is_none() {
            return None;
        }
        return resolve_secret_or_env(state, team_id, "BIOME_CLI_HARNESS")
            .await
            .or_else(|| Some(("auto".to_string(), "local_cli")));
    }
    if !provider_requires_api_key(norm) {
        if !allows_local_model_providers(state) {
            return None;
        }
        let base_from_team_secret = resolve_team_secret(state, team_id, "LOCAL_MODEL_BASE_URL")
            .await
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        if base_from_team_secret {
            return resolve_team_secret(state, team_id, "LOCAL_MODEL_API_KEY")
                .await
                .ok()
                .filter(|v| !v.trim().is_empty())
                .map(|v| (v, "team_secret"))
                .or_else(|| Some((String::new(), "local_no_key")));
        }
        return resolve_secret_or_env(state, team_id, "LOCAL_MODEL_API_KEY")
            .await
            .or_else(|| Some((String::new(), "local_no_key")));
    }
    let secret_name = required_secret_for_model_provider(norm)?;
    if let Some(found) = resolve_secret_or_env(state, team_id, secret_name).await {
        return Some(found);
    }
    if norm == "bedrock" {
        if let Some(found) = resolve_secret_or_env(state, team_id, "BEDROCK_API_KEY").await {
            return Some(found);
        }
    }
    if norm == "vertex" {
        for alt in ["GOOGLE_CLOUD_API_KEY", "VERTEX_ACCESS_TOKEN"] {
            if let Some(found) = resolve_secret_or_env(state, team_id, alt).await {
                return Some(found);
            }
        }
    }
    if norm == "gemini" {
        let cfg = &state.config;
        let key = cfg
            .coordinator_api_key
            .as_deref()
            .filter(|_| cfg.coordinator_provider.as_deref() == Some("gemini"))
            .or_else(|| cfg.embedding_api_key.as_deref().filter(|_| cfg.embedding_provider.as_deref() == Some("gemini")))
            .filter(|k| !k.trim().is_empty());
        if let Some(k) = key {
            return Some((k.to_string(), "server_env"));
        }
    }
    None
}

pub async fn require_provider_api_key(
    state: &Arc<AppState>, team_id: Uuid, provider: &str, role: &str,
) -> BiomeResult<String> {
    let norm = normalize_model_provider(provider).ok_or_else(|| {
        BiomeError::BadRequest(format!(
            "unsupported model provider `{}` for role `{}` (supported: anthropic, gemini, openai, openrouter, bedrock, vertex, cli, ollama, local)",
            provider, role
        ))
    })?;
    if !provider_requires_api_key(norm) {
        if norm == "cli" && state.config.local_data_dir.is_none() {
            return Err(BiomeError::BadRequest("local CLI harness provider (`cli/...`) is only available in local mode".into()));
        }
        if matches!(norm, "ollama" | "local") && !allows_local_model_providers(state) {
            return Err(BiomeError::BadRequest(format!("local model provider `{}` is only available in local mode", norm)));
        }
        return Ok(String::new());
    }
    let secret_name = required_secret_for_model_provider(norm).unwrap_or("API_KEY");
    resolve_provider_api_key(state, team_id, norm)
        .await
        .map(|(key, _)| key)
        .ok_or_else(|| {
            BiomeError::BadRequest(format!(
                "missing required API key `{}` for provider `{}` (role: {}); set it with `bio secret set {} --value <key>`",
                secret_name, norm, role, secret_name
            ))
        })
}

pub async fn compute_auto_default_team_model_config(state: &Arc<AppState>, team_id: Uuid) -> TeamModelConfig {
    let has_anthropic = resolve_provider_api_key(state, team_id, "anthropic").await.is_some();
    let has_gemini = resolve_provider_api_key(state, team_id, "gemini").await.is_some();
    let mut cfg = if has_anthropic && has_gemini {
        TeamModelConfig::default_for_team(team_id)
    } else if has_gemini {
        TeamModelConfig::default_for_single_provider(team_id, "gemini")
    } else if resolve_provider_api_key(state, team_id, "openai").await.is_some() {
        TeamModelConfig::default_for_single_provider(team_id, "openai")
    } else if has_anthropic {
        TeamModelConfig::default_for_single_provider(team_id, "anthropic")
    } else {
        let mut cloud_cfg = None;
        for prov in ["openrouter", "bedrock", "vertex"] {
            if resolve_provider_api_key(state, team_id, prov).await.is_some() {
                cloud_cfg = Some(TeamModelConfig::default_for_single_provider(team_id, prov));
                break;
            }
        }
        if let Some(found) = cloud_cfg {
            found
        } else if state.config.local_data_dir.is_some()
            && resolve_team_secret(state, team_id, "BIOME_CLI_HARNESS").await.ok().is_some_and(|v| !v.trim().is_empty())
        {
            TeamModelConfig::default_for_single_provider(team_id, "cli")
        } else if allows_local_model_providers(state)
            && resolve_team_secret(state, team_id, "LOCAL_MODEL_BASE_URL").await.ok().is_some_and(|v| !v.trim().is_empty())
        {
            TeamModelConfig::default_for_single_provider(team_id, "ollama")
        } else {
            TeamModelConfig::default_for_team(team_id)
        }
    };
    if allows_local_model_providers(state) {
        if let Some((_, router_model)) = resolve_local_router_endpoint(&state.config) {
            cfg.coordinator_provider = "local".to_string();
            cfg.coordinator_model = router_model;
        }
    }
    cfg
}

fn resolve_role_pair(sp: &str, sm: &str, ap: &str, am: &str, role: &str) -> (String, String) {
    let (p, m) = (sp.trim(), sm.trim());
    if p.is_empty() || p.eq_ignore_ascii_case("default") {
        (ap.to_string(), am.to_string())
    } else if m.is_empty() || m.eq_ignore_ascii_case("default") {
        (p.to_string(), default_model_for_role(p, role).unwrap_or(am).to_string())
    } else {
        (p.to_string(), m.to_string())
    }
}

pub fn resolve_stored_model_config(stored: &TeamModelConfig, auto: &TeamModelConfig) -> TeamModelConfig {
    let (cp, cm) = resolve_role_pair(
        &stored.coordinator_provider, &stored.coordinator_model,
        &auto.coordinator_provider, &auto.coordinator_model, "coordinator",
    );
    let (sp, sm) = resolve_role_pair(
        &stored.scribe_provider, &stored.scribe_model,
        &auto.scribe_provider, &auto.scribe_model, "scribe",
    );
    let (ep, em) = resolve_role_pair(
        &stored.embedding_provider, &stored.embedding_model,
        &auto.embedding_provider, &auto.embedding_model, "embedding",
    );
    TeamModelConfig {
        team_id: stored.team_id,
        coordinator_provider: cp,
        coordinator_model: cm,
        scribe_provider: sp,
        scribe_model: sm,
        embedding_provider: ep,
        embedding_model: em,
        updated_at: stored.updated_at,
    }
}

pub async fn resolve_team_model_config_pair(
    state: &Arc<AppState>, team_id: Uuid,
) -> BiomeResult<(TeamModelConfig, TeamModelConfig, bool)> {
    let auto = compute_auto_default_team_model_config(state, team_id).await;
    if let Some(stored) = state.metadata.get_team_model_config(team_id).await? {
        let resolved = resolve_stored_model_config(&stored, &auto);
        return Ok((stored, resolved, true));
    }
    Ok((TeamModelConfig::all_defaults(team_id), auto, false))
}

pub async fn resolve_effective_team_model_config(
    state: &Arc<AppState>, team_id: Uuid,
) -> BiomeResult<(TeamModelConfig, bool)> {
    let (_, resolved, explicit) = resolve_team_model_config_pair(state, team_id).await?;
    Ok((resolved, explicit))
}

fn apply_role_update(
    provider: &mut String, model: &mut String, spec: &Option<String>,
    provider_opt: &Option<String>, model_opt: &Option<String>, role: &str,
) -> BiomeResult<()> {
    if let Some(s) = spec {
        let (p, m) = parse_provider_model_spec(s, role).map_err(BiomeError::BadRequest)?;
        *provider = p;
        *model = m;
        return Ok(());
    }
    if let Some(p) = provider_opt {
        *provider = normalize_model_provider(p)
            .ok_or_else(|| BiomeError::BadRequest(format!("unsupported {} provider `{}`", role, p)))?
            .to_string();
    }
    if let Some(m) = model_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !m.eq_ignore_ascii_case("default") {
            biome_core::validate_model_identifier(m).map_err(BiomeError::BadRequest)?;
        }
        *model = m.to_string();
    }
    Ok(())
}

pub fn apply_model_update_request(
    base: &TeamModelConfig, req: &UpdateTeamModelConfigRequest,
) -> BiomeResult<TeamModelConfig> {
    let mut next = base.clone();
    apply_role_update(
        &mut next.coordinator_provider, &mut next.coordinator_model,
        &req.coordinator, &req.coordinator_provider, &req.coordinator_model, "coordinator",
    )?;
    apply_role_update(
        &mut next.scribe_provider, &mut next.scribe_model,
        &req.scribe, &req.scribe_provider, &req.scribe_model, "scribe",
    )?;
    apply_role_update(
        &mut next.embedding_provider, &mut next.embedding_model,
        &req.embedding, &req.embedding_provider, &req.embedding_model, "embedding",
    )?;
    next.updated_at = chrono::Utc::now();
    Ok(next)
}

pub async fn build_team_models_status_json(
    state: &Arc<AppState>, team_id: Uuid, stored: &TeamModelConfig, resolved: &TeamModelConfig, explicit: bool,
) -> serde_json::Value {
    let coord_key = resolve_provider_api_key(state, team_id, &resolved.coordinator_provider).await;
    let scribe_key = resolve_provider_api_key(state, team_id, &resolved.scribe_provider).await;
    let mut embed_provider = resolved.embedding_provider.as_str();
    let mut embed_model = resolved.embedding_model.as_str();
    let mut embed_key = resolve_provider_api_key(state, team_id, embed_provider).await;
    let is_local_embedded_bge = state.config.local_data_dir.is_some()
        && state.embedder.backend_name() == "local_bge_small"
        && ((stored.embedding_provider.trim().eq_ignore_ascii_case("default") && embed_key.is_none())
            || (embed_provider == "local" && embed_model.eq_ignore_ascii_case("bge-small-en-v1.5")));
    if is_local_embedded_bge {
        embed_provider = "local";
        embed_model = "bge-small-en-v1.5";
        embed_key = Some((String::new(), "local_embedded"));
    }

    let role_json = |sp: &str, sm: &str, rp: &str, rm: &str, key: &Option<(String, &'static str)>| json!({
        "configured": format_configured_model_spec(sp, sm),
        "is_default": sp.trim().eq_ignore_ascii_case("default") || sm.trim().eq_ignore_ascii_case("default"),
        "provider": rp,
        "model": rm,
        "spec": format!("{}/{}", rp, rm),
        "required_secret": required_secret_for_model_provider(rp),
        "key_present": key.is_some(),
        "key_source": key.as_ref().map(|(_, s)| *s).unwrap_or("missing"),
    });

    json!({
        "team_id": team_id,
        "explicit": explicit,
        "require_model_key": state.config.require_model_key,
        "all_keys_ready": coord_key.is_some() && scribe_key.is_some() && embed_key.is_some(),
        "coordinator": role_json(&stored.coordinator_provider, &stored.coordinator_model, &resolved.coordinator_provider, &resolved.coordinator_model, &coord_key),
        "scribe": role_json(&stored.scribe_provider, &stored.scribe_model, &resolved.scribe_provider, &resolved.scribe_model, &scribe_key),
        "embedding": role_json(&stored.embedding_provider, &stored.embedding_model, embed_provider, embed_model, &embed_key),
        "updated_at": resolved.updated_at,
    })
}

pub enum LlmChatTarget<'a> {
    Anthropic { api_key: &'a str },
    Gemini { api_base: &'a str, api_key: &'a str },
    Bedrock { endpoint_base: &'a str, api_key: &'a str },
    Vertex { endpoint_base: &'a str, api_key: &'a str, bearer_auth: bool },
    OpenAiCompat { endpoint: &'a str, api_key: Option<&'a str>, label: &'a str },
}

fn validate_cloud_slug(raw: &str, label: &str, max_len: usize) -> BiomeResult<String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.len() < 2
        || clean.len() > max_len
        || !clean.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || clean.starts_with('-')
        || clean.ends_with('-')
    {
        return Err(BiomeError::BadRequest(format!("invalid {} `{}`", label, raw)));
    }
    Ok(clean)
}

async fn resolve_first_cloud_slug(
    state: &Arc<AppState>, team_id: Uuid, keys: &[&str], label: &str, max_len: usize, allow_team_secret: bool,
) -> BiomeResult<Option<String>> {
    for key in keys {
        let found = if allow_team_secret {
            resolve_secret_or_env(state, team_id, key).await.map(|(v, _)| v)
        } else {
            std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
        };
        if let Some(val) = found {
            return Ok(Some(validate_cloud_slug(&val, label, max_len)?));
        }
    }
    Ok(None)
}

pub async fn resolve_bedrock_endpoint_base(
    state: &Arc<AppState>, team_id: Uuid, allow_team_secret: bool,
) -> BiomeResult<String> {
    let region = resolve_first_cloud_slug(
        state, team_id, &["AWS_REGION", "BEDROCK_REGION", "AWS_DEFAULT_REGION"], "AWS Bedrock region", 32, allow_team_secret,
    )
    .await?
    .unwrap_or_else(|| "us-east-1".to_string());
    Ok(format!("https://bedrock-runtime.{}.amazonaws.com", region))
}

pub async fn resolve_vertex_endpoint_base(
    state: &Arc<AppState>, team_id: Uuid, allow_team_secret: bool,
) -> BiomeResult<String> {
    let Some(project_id) = resolve_first_cloud_slug(
        state, team_id, &["VERTEX_PROJECT_ID", "GOOGLE_CLOUD_PROJECT", "GCP_PROJECT_ID"], "Vertex AI project ID", 64, allow_team_secret,
    ).await? else {
        return Ok("https://aiplatform.googleapis.com/v1".to_string());
    };
    let location = resolve_first_cloud_slug(
        state, team_id, &["VERTEX_LOCATION", "GOOGLE_CLOUD_LOCATION"], "Vertex AI location", 32, allow_team_secret,
    )
    .await?
    .unwrap_or_else(|| "global".to_string());
    let host = if location == "global" {
        "aiplatform.googleapis.com".to_string()
    } else {
        format!("{}-aiplatform.googleapis.com", location)
    };
    Ok(format!("https://{}/v1/projects/{}/locations/{}", host, project_id, location))
}

enum GoogleAuth<'a> {
    HeaderKey(&'a str),
    Bearer(&'a str),
}

#[allow(clippy::too_many_arguments)]
fn build_google_generate_content_req(
    http: &reqwest::Client,
    url_base: &str,
    path_prefix: &str,
    auth: GoogleAuth<'_>,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    json_mode: bool,
    temperature: Option<f64>,
) -> BiomeResult<reqwest::RequestBuilder> {
    biome_core::validate_model_identifier(model).map_err(BiomeError::BadRequest)?;
    let (base_model, thinking) = biome_core::split_thinking_suffix(model);
    let encoded_model = biome_core::percent_encode_unreserved(base_model);
    let url = format!("{}/{}/{}:generateContent", url_base.trim_end_matches('/'), path_prefix, encoded_model);
    let mut gen_cfg = json!({ "temperature": temperature.unwrap_or(0.1) });
    if let Some(level) = thinking {
        gen_cfg["thinkingConfig"] = json!({ "thinkingLevel": level.to_ascii_uppercase() });
    }
    if json_mode {
        gen_cfg["responseMimeType"] = json!("application/json");
    }
    let builder = match auth {
        GoogleAuth::HeaderKey(k) => http.post(&url).header("x-goog-api-key", k),
        GoogleAuth::Bearer(k) => http.post(&url).bearer_auth(k),
    };
    Ok(builder.json(&json!({
        "systemInstruction": { "parts": [{ "text": system_prompt }] },
        "contents": [{ "role": "user", "parts": [{ "text": user_prompt }] }],
        "generationConfig": gen_cfg,
    })))
}

fn join_text_parts(arr: &[serde_json::Value]) -> String {
    arr.iter()
        .map(|item| item.get("text").and_then(|t| t.as_str()).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

pub async fn call_llm_chat(
    http: &reqwest::Client,
    target: LlmChatTarget<'_>,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    json_mode: bool,
    temperature: Option<f64>,
) -> BiomeResult<String> {
    let (label, kind, req) = match target {
        LlmChatTarget::Anthropic { api_key } => (
            "anthropic",
            0u8,
            http.post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": model,
                    "max_tokens": 1024,
                    "system": system_prompt,
                    "messages": [{ "role": "user", "content": user_prompt }],
                })),
        ),
        LlmChatTarget::Gemini { api_base, api_key } => {
            let req = build_google_generate_content_req(
                http, api_base, "models", GoogleAuth::HeaderKey(api_key), model, system_prompt, user_prompt, json_mode, temperature,
            )?;
            ("gemini", 1u8, req)
        }
        LlmChatTarget::Vertex { endpoint_base, api_key, bearer_auth } => {
            let auth = if bearer_auth { GoogleAuth::Bearer(api_key) } else { GoogleAuth::HeaderKey(api_key) };
            let req = build_google_generate_content_req(
                http, endpoint_base, "publishers/google/models", auth, model, system_prompt, user_prompt, json_mode, temperature,
            )?;
            ("vertex", 1u8, req)
        }
        LlmChatTarget::Bedrock { endpoint_base, api_key } => {
            biome_core::validate_model_identifier(model).map_err(BiomeError::BadRequest)?;
            let url = format!(
                "{}/model/{}/converse",
                endpoint_base.trim_end_matches('/'),
                biome_core::percent_encode_unreserved(model)
            );
            (
                "bedrock",
                3u8,
                http.post(&url)
                    .bearer_auth(api_key)
                    .json(&json!({
                        "system": [{ "text": system_prompt }],
                        "messages": [{ "role": "user", "content": [{ "text": user_prompt }] }],
                        "inferenceConfig": {
                            "maxTokens": 1024,
                            "temperature": temperature.unwrap_or(0.1),
                        },
                    })),
            )
        }
        LlmChatTarget::OpenAiCompat { endpoint, api_key, label } => {
            let mut body = json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_prompt }
                ]
            });
            if let Some(t) = temperature {
                body["temperature"] = json!(t);
            }
            if json_mode {
                body["response_format"] = json!({ "type": "json_object" });
            }
            if label == "local" || model.starts_with("biome-router") {
                body["max_tokens"] = json!(512);
                body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            }
            let mut builder = http.post(endpoint);
            if let Some(k) = api_key.filter(|k| !k.trim().is_empty()) {
                builder = builder.bearer_auth(k);
            }
            (label, 2u8, builder.json(&body))
        }
    };

    let resp = req.send().await.map_err(|e| {
        let clean = e.without_url();
        tracing::warn!(provider = label, error = %clean, "llm chat upstream request failed");
        BiomeError::Internal(format!("{} request failed: {}", label, clean))
    })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let bytes = crate::read_http_body_capped(resp, 4 * 1024, label).await.unwrap_or_default();
        let txt: String = String::from_utf8_lossy(&bytes).chars().take(512).collect();
        tracing::warn!(provider = label, status = %status, body = %txt, "llm chat upstream returned non-success status");
        return Err(BiomeError::Internal(format!("{} HTTP {}", label, status)));
    }
    let body_bytes = crate::read_http_body_capped(resp, 4 * 1024 * 1024, label).await?;
    let body: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| BiomeError::Internal(format!("{} parse failed: {}", label, e)))?;

    match kind {
        0 => {
            let arr = body
                .get("content")
                .and_then(|v| v.as_array())
                .ok_or_else(|| BiomeError::Internal("anthropic parse failed: missing content".into()))?;
            Ok(join_text_parts(arr))
        }
        1 => Ok(body.pointer("/candidates/0/content/parts").and_then(|v| v.as_array()).map(|p| join_text_parts(p)).unwrap_or_default()),
        3 => Ok(body.pointer("/output/message/content").and_then(|v| v.as_array()).map(|p| join_text_parts(p)).unwrap_or_default()),
        _ => Ok(body.pointer("/choices/0/message/content").and_then(|v| v.as_str()).unwrap_or_default().to_string()),
    }
}

pub const SUPPORTED_CLI_MODEL_HARNESSES: &[&str] = &["claude", "pi", "agy", "codex", "gemini"];

const BUILTIN_ANTIGRAVITY_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/antigravity.yaml");
const BUILTIN_CLAUDE_CODE_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/claude-code.yaml");
const BUILTIN_CODEX_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/codex.yaml");
const BUILTIN_PI_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/pi.yaml");
const BUILTIN_OPENCODE_HARNESS_YAML: &str = include_str!("../../../examples/harnesses/opencode.yaml");
const BUILTIN_GEMINI_HARNESS_YAML: &str = r#"apiVersion: biomes.dev/v1
kind: Harness
metadata:
  slug: gemini
  name: Gemini CLI
spec:
  transcripts:
    format: jsonl
    glob: "~/.gemini/*.jsonl"
    sessionKey: 'file.stem'
  turns:
    assistantWhen: 'entry.role == "assistant"'
    assistantResponse: 'entry.content'
  spawn:
    command: gemini
    args: ["-p", "{{ prompt }}"]
  complete:
    command: gemini
    args: ["--output-format", "text", "--sandbox"]
    modelArgs: ["--model", "{{ model_base }}"]
    tailArgs: ["-p", "{{ combined_prompt }}"]
"#;

static CLI_HARNESS_SEMAPHORE: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();

fn cli_harness_semaphore() -> Arc<tokio::sync::Semaphore> {
    CLI_HARNESS_SEMAPHORE.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(2))).clone()
}

pub fn normalize_cli_harness_binary(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => Some("agy"),
        "claude" | "claude-code" | "claude_code" => Some("claude"),
        "codex" => Some("codex"),
        "gemini" | "gemini-cli" | "gemini_cli" => Some("gemini"),
        "pi" => Some("pi"),
        "opencode" => Some("opencode"),
        _ => None,
    }
}

pub(crate) fn canonical_builtin_harness_slug(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agy" | "antigravity" => Some("antigravity"),
        "claude" | "claude-code" | "claude_code" => Some("claude-code"),
        "codex" => Some("codex"),
        "gemini" | "gemini-cli" | "gemini_cli" => Some("gemini"),
        "pi" => Some("pi"),
        "opencode" => Some("opencode"),
        _ => None,
    }
}

pub(crate) fn is_valid_harness_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub(crate) fn default_user_harnesses_dir() -> Option<std::path::PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let p = std::path::PathBuf::from(xdg.trim());
        if p.is_absolute() {
            return Some(p.join("biome").join("harnesses"));
        }
    }
    std::env::var("HOME")
        .ok()
        .map(|h| std::path::PathBuf::from(h).join(".config").join("biome").join("harnesses"))
}

pub(crate) fn load_user_harness_spec_in_dir(
    dir: &std::path::Path,
    raw_name: &str,
) -> Option<biome_dsl::HarnessSpec> {
    let lower = raw_name.trim().to_ascii_lowercase();
    let mut candidates: Vec<String> = Vec::new();
    for cand in [
        Some(lower.as_str()),
        canonical_builtin_harness_slug(&lower),
        normalize_cli_harness_binary(&lower),
    ]
    .into_iter()
    .flatten()
    {
        if is_valid_harness_slug(cand) && !candidates.iter().any(|existing| existing == cand) {
            candidates.push(cand.to_string());
        }
    }
    for slug in candidates {
        for ext in ["yaml", "yml"] {
            let path = dir.join(format!("{}.{}", slug, ext));
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if !meta.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else { continue };
            if let Ok(spec) = biome_dsl::HarnessSpec::from_yaml(&raw) {
                return Some(spec);
            }
        }
    }
    None
}

pub(crate) fn builtin_harness_spec_for_slug(slug: &str) -> Option<biome_dsl::HarnessSpec> {
    let raw = match slug {
        "antigravity" => BUILTIN_ANTIGRAVITY_HARNESS_YAML,
        "claude-code" => BUILTIN_CLAUDE_CODE_HARNESS_YAML,
        "codex" => BUILTIN_CODEX_HARNESS_YAML,
        "gemini" => BUILTIN_GEMINI_HARNESS_YAML,
        "pi" => BUILTIN_PI_HARNESS_YAML,
        "opencode" => BUILTIN_OPENCODE_HARNESS_YAML,
        _ => return None,
    };
    biome_dsl::HarnessSpec::from_yaml(raw).ok()
}

pub fn detect_installed_cli_harnesses() -> Vec<&'static str> {
    let paths: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    SUPPORTED_CLI_MODEL_HARNESSES
        .iter()
        .copied()
        .filter(|bin| {
            paths.iter().any(|dir| {
                let candidate = dir.join(bin);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::metadata(&candidate)
                        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
                        .unwrap_or(false)
                }
                #[cfg(not(unix))]
                {
                    candidate.is_file()
                }
            })
        })
        .collect()
}

pub fn build_cli_harness_invocation_with_harnesses_dir(
    spec: &str,
    fallback_harness: Option<&str>,
    system_prompt: &str,
    user_prompt: &str,
    output_file_path: Option<&std::path::Path>,
    harnesses_dir: Option<&std::path::Path>,
) -> BiomeResult<biome_dsl::RenderedCompleteCommand> {
    let trimmed = spec.trim();
    let (raw_harness, explicit_model) = match trimmed.split_once(':') {
        Some((h, m)) if !m.trim().is_empty() => (h.trim(), Some(m.trim())),
        _ => (trimmed, None),
    };
    let target_name: String = if raw_harness.is_empty()
        || raw_harness.eq_ignore_ascii_case("auto")
        || raw_harness.eq_ignore_ascii_case("default")
    {
        fallback_harness
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto") && !s.eq_ignore_ascii_case("default"))
            .map(str::to_string)
            .or_else(|| detect_installed_cli_harnesses().into_iter().next().map(str::to_string))
            .ok_or_else(|| BiomeError::BadRequest(
                "no installed CLI harness found on PATH (install one of: agy, claude, codex, gemini, pi, opencode)".into()
            ))?
    } else {
        raw_harness.to_string()
    };

    if let Some(m) = explicit_model {
        biome_core::validate_model_identifier(m).map_err(BiomeError::BadRequest)?;
    }

    let user_dir = harnesses_dir.map(|p| p.to_path_buf()).or_else(default_user_harnesses_dir);
    let user_spec = user_dir
        .as_deref()
        .and_then(|dir| load_user_harness_spec_in_dir(dir, &target_name))
        .filter(|s| s.spec.complete.is_some());
    let resolved_spec = match user_spec {
        Some(s) => s,
        None => canonical_builtin_harness_slug(&target_name)
            .and_then(builtin_harness_spec_for_slug)
            .ok_or_else(|| {
                BiomeError::BadRequest(format!(
                    "unsupported CLI harness `{}` (supported built-ins: {}, or define spec.complete in ~/.config/biome/harnesses/{}.yaml)",
                    target_name,
                    SUPPORTED_CLI_MODEL_HARNESSES.join(", "),
                    target_name
                ))
            })?,
    };

    let (model_base, effort) = match explicit_model {
        Some(m) => {
            let (base, eff) = biome_core::split_thinking_suffix(m);
            (Some(base), eff)
        }
        None => (None, None),
    };
    let output_file_str = output_file_path.map(|p| p.to_string_lossy().to_string());
    resolved_spec
        .render_complete_command(
            system_prompt,
            user_prompt,
            explicit_model,
            model_base,
            effort,
            output_file_str.as_deref(),
        )
        .map_err(|e| BiomeError::BadRequest(format!("harness spec.complete render failed: {}", e)))?
        .ok_or_else(|| BiomeError::BadRequest(format!("harness `{}` has no spec.complete configured", target_name)))
}

pub fn build_cli_harness_invocation(
    spec: &str,
    fallback_harness: Option<&str>,
    system_prompt: &str,
    user_prompt: &str,
    codex_out_path: Option<&std::path::Path>,
) -> BiomeResult<(String, Vec<String>, Option<String>)> {
    let rendered = build_cli_harness_invocation_with_harnesses_dir(
        spec,
        fallback_harness,
        system_prompt,
        user_prompt,
        codex_out_path,
        None,
    )?;
    Ok((rendered.command, rendered.args, rendered.stdin))
}

struct TempFileCleanup(std::path::PathBuf);

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) const SCRUBBED_SERVER_ENV_VARS: &[&str] = &[
    "JWT_SECRET",
    "SECRETS_MASTER_KEY",
    "DATABASE_URL",
    "PUBSUB_PUSH_TOKEN",
    "GOOGLE_CLIENT_SECRET",
    "EMBEDDING_API_KEY",
    "LLM_API_KEY",
    "COORDINATOR_API_KEY",
    "ANTHROPIC_API_KEY",
    "CLAUDE_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "OPENROUTER_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "BEDROCK_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "VERTEX_API_KEY",
    "GOOGLE_CLOUD_API_KEY",
    "VERTEX_ACCESS_TOKEN",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "LOCAL_MODEL_API_KEY",
    "BIOME_LOCAL_SPAWN_CMD",
    "BIOME_LOCAL_WAKE_CMD",
];

pub async fn call_cli_harness_completion_with_harnesses_dir(
    model_spec: &str,
    fallback_harness: Option<&str>,
    system_prompt: &str,
    user_prompt: &str,
    bin_dir_override: Option<&std::path::Path>,
    harnesses_dir_override: Option<&std::path::Path>,
) -> BiomeResult<String> {
    let _permit = cli_harness_semaphore()
        .acquire_owned()
        .await
        .map_err(|_| BiomeError::Internal("cli harness semaphore closed".into()))?;
    let out_tmp = std::env::temp_dir().join(format!("biome-cli-out-{}.txt", Uuid::new_v4()));
    let _tmp_cleanup = TempFileCleanup(out_tmp.clone());
    let rendered = build_cli_harness_invocation_with_harnesses_dir(
        model_spec,
        fallback_harness,
        system_prompt,
        user_prompt,
        Some(&out_tmp),
        harnesses_dir_override,
    )?;
    if rendered.uses_output_file {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&out_tmp)
            .map_err(|e| BiomeError::Internal(format!("failed creating CLI output temp file: {}", e)))?;
    }
    let bin_name = rendered.command;
    let bin_path = match bin_dir_override {
        Some(dir) => dir.join(&bin_name),
        None => std::path::PathBuf::from(&bin_name),
    };
    let isolated_cwd = std::env::temp_dir().join(format!("biome-cli-cwd-{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&isolated_cwd);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&isolated_cwd, std::fs::Permissions::from_mode(0o700));
    }
    struct TempDirCleanup(std::path::PathBuf);
    impl Drop for TempDirCleanup {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }
    let _cwd_cleanup = TempDirCleanup(isolated_cwd.clone());
    let mut cmd = tokio::process::Command::new(&bin_path);
    cmd.args(&rendered.args)
        .current_dir(&isolated_cwd)
        .env("BIOME_INTERNAL_CALL", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for var in SCRUBBED_SERVER_ENV_VARS {
        cmd.env_remove(var);
    }
    if rendered.stdin.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    } else {
        cmd.stdin(std::process::Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| BiomeError::Internal(format!("failed launching local CLI harness `{}`: {}", bin_name, e)))?;
    let stdin_opt = child.stdin.take();
    let stdout_opt = child.stdout.take();
    let stderr_opt = child.stderr.take();
    let stdin_body = rendered.stdin;
    let io_fut = async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const MAX_CLI_STREAM_BYTES: u64 = 1024 * 1024;
        let write_fut = async move {
            if let (Some(body), Some(mut stdin)) = (stdin_body, stdin_opt) {
                let _ = stdin.write_all(body.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }
        };
        let out_fut = async move {
            let mut buf = Vec::new();
            if let Some(s) = stdout_opt {
                let _ = s.take(MAX_CLI_STREAM_BYTES).read_to_end(&mut buf).await;
            }
            buf
        };
        let err_fut = async move {
            let mut buf = Vec::new();
            if let Some(s) = stderr_opt {
                let _ = s.take(64 * 1024).read_to_end(&mut buf).await;
            }
            buf
        };
        let (_, stdout, stderr, status) = tokio::join!(write_fut, out_fut, err_fut, child.wait());
        status.map(|st| (st, stdout, stderr))
    };
    let (status, stdout_bytes, stderr_bytes) = tokio::time::timeout(std::time::Duration::from_secs(45), io_fut)
        .await
        .map_err(|_| BiomeError::Internal(format!("local CLI harness `{}` timed out after 45s", bin_name)))?
        .map_err(|e| BiomeError::Internal(format!("local CLI harness `{}` failed: {}", bin_name, e)))?;

    let file_text = if rendered.uses_output_file {
        use tokio::io::AsyncReadExt;
        match tokio::fs::File::open(&out_tmp).await {
            Ok(f) => {
                let mut buf = Vec::new();
                let _ = f.take(1024 * 1024).read_to_end(&mut buf).await;
                String::from_utf8(buf).ok()
            }
            Err(_) => None,
        }
    } else {
        None
    };

    if !status.success() {
        let stderr_raw = String::from_utf8_lossy(&stderr_bytes);
        let stderr: String = stderr_raw.trim().chars().take(512).collect();
        return Err(BiomeError::Internal(format!(
            "local CLI harness `{}` exited with {}: {}",
            bin_name, status, stderr
        )));
    }
    let text = if rendered.uses_output_file {
        file_text
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| String::from_utf8_lossy(&stdout_bytes).to_string())
    } else {
        String::from_utf8_lossy(&stdout_bytes).to_string()
    };
    Ok(text.trim().to_string())
}

pub async fn call_cli_harness_completion(
    model_spec: &str,
    fallback_harness: Option<&str>,
    system_prompt: &str,
    user_prompt: &str,
    bin_dir_override: Option<&std::path::Path>,
) -> BiomeResult<String> {
    call_cli_harness_completion_with_harnesses_dir(
        model_spec,
        fallback_harness,
        system_prompt,
        user_prompt,
        bin_dir_override,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn call_provider_chat_completion_for_team(
    state: &Arc<AppState>, team_id: Uuid, provider: &str, api_key: &str, key_source: &str, model: &str,
    system_prompt: &str, user_prompt: &str, json_mode: bool,
) -> BiomeResult<String> {
    let norm = normalize_model_provider(provider)
        .ok_or_else(|| BiomeError::BadRequest(format!("unsupported provider `{}`", provider)))?;
    if norm == "cli" {
        if state.config.local_data_dir.is_none() {
            return Err(BiomeError::BadRequest(
                "local CLI harness provider (`cli/...`) is only available in local mode".into(),
            ));
        }
        let fallback = (!api_key.trim().is_empty()).then_some(api_key.trim());
        return call_cli_harness_completion(model, fallback, system_prompt, user_prompt, None).await;
    }
    let key_from_team = key_source == "team_secret";
    let base_override = match norm {
        "bedrock" => Some(resolve_bedrock_endpoint_base(state, team_id, key_from_team).await?),
        "vertex" => Some(resolve_vertex_endpoint_base(state, team_id, key_from_team).await?),
        p if !provider_requires_api_key(p) => {
            if !allows_local_model_providers(state) {
                return Err(BiomeError::BadRequest(format!(
                    "local model provider `{}` is only available in local or dev mode",
                    p
                )));
            }
            let (base, base_src) = resolve_local_model_base_url_with_source(state, team_id, p).await?;
            if base_src == "team_secret" && key_source == "server_env" {
                return Err(BiomeError::Forbidden(
                    "cannot pair a team-configured LOCAL_MODEL_BASE_URL with a server-environment LOCAL_MODEL_API_KEY".into(),
                ));
            }
            Some(base)
        }
        _ => None,
    };
    call_provider_chat_completion(
        &state.http_client, norm, api_key, model, system_prompt, user_prompt, json_mode,
        base_override.as_deref(),
    )
    .await
}

async fn resolve_team_embedding_provider(
    state: &Arc<AppState>,
    team_id: Uuid,
) -> Option<(Arc<dyn EmbeddingProvider>, String)> {
    if state.config.embedding_provider.as_deref() == Some("hash") {
        return None;
    }
    let (resolved, explicit) = resolve_effective_team_model_config(state, team_id).await.ok()?;
    let norm = normalize_model_provider(&resolved.embedding_provider)?;
    let model = resolved.embedding_model.trim();
    if model.is_empty() || norm == "cli" || (norm == "local" && model.eq_ignore_ascii_case("bge-small-en-v1.5")) {
        return None;
    }
    if matches!(norm, "ollama" | "local") {
        if !allows_local_model_providers(state) {
            return None;
        }
        let has_local_base = resolve_secret_or_env(state, team_id, "LOCAL_MODEL_BASE_URL").await.is_some();
        if !explicit && !has_local_base {
            return None;
        }
        let (base, base_src) = resolve_local_model_base_url_with_source(state, team_id, norm).await.ok()?;
        let endpoint = format!("{}/embeddings", base.trim_end_matches('/'));
        let api_key = if base_src == "team_secret" {
            resolve_team_secret(state, team_id, "LOCAL_MODEL_API_KEY").await.ok().filter(|v| !v.trim().is_empty())
        } else {
            resolve_secret_or_env(state, team_id, "LOCAL_MODEL_API_KEY").await.map(|(k, _)| k)
        };
        let provider: Arc<dyn EmbeddingProvider> = Arc::new(HttpEmbeddingProvider::with_client(
            endpoint, api_key, model.to_string(), state.config.embedding_dims, state.http_client.clone(),
        ));
        return Some((provider, format!("{}/{}", norm, model)));
    }
    let in_memory_dev = state.config.allow_dev_auth
        && state.config.local_data_dir.is_none()
        && state.config.embedding_api_url.is_none();
    if in_memory_dev {
        return None;
    }
    let (api_key, _) = resolve_provider_api_key(state, team_id, norm).await?;
    if api_key.trim().is_empty() {
        return None;
    }
    let (provider, label): (Arc<dyn EmbeddingProvider>, String) = match norm {
        "gemini" => (
            Arc::new(GeminiEmbeddingProvider::with_client(
                "https://generativelanguage.googleapis.com/v1beta".to_string(),
                api_key, model.to_string(), 768, state.http_client.clone(),
            )),
            format!("gemini/{}", model),
        ),
        "openai" => {
            let dims = if model.contains("large") { 3072 } else { 1536 };
            (
                Arc::new(HttpEmbeddingProvider::with_client(
                    "https://api.openai.com/v1/embeddings".to_string(),
                    Some(api_key), model.to_string(), dims, state.http_client.clone(),
                )),
                format!("openai/{}", model),
            )
        }
        "openrouter" => (
            Arc::new(HttpEmbeddingProvider::with_client(
                "https://openrouter.ai/api/v1/embeddings".to_string(),
                Some(api_key), model.to_string(), 1536, state.http_client.clone(),
            )),
            format!("openrouter/{}", model),
        ),
        _ => return None,
    };
    Some((provider, label))
}

async fn embed_for_team_inner(
    state: &Arc<AppState>, team_id: Uuid, text: &str, strict: bool,
) -> BiomeResult<(Vec<f64>, String)> {
    if let Some((provider, label)) = resolve_team_embedding_provider(state, team_id).await {
        match provider.embed(text).await {
            Ok(vec) if !vec.is_empty() => return Ok((vec, label)),
            Ok(_) if strict => {
                return Err(BiomeError::Internal(format!("embedding provider `{}` returned empty vector", label)));
            }
            Ok(_) => {
                tracing::warn!("team {} embedding provider `{}` returned empty vector; falling back", team_id, label);
            }
            Err(e) if strict => return Err(e),
            Err(e) => {
                tracing::warn!("team {} embedding provider `{}` failed ({}); falling back to {}", team_id, label, e, state.embedder.backend_name());
            }
        }
    }
    let vec = state.embedder.embed(text).await?;
    Ok((vec, state.embedder.backend_name().to_string()))
}

pub async fn embed_for_team(state: &Arc<AppState>, team_id: Uuid, text: &str) -> BiomeResult<(Vec<f64>, String)> {
    embed_for_team_inner(state, team_id, text, false).await
}

pub async fn embed_for_team_strict(state: &Arc<AppState>, team_id: Uuid, text: &str) -> BiomeResult<(Vec<f64>, String)> {
    embed_for_team_inner(state, team_id, text, true).await
}

#[allow(clippy::too_many_arguments)]
pub async fn call_provider_chat_completion(
    http: &reqwest::Client, provider: &str, api_key: &str, model: &str,
    system_prompt: &str, user_prompt: &str, json_mode: bool, base_url_override: Option<&str>,
) -> BiomeResult<String> {
    let norm = normalize_model_provider(provider)
        .ok_or_else(|| BiomeError::BadRequest(format!("unsupported provider `{}`", provider)))?;

    match norm {
        "anthropic" => {
            call_llm_chat(http, LlmChatTarget::Anthropic { api_key }, model, system_prompt, user_prompt, json_mode, None).await
        }
        "gemini" => {
            let target = LlmChatTarget::Gemini {
                api_base: "https://generativelanguage.googleapis.com/v1beta",
                api_key,
            };
            call_llm_chat(http, target, model, system_prompt, user_prompt, json_mode, Some(0.1)).await
        }
        "bedrock" => {
            let endpoint_base = base_url_override.unwrap_or("https://bedrock-runtime.us-east-1.amazonaws.com");
            let parsed = url::Url::parse(endpoint_base)
                .map_err(|_| BiomeError::BadRequest("invalid Bedrock endpoint base".into()))?;
            let host = parsed.host_str().unwrap_or("");
            let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
                && matches!(parsed.scheme(), "http" | "https");
            let region_label = host
                .strip_prefix("bedrock-runtime.")
                .and_then(|s| s.strip_suffix(".amazonaws.com"));
            let is_official = parsed.scheme() == "https"
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && region_label.is_some_and(|r| !r.is_empty() && !r.contains('.') && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
            if !is_official && !is_loopback {
                return Err(BiomeError::BadRequest("invalid Bedrock endpoint host".into()));
            }
            let target = LlmChatTarget::Bedrock { endpoint_base, api_key };
            call_llm_chat(http, target, model, system_prompt, user_prompt, json_mode, Some(0.1)).await
        }
        "vertex" => {
            let endpoint_base = base_url_override.unwrap_or("https://aiplatform.googleapis.com/v1");
            let parsed = url::Url::parse(endpoint_base)
                .map_err(|_| BiomeError::BadRequest("invalid Vertex endpoint base".into()))?;
            let host = parsed.host_str().unwrap_or("");
            let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
                && matches!(parsed.scheme(), "http" | "https");
            let loc_label = host.strip_suffix("-aiplatform.googleapis.com");
            let is_official = parsed.scheme() == "https"
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && (host == "aiplatform.googleapis.com"
                    || loc_label.is_some_and(|r| !r.is_empty() && !r.contains('.') && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')));
            if !is_official && !is_loopback {
                return Err(BiomeError::BadRequest("invalid Vertex endpoint host".into()));
            }
            let bearer_auth = api_key.trim().starts_with("ya29.");
            let target = LlmChatTarget::Vertex { endpoint_base, api_key, bearer_auth };
            call_llm_chat(http, target, model, system_prompt, user_prompt, json_mode, Some(0.1)).await
        }
        "openai" | "openrouter" | "ollama" | "local" => {
            let endpoint = match norm {
                "openrouter" => "https://openrouter.ai/api/v1/chat/completions".to_string(),
                "openai" => "https://api.openai.com/v1/chat/completions".to_string(),
                _ => {
                    let base = match base_url_override {
                        Some(raw) => normalize_local_openai_base_url(raw)?,
                        None => default_base_url_for_model_provider(norm).unwrap_or("http://127.0.0.1:11434/v1").to_string(),
                    };
                    format!("{}/chat/completions", base.trim_end_matches('/'))
                }
            };
            let target = LlmChatTarget::OpenAiCompat { endpoint: &endpoint, api_key: Some(api_key), label: norm };
            call_llm_chat(http, target, model, system_prompt, user_prompt, json_mode, Some(0.1)).await
        }
        _ => Err(BiomeError::BadRequest(format!("unsupported provider `{}`", provider))),
    }
}
