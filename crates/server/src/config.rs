use rand::RngCore;
use std::fmt;
use std::path::{Path, PathBuf};

fn env_opt(key: &str) -> Option<String> { std::env::var(key).ok().filter(|s| !s.is_empty()) }
fn env_or(key: &str, default: &str) -> String { env_opt(key).unwrap_or_else(|| default.to_string()) }
fn env_bool(key: &str, default: bool) -> bool {
    std::env::var(key).map(|v| v == "true" || v == "1").unwrap_or(default)
}
fn env_parse<T: std::str::FromStr>(key: &str, default: T) -> T {
    env_opt(key).and_then(|s| s.parse().ok()).unwrap_or(default)
}

#[derive(Clone, Default)]
pub struct ServerConfig {
    pub bind_addr: String,
    pub database_url: Option<String>,
    pub local_data_dir: Option<String>,
    pub gcs_bucket: String,
    pub local_blob_dir: Option<String>,
    pub pubsub_topic: String,
    pub pubsub_subscription: String,
    pub google_client_id: Option<String>,
    pub google_client_secret: Option<String>,
    pub google_redirect_uri: Option<String>,
    pub public_base_url: Option<String>,
    pub pubsub_push_token: Option<String>,
    pub jwt_secret: String,
    pub secrets_master_key: String,
    pub allow_dev_auth: bool,
    pub enable_pubsub_pull_worker: bool,
    pub async_webhook_embedding: bool,
    pub event_embedding_ttl_seconds: i64,
    pub slack_thread_rollup: bool,
    pub require_model_key: bool,
    pub embedding_provider: Option<String>,
    pub embedding_api_url: Option<String>,
    pub embedding_api_key: Option<String>,
    pub embedding_model: String,
    pub embedding_dims: usize,
    pub llm_api_url: Option<String>,
    pub llm_api_key: Option<String>,
    pub llm_model: String,
    pub coordinator_provider: Option<String>,
    pub coordinator_api_url: Option<String>,
    pub coordinator_api_key: Option<String>,
    pub coordinator_model: Option<String>,
    pub local_router_url: Option<String>,
    pub local_router_model: String,
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("database_url", &self.database_url.as_ref().map(|_| "[REDACTED]"))
            .field("local_data_dir", &self.local_data_dir)
            .field("gcs_bucket", &self.gcs_bucket)
            .field("local_blob_dir", &self.local_blob_dir)
            .field("pubsub_topic", &self.pubsub_topic)
            .field("pubsub_subscription", &self.pubsub_subscription)
            .field("google_client_id", &self.google_client_id)
            .field("google_client_secret", &self.google_client_secret.as_ref().map(|_| "[REDACTED]"))
            .field("public_base_url", &self.public_base_url)
            .field("pubsub_push_token", &self.pubsub_push_token.as_ref().map(|_| "[REDACTED]"))
            .field("jwt_secret", &"[REDACTED]")
            .field("secrets_master_key", &"[REDACTED]")
            .field("allow_dev_auth", &self.allow_dev_auth)
            .field("enable_pubsub_pull_worker", &self.enable_pubsub_pull_worker)
            .field("require_model_key", &self.require_model_key)
            .finish()
    }
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let allow_dev_auth = env_bool("ALLOW_DEV_AUTH", false);
        let jwt_secret = env_opt("JWT_SECRET").unwrap_or_else(|| {
            if allow_dev_auth {
                "dev-insecure-jwt-secret-change-me".to_string()
            } else {
                panic!("JWT_SECRET environment variable must be set and non-empty when ALLOW_DEV_AUTH is false")
            }
        });
        if !allow_dev_auth && jwt_secret.len() < 32 {
            panic!("JWT_SECRET must be at least 32 characters when ALLOW_DEV_AUTH is false");
        }
        let secrets_master_key = env_opt("SECRETS_MASTER_KEY").unwrap_or_else(|| {
            if !allow_dev_auth {
                tracing::warn!("SECRETS_MASTER_KEY not set; falling back to key derived from JWT_SECRET");
            }
            format!("biome-secrets:{}", jwt_secret)
        });
        if !allow_dev_auth && secrets_master_key.len() < 32 {
            panic!("SECRETS_MASTER_KEY must be at least 32 characters when ALLOW_DEV_AUTH is false");
        }
        let event_embedding_ttl_seconds = env_opt("EVENT_EMBEDDING_TTL_SECONDS")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_else(|| env_parse::<i64>("EVENT_EMBEDDING_TTL_DAYS", 30).max(0).saturating_mul(86_400));

        Self {
            bind_addr: env_or("BIND_ADDR", "0.0.0.0:8080"),
            database_url: env_opt("DATABASE_URL"),
            local_data_dir: env_opt("LOCAL_DATA_DIR"),
            gcs_bucket: env_or("GCS_BUCKET", "biome-blobs"),
            local_blob_dir: env_opt("LOCAL_BLOB_DIR"),
            pubsub_topic: env_or("PUBSUB_TOPIC", "biome-events"),
            pubsub_subscription: env_or("PUBSUB_SUBSCRIPTION", "biome-hooks-sub"),
            google_client_id: env_opt("GOOGLE_CLIENT_ID"),
            google_client_secret: env_opt("GOOGLE_CLIENT_SECRET"),
            google_redirect_uri: env_opt("GOOGLE_REDIRECT_URI"),
            public_base_url: env_opt("PUBLIC_BASE_URL"),
            pubsub_push_token: env_opt("PUBSUB_PUSH_TOKEN"),
            jwt_secret,
            secrets_master_key,
            allow_dev_auth,
            enable_pubsub_pull_worker: env_bool("ENABLE_PUBSUB_PULL_WORKER", true),
            async_webhook_embedding: env_bool("ASYNC_WEBHOOK_EMBEDDING", true),
            event_embedding_ttl_seconds,
            slack_thread_rollup: env_bool("SLACK_THREAD_ROLLUP", true),
            require_model_key: env_bool("REQUIRE_MODEL_KEY", !allow_dev_auth),
            embedding_provider: env_opt("EMBEDDING_PROVIDER"),
            embedding_api_url: env_opt("EMBEDDING_API_URL"),
            embedding_api_key: env_opt("EMBEDDING_API_KEY"),
            embedding_model: env_or("EMBEDDING_MODEL", "text-embedding-3-small"),
            embedding_dims: env_parse("EMBEDDING_DIMS", 768),
            llm_api_url: env_opt("LLM_API_URL"),
            llm_api_key: env_opt("LLM_API_KEY"),
            llm_model: env_or("LLM_MODEL", "gpt-4o-mini"),
            coordinator_provider: env_opt("COORDINATOR_PROVIDER"),
            coordinator_api_url: env_opt("COORDINATOR_API_URL"),
            coordinator_api_key: env_opt("COORDINATOR_API_KEY"),
            coordinator_model: env_opt("COORDINATOR_MODEL"),
            local_router_url: env_opt("BIOME_LOCAL_ROUTER_URL"),
            local_router_model: env_or("BIOME_LOCAL_ROUTER_MODEL", "biome-router-gemma4-e2b"),
        }
    }

    pub fn for_spec_runner() -> Self {
        Self {
            bind_addr: "127.0.0.1:0".into(),
            gcs_bucket: "biome-spec-bucket".into(),
            pubsub_topic: "biome-events".into(),
            pubsub_subscription: "biome-hooks-sub".into(),
            google_client_id: Some("spec-google-client-id".into()),
            google_client_secret: Some("spec-google-client-secret".into()),
            google_redirect_uri: Some("http://localhost:8080/auth/google/callback".into()),
            jwt_secret: "spec-runner-jwt-secret".into(),
            secrets_master_key: "spec-runner-secrets-master-key".into(),
            allow_dev_auth: true,
            slack_thread_rollup: true,
            embedding_model: "local-hash".into(),
            embedding_dims: 128,
            llm_model: "local-extractive".into(),
            local_router_model: "biome-router-gemma4-e2b".into(),
            ..Self::default()
        }
    }

    pub fn for_local_mode(bind_addr: String, data_dir: PathBuf) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&data_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
        }
        let secret = load_or_create_local_secret(&data_dir)?;
        Ok(Self {
            bind_addr,
            local_data_dir: Some(data_dir.to_string_lossy().to_string()),
            gcs_bucket: "biome-local".into(),
            local_blob_dir: Some(data_dir.join("blobs").to_string_lossy().to_string()),
            pubsub_topic: "biome-local-events".into(),
            pubsub_subscription: "biome-local-hooks-sub".into(),
            jwt_secret: secret.clone(),
            secrets_master_key: format!("biome-local-secrets:{}", secret),
            allow_dev_auth: true,
            enable_pubsub_pull_worker: true,
            slack_thread_rollup: true,
            require_model_key: env_bool("REQUIRE_MODEL_KEY", true),
            embedding_provider: env_opt("BIOME_LOCAL_EMBEDDING")
                .or_else(|| env_opt("EMBEDDING_PROVIDER"))
                .or_else(|| Some("bge-small".to_string())),
            embedding_api_url: env_opt("EMBEDDING_API_URL"),
            embedding_api_key: env_opt("EMBEDDING_API_KEY"),
            embedding_model: env_or("EMBEDDING_MODEL", "bge-small-en-v1.5"),
            embedding_dims: env_parse("EMBEDDING_DIMS", 384),
            llm_api_url: env_opt("LLM_API_URL"),
            llm_api_key: env_opt("LLM_API_KEY"),
            llm_model: env_or("LLM_MODEL", "local-extractive"),
            coordinator_provider: env_opt("COORDINATOR_PROVIDER"),
            coordinator_api_url: env_opt("COORDINATOR_API_URL"),
            coordinator_api_key: env_opt("COORDINATOR_API_KEY"),
            coordinator_model: env_opt("COORDINATOR_MODEL"),
            local_router_url: env_opt("BIOME_LOCAL_ROUTER_URL"),
            local_router_model: env_or("BIOME_LOCAL_ROUTER_MODEL", "biome-router-gemma4-e2b"),
            ..Self::default()
        })
    }
}

fn load_or_create_local_secret(data_dir: &Path) -> anyhow::Result<String> {
    let key_path = data_dir.join("local_secret.key");
    if key_path.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
        let existing = std::fs::read_to_string(&key_path)?;
        if !existing.trim().is_empty() {
            return Ok(existing.trim().to_string());
        }
    }
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let hex_secret = hex::encode(bytes);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&key_path) {
        Ok(mut f) => {
            use std::io::Write;
            f.write_all(hex_secret.as_bytes())?;
            f.sync_all()?;
            Ok(hex_secret)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = std::fs::read_to_string(&key_path)?;
            if !existing.trim().is_empty() {
                return Ok(existing.trim().to_string());
            }
            Err(e.into())
        }
        Err(e) => Err(e.into()),
    }
}
