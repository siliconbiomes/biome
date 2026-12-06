use crate::AppState;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Duration, Utc};
use biome_core::{sha256_hex, BiomeError, BiomeResult, SessionClaims, User};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderOAuthStateClaims {
    pub jti: Uuid,
    pub team_id: Uuid,
    pub provider_slug: String,
    pub user_id: Uuid,
    pub callback_url: String,
    pub spec_hash: String,
    pub iat: usize,
    pub exp: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleOAuthStateClaims {
    pub nonce: String,
    pub cli_session: Option<Uuid>,
    pub iat: usize,
    pub exp: usize,
}

fn encode_jwt<T: Serialize>(claims: &T, secret: &str, ctx: &str) -> BiomeResult<String> {
    encode(&Header::default(), claims, &EncodingKey::from_secret(secret.as_bytes()))
        .map_err(|e| BiomeError::Internal(format!("{}: {}", ctx, e)))
}

fn decode_jwt<T: DeserializeOwned>(token: &str, secret: &str, ctx: &str) -> BiomeResult<T> {
    decode::<T>(token, &DecodingKey::from_secret(secret.as_bytes()), &Validation::default())
        .map(|d| d.claims)
        .map_err(|e| BiomeError::Unauthorized(format!("{}: {}", ctx, e)))
}

fn derived_purpose_jwt_key(purpose: &str, secret: &str) -> String {
    sha256_hex(format!("biome-jwt:{}:{}", purpose, secret).as_bytes())
}

pub fn mint_provider_oauth_state(
    team_id: Uuid, provider_slug: &str, user_id: Uuid, callback_url: &str, spec_hash: &str, secret: &str,
) -> BiomeResult<String> {
    let now = Utc::now();
    let claims = ProviderOAuthStateClaims {
        jti: Uuid::new_v4(),
        team_id,
        provider_slug: provider_slug.to_string(),
        user_id,
        callback_url: callback_url.to_string(),
        spec_hash: spec_hash.to_string(),
        iat: now.timestamp() as usize,
        exp: (now + Duration::minutes(15)).timestamp() as usize,
    };
    let key = derived_purpose_jwt_key("provider-oauth-state", secret);
    encode_jwt(&claims, &key, "provider oauth state encode failed")
}

pub fn verify_provider_oauth_state(token: &str, secret: &str) -> BiomeResult<ProviderOAuthStateClaims> {
    let key = derived_purpose_jwt_key("provider-oauth-state", secret);
    decode_jwt(token, &key, "invalid provider oauth state")
}

pub fn mint_google_oauth_state(
    nonce: &str, cli_session: Option<Uuid>, secret: &str,
) -> BiomeResult<String> {
    let now = Utc::now();
    let claims = GoogleOAuthStateClaims {
        nonce: nonce.to_string(),
        cli_session,
        iat: now.timestamp() as usize,
        exp: (now + Duration::minutes(10)).timestamp() as usize,
    };
    let key = derived_purpose_jwt_key("google-oauth-state", secret);
    encode_jwt(&claims, &key, "google oauth state encode failed")
}

pub fn verify_google_oauth_state(token: &str, secret: &str) -> BiomeResult<GoogleOAuthStateClaims> {
    let key = derived_purpose_jwt_key("google-oauth-state", secret);
    decode_jwt(token, &key, "invalid google oauth state")
}

pub struct ApiError(pub BiomeError);

impl ApiError {
    pub fn bad_request(m: impl Into<String>) -> Self { Self(BiomeError::BadRequest(m.into())) }
    pub fn not_found(m: impl Into<String>) -> Self { Self(BiomeError::NotFound(m.into())) }
    pub fn forbidden(m: impl Into<String>) -> Self { Self(BiomeError::Forbidden(m.into())) }
    pub fn unauthorized(m: impl Into<String>) -> Self { Self(BiomeError::Unauthorized(m.into())) }
    pub fn internal(m: impl Into<String>) -> Self { Self(BiomeError::Internal(m.into())) }
    pub fn conflict(m: impl Into<String>) -> Self { Self(BiomeError::Conflict(m.into())) }
    pub fn dsl(m: impl Into<String>) -> Self { Self(BiomeError::Dsl(m.into())) }
}

impl From<BiomeError> for ApiError {
    fn from(value: BiomeError) -> Self { Self(value) }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self.0 {
            BiomeError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            BiomeError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, m),
            BiomeError::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            BiomeError::BadRequest(m) | BiomeError::Dsl(m) => (StatusCode::BAD_REQUEST, m),
            BiomeError::Conflict(m) => (StatusCode::CONFLICT, m),
            BiomeError::PaymentRequired(m) => (StatusCode::PAYMENT_REQUIRED, m),
            BiomeError::Storage(m) | BiomeError::PubSub(m) | BiomeError::Internal(m) => {
                tracing::error!(error = %m, "internal api error");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal server error".to_string())
            }
        };
        (status, Json(serde_json::json!({ "error": msg }))).into_response()
    }
}

pub fn mint_jwt(user: &User, secret: &str) -> BiomeResult<String> {
    let now = Utc::now();
    let claims = SessionClaims {
        sub: user.id,
        email: user.email.clone(),
        display_name: user.display_name.clone(),
        iat: now.timestamp() as usize,
        exp: (now + Duration::days(7)).timestamp() as usize,
    };
    encode_jwt(&claims, secret, "jwt encode failed")
}

pub fn verify_jwt(token: &str, secret: &str) -> BiomeResult<SessionClaims> {
    decode_jwt(token, secret, "invalid session token")
}

#[derive(Debug, Clone)]
pub struct AuthUser(pub User);

impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| ApiError::unauthorized("missing Authorization header"))?
            .strip_prefix("Bearer ")
            .ok_or_else(|| ApiError::unauthorized("Authorization header must use Bearer scheme"))?
            .trim();

        if token.starts_with("bio_") {
            let hash = sha256_hex(token.as_bytes());
            let user = state
                .metadata
                .find_user_by_token_hash(&hash)
                .await?
                .ok_or_else(|| ApiError::unauthorized("invalid API token"))?;
            return Ok(AuthUser(user));
        }

        let claims = verify_jwt(token, &state.config.jwt_secret)?;
        let user = state
            .metadata
            .get_user_by_id(claims.sub)
            .await?
            .ok_or_else(|| ApiError::unauthorized("user no longer exists"))?;
        Ok(AuthUser(user))
    }
}

pub fn build_google_authorize_url(client_id: &str, redirect_uri: &str, state_param: &str) -> BiomeResult<String> {
    let mut url = url::Url::parse("https://accounts.google.com/o/oauth2/v2/auth")
        .map_err(|e| BiomeError::Internal(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", "openid email profile")
        .append_pair("prompt", "select_account")
        .append_pair("state", state_param);
    Ok(url.to_string())
}

#[derive(Deserialize)]
struct GoogleTokenResponse { access_token: String }

#[derive(Debug, Deserialize)]
pub struct GoogleUserInfo {
    pub sub: String,
    pub email: String,
    #[serde(default)]
    pub email_verified: Option<serde_json::Value>,
    #[serde(default)]
    pub hd: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
}

fn google_email_is_verified(info: &GoogleUserInfo) -> bool {
    match &info.email_verified {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

async fn parse_google_resp<T: DeserializeOwned>(
    resp: reqwest::Response, status_err: &str, json_err: &str,
) -> BiomeResult<T> {
    if !resp.status().is_success() {
        let text: String = resp.text().await.unwrap_or_default().chars().take(256).collect();
        return Err(BiomeError::Unauthorized(format!("{}: {}", status_err, text)));
    }
    resp.json().await.map_err(|e| BiomeError::Unauthorized(format!("{}: {}", json_err, e)))
}

pub async fn exchange_google_code(
    client: &reqwest::Client, client_id: &str, client_secret: &str, redirect_uri: &str, code: &str,
) -> BiomeResult<GoogleUserInfo> {
    let token_resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("code", code), ("client_id", client_id), ("client_secret", client_secret),
            ("redirect_uri", redirect_uri), ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| BiomeError::Unauthorized(format!("google token exchange failed: {}", e)))?;
    let tok: GoogleTokenResponse =
        parse_google_resp(token_resp, "google token endpoint rejected code", "invalid google token JSON").await?;
    let user_resp = client
        .get("https://openidconnect.googleapis.com/v1/userinfo")
        .bearer_auth(&tok.access_token)
        .send()
        .await
        .map_err(|e| BiomeError::Unauthorized(format!("google userinfo request failed: {}", e)))?;
    let info: GoogleUserInfo =
        parse_google_resp(user_resp, "google userinfo failed", "invalid google userinfo JSON").await?;
    if !google_email_is_verified(&info) {
        return Err(BiomeError::Unauthorized("google account email is not verified".into()));
    }
    Ok(info)
}

#[derive(Deserialize)]
struct GoogleTokenInfo {
    aud: String,
    #[serde(default)]
    iss: Option<String>,
    #[serde(flatten)]
    user: GoogleUserInfo,
}

pub async fn verify_google_id_token(
    client: &reqwest::Client, expected_client_id: &str, id_token: &str,
) -> BiomeResult<GoogleUserInfo> {
    let encoded: String = url::form_urlencoded::byte_serialize(id_token.as_bytes()).collect();
    let resp = client
        .get(format!("https://oauth2.googleapis.com/tokeninfo?id_token={}", encoded))
        .send()
        .await
        .map_err(|e| BiomeError::Unauthorized(format!("google tokeninfo request failed: {}", e.without_url())))?;
    if !resp.status().is_success() {
        return Err(BiomeError::Unauthorized("invalid google id_token".into()));
    }
    let info: GoogleTokenInfo = resp
        .json()
        .await
        .map_err(|e| BiomeError::Unauthorized(format!("invalid tokeninfo JSON: {}", e.without_url())))?;
    if info.aud != expected_client_id {
        return Err(BiomeError::Unauthorized("google id_token audience mismatch".into()));
    }
    match info.iss.as_deref() {
        Some("accounts.google.com" | "https://accounts.google.com") => {}
        _ => return Err(BiomeError::Unauthorized("google id_token issuer missing or mismatch".into())),
    }
    if !google_email_is_verified(&info.user) {
        return Err(BiomeError::Unauthorized("google account email is not verified".into()));
    }
    Ok(info.user)
}
