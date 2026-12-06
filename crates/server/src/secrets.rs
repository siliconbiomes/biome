use crate::AppState;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use biome_core::{BiomeError, BiomeResult};
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;
use std::sync::Arc;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const CIPHERTEXT_PREFIX: &str = "v1:";
const NONCE_LEN: usize = 16;
const TAG_LEN: usize = 32;

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    for part in parts {
        mac.update(part);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

fn derive_keys(master_key: &str, team_id: Uuid, name: &str) -> ([u8; 32], [u8; 32]) {
    let (key, tid) = (master_key.as_bytes(), team_id.as_bytes());
    let enc = hmac_sha256(key, &[b"biome-secret-enc-v1", b"\0", tid, b"\0", name.as_bytes()]);
    let mac = hmac_sha256(key, &[b"biome-secret-mac-v1", b"\0", tid, b"\0", name.as_bytes()]);
    (enc, mac)
}

fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for (idx, chunk) in input.chunks(32).enumerate() {
        let block = hmac_sha256(enc_key, &[nonce, &(idx as u64).to_be_bytes()]);
        out.extend(chunk.iter().zip(block.iter()).map(|(b, k)| b ^ k));
    }
    out
}

fn compute_tag(mac_key: &[u8; 32], team_id: Uuid, name: &str, nonce: &[u8], ct: &[u8]) -> [u8; 32] {
    hmac_sha256(mac_key, &[b"v1", team_id.as_bytes(), b"\0", name.as_bytes(), b"\0", nonce, ct])
}

pub(crate) fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

pub fn encrypt_team_secret(master_key: &str, team_id: Uuid, name: &str, plaintext: &str) -> String {
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let (enc_key, mac_key) = derive_keys(master_key, team_id, name);
    let ciphertext = xor_keystream(&enc_key, &nonce, plaintext.as_bytes());
    let tag = compute_tag(&mac_key, team_id, name, &nonce, &ciphertext);
    let mut combined = Vec::with_capacity(NONCE_LEN + ciphertext.len() + TAG_LEN);
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&ciphertext);
    combined.extend_from_slice(&tag);
    format!("{}{}", CIPHERTEXT_PREFIX, BASE64.encode(&combined))
}

pub fn decrypt_team_secret(
    master_key: &str,
    team_id: Uuid,
    name: &str,
    stored: &str,
) -> BiomeResult<String> {
    let b64 = stored
        .strip_prefix(CIPHERTEXT_PREFIX)
        .ok_or_else(|| BiomeError::Internal("unsupported team secret ciphertext format".into()))?;
    let combined = BASE64
        .decode(b64)
        .map_err(|e| BiomeError::Internal(format!("corrupt team secret encoding: {}", e)))?;
    if combined.len() < NONCE_LEN + TAG_LEN {
        return Err(BiomeError::Internal("corrupt team secret payload length".into()));
    }
    let (nonce, rest) = combined.split_at(NONCE_LEN);
    let (ciphertext, tag) = rest.split_at(rest.len() - TAG_LEN);
    let (enc_key, mac_key) = derive_keys(master_key, team_id, name);
    let expected_tag = compute_tag(&mac_key, team_id, name, nonce, ciphertext);
    if !constant_time_eq_bytes(tag, &expected_tag) {
        return Err(BiomeError::Internal("team secret authentication failed".into()));
    }
    let plaintext = xor_keystream(&enc_key, nonce, ciphertext);
    String::from_utf8(plaintext)
        .map_err(|e| BiomeError::Internal(format!("decrypted secret is not valid UTF-8: {}", e)))
}

pub async fn resolve_team_secret(
    state: &Arc<AppState>,
    team_id: Uuid,
    name: &str,
) -> BiomeResult<String> {
    let rec = state
        .metadata
        .get_team_secret(team_id, name)
        .await?
        .ok_or_else(|| BiomeError::NotFound(format!("team secret `{}` not found", name)))?;
    decrypt_team_secret(&state.config.secrets_master_key, team_id, name, &rec.encrypted_value)
}
