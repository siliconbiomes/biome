use crate::api::Api;
use anyhow::{bail, Result};
use biome_core::{CreateNoteRequest, UpsertTeamSecretRequest, UpsertYamlSpecRequest};
use serde_json::{json, Value};
use uuid::Uuid;

pub const LEGACY_NOTIFY_HOOK_SLUG: &str = "notify-worker-updates";
pub const LEGACY_NOTIFY_SECRET_NAME: &str = "NOTIFY_WEBHOOK_URL";

pub fn generate_ntfy_topic() -> String {
    format!("biome-{}", Uuid::new_v4().simple())
}

pub fn validate_dest_name(raw: &str) -> Result<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 32 {
        bail!("destination name must be 1-32 characters");
    }
    if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        || name.starts_with('-')
        || name.ends_with('-')
    {
        bail!("destination name `{}` may only contain lowercase letters, digits, and `-`", raw);
    }
    Ok(name)
}

pub fn notify_hook_slug(dest: &str) -> String {
    format!("notify-{}", dest)
}

pub fn notify_secret_name(dest: &str) -> String {
    format!("NOTIFY_WEBHOOK_URL_{}", dest.replace('-', "_").to_ascii_uppercase())
}

pub fn validate_ntfy_topic(raw: &str) -> Result<String> {
    let topic = raw.trim();
    if topic.len() < 4 || topic.len() > 64 {
        bail!("ntfy topic must be 4-64 characters (got `{}`)", topic);
    }
    if !topic.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        bail!("ntfy topic may only contain ASCII letters, digits, `-`, and `_`");
    }
    Ok(topic.to_string())
}

pub fn validate_notify_url(raw: &str, allow_http_loopback: bool) -> Result<String> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| anyhow::anyhow!("invalid notification URL (expected https://...)"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("notification URL cannot contain embedded credentials");
    }
    let host = parsed.host_str().unwrap_or("");
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http_loopback && is_loopback => {}
        _ => bail!("notification URL must use https://"),
    }
    if host.is_empty() {
        bail!("notification URL missing host");
    }
    Ok(parsed.to_string())
}

pub fn build_notify_hook_yaml(channel: &str, dest_name: &str) -> String {
    let slug = notify_hook_slug(dest_name);
    let secret = notify_secret_name(dest_name);
    let (name, desc, action_block) = match channel {
        "ntfy" => (
            format!("Notify {} (ntfy)", dest_name),
            "Pushes worker updates, trigger alerts, and ci-fix/notify notes to ntfy",
            format!(
                r#"    - type: webhook
      url: "${{secret:{secret}}}"
      method: POST
      headers:
        Title: "Biome: {{{{ event.title }}}}"
        Tags: "robot"
      body: "{{{{ event.summary }}}}""#,
                secret = secret
            ),
        ),
        "slack" => (
            format!("Notify {} (Slack)", dest_name),
            "Posts worker updates, trigger alerts, and ci-fix/notify notes to Slack Incoming Webhook",
            format!(
                r#"    - type: webhook
      url: "${{secret:{secret}}}"
      method: POST
      body:
        text: "*Biome: {{{{ event.title }}}}*\n{{{{ event.summary }}}}""#,
                secret = secret
            ),
        ),
        "discord" => (
            format!("Notify {} (Discord)", dest_name),
            "Posts worker updates, trigger alerts, and ci-fix/notify notes to Discord Webhook",
            format!(
                r#"    - type: webhook
      url: "${{secret:{secret}}}"
      method: POST
      body:
        content: "**Biome: {{{{ event.title }}}}**\n{{{{ event.summary }}}}""#,
                secret = secret
            ),
        ),
        _ => (
            format!("Notify {} (Webhook)", dest_name),
            "POSTs worker updates, trigger alerts, and ci-fix/notify notes to custom webhook",
            format!(
                r#"    - type: webhook
      url: "${{secret:{secret}}}"
      method: POST
      body:
        event_type: "{{{{ event.event_type }}}}"
        title: "{{{{ event.title }}}}"
        summary: "{{{{ event.summary }}}}"
        tags: "{{{{ join(event.tags, \",\") }}}}""#,
                secret = secret
            ),
        ),
    };
    format!(
        r#"apiVersion: biomes.dev/v1
kind: Hook
metadata:
  slug: {slug}
  name: {name}
  description: {desc}
spec:
  on: ["coordinator", "note"]
  when: '((event.event_type in ["coordinator.session.completed", "coordinator.session.failed", "coordinator.notify"]) && (!exists(event.metadata.destinations) || len(event.metadata.destinations) == 0 || "{dest}" in event.metadata.destinations)) || (event.event_type == "note.created" && "notify" in event.tags)'
  actions:
{action_block}
"#,
        slug = slug,
        name = name,
        desc = desc,
        dest = dest_name,
        action_block = action_block,
    )
}

pub async fn configure_notify_channel(
    api: &Api, team_id: Uuid, channel: &str, dest_name: &str, url: &str, expose_subscribe_url: bool,
) -> Result<Value> {
    let dest = validate_dest_name(dest_name)?;
    let allow_loopback = reqwest::Url::parse(&api.server)
        .ok()
        .and_then(|u| u.host_str().map(|h| matches!(h, "127.0.0.1" | "localhost" | "::1" | "[::1]")))
        .unwrap_or(false);
    let validated_url = validate_notify_url(url, allow_loopback)?;
    let hook_slug = notify_hook_slug(&dest);
    let secret_name = notify_secret_name(&dest);
    let secret_req = UpsertTeamSecretRequest {
        name: secret_name.clone(),
        value: validated_url.clone(),
        description: Some(format!("Biome {} notification endpoint `{}` (configured via bio notify)", channel, dest)),
    };
    let _: Value = api.post_json(&format!("/api/v1/teams/{}/secrets", team_id), &secret_req).await?;
    let hook_yaml = build_notify_hook_yaml(channel, &dest);
    let hook_req = UpsertYamlSpecRequest { yaml: hook_yaml, enabled: true };
    let _: Value = api.post_json(&format!("/api/v1/teams/{}/hooks", team_id), &hook_req).await?;
    let mut out = json!({
        "configured": true,
        "name": dest,
        "channel": channel,
        "hook_slug": hook_slug,
        "secret_name": secret_name,
    });
    if expose_subscribe_url {
        if let Some(obj) = out.as_object_mut() {
            obj.insert("subscribe_url".to_string(), Value::String(validated_url.clone()));
            obj.insert(
                "instructions".to_string(),
                Value::String(format!(
                    "Open {} in your browser or subscribe in the free ntfy iOS/Android app (no account required).",
                    validated_url
                )),
            );
        }
    }
    Ok(out)
}

pub async fn send_test_notification(api: &Api, team_id: Uuid) -> Result<Value> {
    let req = CreateNoteRequest {
        title: "Biome notification test".to_string(),
        summary: Some("Your Biome worker & trigger notifications are connected!".to_string()),
        content: "Test notification sent by `bio notify test`.".to_string(),
        tags: vec!["notify".to_string(), "test".to_string()],
        author_kind: Some("user".to_string()),
        parent_note_id: None,
        supersedes_note_id: None,
        valid_until: None,
        metadata: json!({ "source": "bio_notify_test" }),
    };
    api.post_json(&format!("/api/v1/teams/{}/notes", team_id), &req).await
}

pub async fn get_notify_status(api: &Api, team_id: Uuid) -> Result<Value> {
    let hooks: Value = api.get_json(&format!("/api/v1/teams/{}/hooks", team_id)).await?;
    let secrets: Value = api.get_json(&format!("/api/v1/teams/{}/secrets", team_id)).await?;
    let secret_names: std::collections::HashSet<String> = secrets
        .get("secrets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut destinations = Vec::new();
    if let Some(arr) = hooks.get("hooks").and_then(Value::as_array) {
        for h in arr {
            let Some(slug) = h.get("slug").and_then(Value::as_str) else { continue };
            let Some(dest) = slug.strip_prefix("notify-") else { continue };
            let expected_secret = if slug == LEGACY_NOTIFY_HOOK_SLUG {
                LEGACY_NOTIFY_SECRET_NAME.to_string()
            } else {
                notify_secret_name(dest)
            };
            let has_secret = secret_names.contains(&expected_secret);
            destinations.push(json!({
                "name": dest,
                "hook_slug": slug,
                "hook_name": h.get("name").cloned().unwrap_or(Value::Null),
                "enabled": h.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                "secret_name": expected_secret,
                "secret_configured": has_secret,
            }));
        }
    }
    let desktop_disabled = std::env::var("BIOME_DISABLE_DESKTOP_NOTIFY").ok().as_deref() == Some("1");
    let any_ready = destinations
        .iter()
        .any(|d| d.get("enabled").and_then(Value::as_bool).unwrap_or(false) && d.get("secret_configured").and_then(Value::as_bool).unwrap_or(false));
    Ok(json!({
        "desktop_notifications": !desktop_disabled,
        "remote_enabled": any_ready,
        "destinations": destinations,
    }))
}

pub async fn disable_notify(api: &Api, team_id: Uuid, target: Option<&str>) -> Result<Value> {
    if let Some(raw_name) = target {
        let dest = validate_dest_name(raw_name)?;
        let slug = notify_hook_slug(&dest);
        let secret = if slug == LEGACY_NOTIFY_HOOK_SLUG {
            LEGACY_NOTIFY_SECRET_NAME.to_string()
        } else {
            notify_secret_name(&dest)
        };
        let hook_removed = api
            .delete(&format!("/api/v1/teams/{}/hooks/{}", team_id, biome_core::percent_encode_unreserved(&slug)))
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        let secret_removed = api
            .delete(&format!("/api/v1/teams/{}/secrets/{}", team_id, biome_core::percent_encode_unreserved(&secret)))
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        return Ok(json!({
            "disabled": true,
            "removed": [dest],
            "hook_removed": hook_removed,
            "secret_removed": secret_removed,
        }));
    }

    let status = get_notify_status(api, team_id).await?;
    let mut removed = Vec::new();
    let mut hooks_removed = 0usize;
    let mut secrets_removed = 0usize;
    if let Some(arr) = status.get("destinations").and_then(Value::as_array) {
        for d in arr {
            let Some(slug) = d.get("hook_slug").and_then(Value::as_str) else { continue };
            let Some(name) = d.get("name").and_then(Value::as_str) else { continue };
            let Some(secret) = d.get("secret_name").and_then(Value::as_str) else { continue };
            if api.delete(&format!("/api/v1/teams/{}/hooks/{}", team_id, biome_core::percent_encode_unreserved(slug))).await.is_ok_and(|r| r.status().is_success()) {
                hooks_removed += 1;
            }
            if api.delete(&format!("/api/v1/teams/{}/secrets/{}", team_id, biome_core::percent_encode_unreserved(secret))).await.is_ok_and(|r| r.status().is_success()) {
                secrets_removed += 1;
            }
            removed.push(name.to_string());
        }
    }
    Ok(json!({
        "disabled": true,
        "removed": removed,
        "hooks_removed": hooks_removed,
        "secrets_removed": secrets_removed,
    }))
}
