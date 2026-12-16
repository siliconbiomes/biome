use crate::coordinator::process_coordinator_event;
use crate::scribe::{process_chat_thread_rollup, process_scribe_event};
use crate::secrets::resolve_team_secret;
use crate::{
    index_event_embedding, index_note_embedding, publish_event_envelope, put_json_bytes_blob,
    put_text_blob, AppState,
};
use chrono::Utc;
use biome_core::{
    BiomeError, BiomeEvent, BiomeResult, HookActionResult, HookExecution, HookRecord, Note,
    PubSubEventEnvelope,
};
use biome_dsl::{HookSpec, RenderedHookAction};
use serde_json::{json, Value};
use std::sync::Arc;
use tracing::{error, info, warn};
use uuid::Uuid;

fn action_result(action_type: &str, status: &str, detail: Value) -> HookActionResult {
    HookActionResult { action_type: action_type.to_string(), status: status.to_string(), detail }
}

async fn record_hook_exec(
    state: &Arc<AppState>,
    hook_rec: &HookRecord,
    event: &BiomeEvent,
    actions_run: Vec<HookActionResult>,
    error: Option<String>,
) -> BiomeResult<HookExecution> {
    let exec = HookExecution {
        id: Uuid::new_v4(),
        hook_id: hook_rec.id,
        hook_slug: hook_rec.slug.clone(),
        team_id: event.team_id,
        event_id: event.id,
        status: if error.is_none() { "succeeded" } else { "failed" }.to_string(),
        actions_run,
        error,
        executed_at: Utc::now(),
    };
    state.metadata.record_hook_execution(exec.clone()).await?;
    Ok(exec)
}

async fn render_webhook_header_safe(
    state: &Arc<AppState>, team_id: Uuid, raw: &str, ctx: &Value,
) -> BiomeResult<String> {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${secret:") {
        let prefix = &rest[..start];
        if !prefix.is_empty() {
            let rendered = biome_dsl::render_template(prefix, ctx)
                .map_err(|e| BiomeError::Dsl(e.to_string()))?;
            out.push_str(&rendered);
        }
        let after = &rest[start + 9..];
        let Some(end) = after.find('}') else {
            return Err(BiomeError::BadRequest("unterminated ${secret:...} placeholder".into()));
        };
        let secret_name = after[..end].trim();
        if !crate::is_secret_allowed_in_hook(secret_name) {
            return Err(BiomeError::Forbidden(format!(
                "secret `{}` cannot be referenced inside webhook hooks",
                secret_name
            )));
        }
        let secret_val = resolve_team_secret(state, team_id, secret_name).await?;
        out.push_str(&secret_val);
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        let rendered = biome_dsl::render_template(rest, ctx)
            .map_err(|e| BiomeError::Dsl(e.to_string()))?;
        out.push_str(&rendered);
    }
    Ok(out)
}

pub async fn process_event_hooks(
    state: &Arc<AppState>,
    envelope: &PubSubEventEnvelope,
) -> BiomeResult<Vec<HookExecution>> {
    let hook_depth = envelope.event.metadata.get("_hook_depth").and_then(|v| v.as_u64()).unwrap_or(0);
    if hook_depth >= 3 {
        warn!("skipping hook evaluation for event {}: max hook recursion depth reached", envelope.event.id);
        return Ok(Vec::new());
    }
    let hooks = state.metadata.list_hooks(envelope.event.team_id).await?;
    let ctx = json!({ "event": &envelope.event, "payload": &envelope.payload });
    let mut executions = Vec::new();

    for hook_rec in hooks {
        if !hook_rec.enabled {
            continue;
        }
        if envelope.event.source_kind == "hook" && envelope.event.provider_slug == hook_rec.slug {
            continue;
        }
        let Ok(spec) = HookSpec::from_yaml(&hook_rec.yaml_spec)
            .map_err(|e| warn!("hook `{}` has invalid YAML spec: {}", hook_rec.slug, e))
        else {
            continue;
        };
        let mut eval_spec = spec.clone();
        for act in &mut eval_spec.spec.actions {
            if let biome_dsl::hook::HookAction::Webhook { url, headers, .. } = act {
                *url = "https://placeholder.invalid".to_string();
                headers.clear();
            }
        }
        let mut matched = match eval_spec.evaluate(&envelope.event.source_kind, &ctx) {
            Ok(Some(actions)) => actions,
            Ok(None) => continue,
            Err(e) => {
                let err = Some(format!("hook predicate evaluation error: {}", e));
                executions.push(record_hook_exec(state, &hook_rec, &envelope.event, vec![], err).await?);
                continue;
            }
        };
        let mut secret_err = None;
        let mut redact_flags = Vec::with_capacity(matched.len());
        for (raw_act, rendered_act) in spec.spec.actions.iter().zip(matched.iter_mut()) {
            let mut redact_url = false;
            if let (
                biome_dsl::hook::HookAction::Webhook { url: raw_url, headers: raw_headers, .. },
                RenderedHookAction::Webhook { url: out_url, headers: out_headers, .. },
            ) = (raw_act, rendered_act)
            {
                redact_url = raw_url.contains("${secret:");
                match render_webhook_header_safe(state, envelope.event.team_id, raw_url, &ctx).await {
                    Ok(val) => *out_url = val,
                    Err(e) => {
                        secret_err = Some(e.to_string());
                        break;
                    }
                }
                for (k, raw_val) in raw_headers {
                    match render_webhook_header_safe(state, envelope.event.team_id, raw_val, &ctx).await {
                        Ok(val) => {
                            out_headers.insert(k.clone(), val);
                        }
                        Err(e) => {
                            secret_err = Some(e.to_string());
                            break;
                        }
                    }
                }
                if secret_err.is_some() { break; }
            }
            redact_flags.push(redact_url);
        }
        if let Some(err) = secret_err {
            executions.push(record_hook_exec(state, &hook_rec, &envelope.event, vec![], Some(err)).await?);
            continue;
        }

        let mut action_results = Vec::new();
        let mut overall_error = None;
        for (action, redact_url) in matched.into_iter().zip(redact_flags.into_iter()) {
            match execute_action(state, &hook_rec, &envelope.event, action, redact_url).await {
                Ok(res) => action_results.push(res),
                Err(e) => {
                    let msg = e.to_string();
                    action_results.push(action_result("error", "failed", json!({ "error": msg })));
                    overall_error = Some(msg);
                    break;
                }
            }
        }
        executions.push(
            record_hook_exec(state, &hook_rec, &envelope.event, action_results, overall_error).await?,
        );
    }

    Ok(executions)
}

async fn execute_action(
    state: &Arc<AppState>,
    hook_rec: &HookRecord,
    trigger_event: &BiomeEvent,
    action: RenderedHookAction,
    redact_url: bool,
) -> BiomeResult<HookActionResult> {
    match action {
        RenderedHookAction::Webhook { url, method, headers, body } => {
            if let Err(e) = crate::validate_egress_url(&state.config, &url).await {
                if redact_url {
                    return Err(BiomeError::Forbidden("secret webhook URL failed egress validation".into()));
                }
                return Err(e);
            }
            let display_url = if redact_url { "<secret-url>" } else { url.as_str() };
            let http_method = reqwest::Method::from_bytes(method.as_bytes())
                .map_err(|_| BiomeError::BadRequest(format!("invalid HTTP method: {}", method)))?;
            let mut req = state.http_client.request(http_method, &url);
            for (k, v) in &headers {
                let clean_v: String = v.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                req = req.header(k, clean_v);
            }
            if let Value::String(text) = &body {
                req = req.body(text.clone());
            } else if !body.is_null() {
                req = req.json(&body);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| BiomeError::Internal(format!("webhook request failed: {}", e.without_url())))?;
            let status = resp.status();
            if !status.is_success() {
                let bytes = crate::read_http_body_capped(resp, 4 * 1024, "webhook").await.unwrap_or_default();
                let resp_text: String = String::from_utf8_lossy(&bytes).chars().take(512).collect();
                warn!(url = %display_url, status = %status, body = %resp_text, "hook webhook returned non-success status");
                return Err(BiomeError::Internal(format!("webhook returned HTTP {}", status)));
            }
            Ok(action_result("webhook", "succeeded", json!({ "url": display_url, "http_status": status.as_u16() })))
        }
        RenderedHookAction::CreateNote { title, body, summary, tags, metadata } => {
            let note_id = Uuid::new_v4();
            let (blob_uri, sha, size) =
                put_text_blob(state, trigger_event.team_id, &format!("notes/{}.md", note_id), &body).await?;
            let now = Utc::now();
            let note = Note {
                id: note_id,
                team_id: trigger_event.team_id,
                author_id: hook_rec.created_by,
                author_kind: "hook".to_string(),
                title: title.clone(),
                summary,
                tags,
                content_blob_uri: blob_uri.clone(),
                content_sha256: sha,
                content_size_bytes: size,
                parent_note_id: None,
                supersedes_note_id: None,
                superseded_by_note_id: None,
                valid_until: None,
                metadata,
                created_at: now,
                updated_at: now,
            };
            state.metadata.create_note(note.clone()).await?;
            index_note_embedding(state, &note, &body, None).await?;
            Ok(action_result(
                "create_note",
                "succeeded",
                json!({ "note_id": note_id, "title": title, "content_blob_uri": blob_uri }),
            ))
        }
        RenderedHookAction::PublishEvent { topic, event_type, title, summary, tags, payload } => {
            let event_id = Uuid::new_v4();
            let payload_bytes = serde_json::to_vec(&payload)
                .map_err(|e| BiomeError::Internal(format!("serialize payload failed: {}", e)))?;
            let (blob_uri, sha, size) = put_json_bytes_blob(
                state, trigger_event.team_id, &format!("events/{}.json", event_id), &payload_bytes,
            )
            .await?;
            let now = Utc::now();
            let next_depth = trigger_event.metadata.get("_hook_depth").and_then(|v| v.as_u64()).unwrap_or(0).saturating_add(1);
            let derived = BiomeEvent {
                id: event_id,
                team_id: trigger_event.team_id,
                source_kind: "hook".to_string(),
                provider_slug: hook_rec.slug.clone(),
                event_type,
                external_id: Some(trigger_event.id.to_string()),
                actor: format!("hook:{}", hook_rec.slug),
                title,
                summary,
                tags,
                payload_blob_uri: blob_uri,
                payload_sha256: sha,
                payload_size_bytes: size,
                metadata: json!({ "parent_event_id": trigger_event.id, "hook_slug": hook_rec.slug, "_hook_depth": next_depth }),
                occurred_at: now,
                ingested_at: now,
            };
            state.metadata.create_event(derived.clone()).await?;
            index_event_embedding(state, &derived).await?;
            let effective_topic = if topic.trim().is_empty() || topic.trim() == "biome-events" {
                state.config.pubsub_topic.as_str()
            } else {
                topic.as_str()
            };
            let msg_id = publish_event_envelope(state, effective_topic, derived, payload).await?;
            Ok(action_result(
                "publish_event",
                "succeeded",
                json!({ "topic": effective_topic, "event_id": event_id, "pubsub_message_id": msg_id }),
            ))
        }
    }
}

pub(crate) fn send_local_desktop_notification(state: &Arc<AppState>, title: &str, body: &str) {
    if state.config.local_data_dir.is_none() {
        return;
    }
    if std::env::var("BIOME_DISABLE_DESKTOP_NOTIFY").ok().as_deref() == Some("1") {
        return;
    }
    let clean = |s: &str, max: usize| -> String {
        s.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(max)
            .collect::<String>()
            .trim()
            .to_string()
    };
    let safe_title = clean(title, 120);
    let safe_body = clean(body, 280);
    if safe_title.is_empty() && safe_body.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        tokio::spawn(async move {
            let script = "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run";
            if let Ok(mut child) = tokio::process::Command::new("osascript")
                .args(["-e", script, "--", &safe_title, &safe_body])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
            {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await;
            }
        });
    }
    #[cfg(target_os = "linux")]
    {
        let has_gui = std::env::var("DISPLAY").ok().is_some_and(|v| !v.trim().is_empty())
            || std::env::var("WAYLAND_DISPLAY").ok().is_some_and(|v| !v.trim().is_empty());
        if has_gui {
            tokio::spawn(async move {
                if let Ok(mut child) = tokio::process::Command::new("notify-send")
                    .args(["--app-name=Biome", "--", &safe_title, &safe_body])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                {
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await;
                }
            });
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (&safe_title, &safe_body);
    }
}

pub async fn process_event_pipeline(
    state: &Arc<AppState>,
    envelope: &PubSubEventEnvelope,
) -> BiomeResult<(usize, bool, usize)> {
    if envelope.event.source_kind == "provider" && state.config.async_webhook_embedding {
        if let Err(e) = index_event_embedding(state, &envelope.event).await {
            error!(event_id = %envelope.event.id, error = %e, "event embedding indexing failed; continuing pipeline");
        }
    }
    let hooks_count = match process_event_hooks(state, envelope).await {
        Ok(h) => h.len(),
        Err(e) => {
            error!(event_id = %envelope.event.id, error = %e, "event hooks stage failed; continuing pipeline");
            0
        }
    };
    let session_scribe_ran = match process_scribe_event(state, envelope).await {
        Ok(s) => s.is_some(),
        Err(e) => {
            error!(event_id = %envelope.event.id, error = %e, "scribe stage failed; continuing pipeline");
            false
        }
    };
    let thread_rollup_ran = match process_chat_thread_rollup(state, envelope).await {
        Ok(r) => r.is_some(),
        Err(e) => {
            error!(event_id = %envelope.event.id, error = %e, "thread rollup stage failed; continuing pipeline");
            false
        }
    };
    let dispatches_count = match process_coordinator_event(state, envelope).await {
        Ok(d) => d.len(),
        Err(e) => {
            error!(event_id = %envelope.event.id, error = %e, "coordinator stage failed");
            0
        }
    };
    Ok((hooks_count, session_scribe_ran || thread_rollup_ran, dispatches_count))
}

pub async fn drain_pubsub_once(state: &Arc<AppState>, max_messages: usize) -> BiomeResult<usize> {
    let sub = &state.config.pubsub_subscription;
    let msgs = state.pubsub.pull(sub, max_messages).await?;
    if msgs.is_empty() {
        return Ok(0);
    }

    let mut processed = 0usize;
    for msg in &msgs {
        match serde_json::from_slice::<PubSubEventEnvelope>(&msg.data) {
            Ok(envelope) => {
                if let Err(e) = process_event_pipeline(state, &envelope).await {
                    error!("event pipeline processing failed for message {}: {}", msg.message_id, e);
                }
            }
            Err(e) => warn!("dropping malformed Pub/Sub message {}: {}", msg.message_id, e),
        }
        if let Err(e) = state.pubsub.ack(sub, std::slice::from_ref(&msg.ack_id)).await {
            warn!("failed acking Pub/Sub message {}: {}", msg.message_id, e);
        }
        processed += 1;
    }

    info!("processed and acked {} Pub/Sub messages", processed);
    Ok(processed)
}
