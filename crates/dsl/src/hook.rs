use crate::expr::{
    default_post, eval_bool_with_budget, parse_yaml_spec, render_header_map_with_budget,
    render_json_templates_with_budget, render_nonempty_templates_with_budget,
    render_template_with_budget, validate_expr, validate_header_map_templates,
    validate_http_method, validate_json_templates, validate_kind_and_slug, validate_opt_template,
    validate_template, validate_templates, DslError, DslResult, EvalBudget,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

fn default_topic() -> String { "biome-events".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSpec {
    pub api_version: String,
    pub kind: String,
    pub metadata: HookMetadata,
    pub spec: HookBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookMetadata {
    pub slug: String,
    pub name: String,
    #[serde(default)] pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookBody {
    #[serde(default)] pub on: Vec<String>,
    pub when: String,
    pub actions: Vec<HookAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HookAction {
    Webhook {
        url: String,
        #[serde(default = "default_post")] method: String,
        #[serde(default)] headers: HashMap<String, String>,
        #[serde(default)] body: Value,
    },
    CreateNote {
        title: String,
        body: String,
        #[serde(default)] summary: Option<String>,
        #[serde(default)] tags: Vec<String>,
        #[serde(default)] metadata: Value,
    },
    PublishEvent {
        #[serde(default = "default_topic")] topic: String,
        #[serde(rename = "eventType", alias = "event_type")] event_type: String,
        title: String,
        #[serde(default)] summary: String,
        #[serde(default)] tags: Vec<String>,
        #[serde(default)] payload: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RenderedHookAction {
    Webhook { url: String, method: String, headers: HashMap<String, String>, body: Value },
    CreateNote { title: String, body: String, summary: Option<String>, tags: Vec<String>, metadata: Value },
    PublishEvent { topic: String, event_type: String, title: String, summary: String, tags: Vec<String>, payload: Value },
}

fn validate_hook_webhook_url(url: &str, allow_templates: bool) -> DslResult<()> {
    let lower_url = url.to_ascii_lowercase();
    if url.is_empty() || url != url.trim() || url.chars().any(char::is_control) {
        return Err(DslError::Validation(
            "hook webhook url must be a trimmed https://, http://, or ${secret:...} URL".into(),
        ));
    }
    if !allow_templates && url.chars().any(char::is_whitespace) {
        return Err(DslError::Validation(
            "rendered hook webhook url cannot contain whitespace".into(),
        ));
    }
    if let Some(rest) = url.strip_prefix("${secret:") {
        let Some((sec_name, tail)) = rest.split_once('}') else {
            return Err(DslError::Validation(
                "hook webhook url has unclosed `${secret:...}` placeholder".into(),
            ));
        };
        if sec_name.is_empty()
            || sec_name.len() > 128
            || !sec_name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(DslError::Validation(
                "hook webhook url has invalid secret placeholder name".into(),
            ));
        }
        if !tail.is_empty() && !tail.starts_with('/') {
            return Err(DslError::Validation(
                "hook webhook url using `${secret:...}` may only append a `/...` path".into(),
            ));
        }
        return Ok(());
    }
    if !(lower_url.starts_with("https://") || lower_url.starts_with("http://")) {
        return Err(DslError::Validation(
            "hook webhook url must be a trimmed https://, http://, or ${secret:...} URL".into(),
        ));
    }
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.contains("{{")
        || authority.contains("${secret:")
        || authority.chars().any(char::is_whitespace)
    {
        return Err(DslError::Validation(
            "hook webhook url must have a static host without credentials, backslashes, or template expressions".into(),
        ));
    }
    Ok(())
}

impl HookSpec {
    pub fn from_yaml(yaml: &str) -> DslResult<Self> {
        let spec: Self = parse_yaml_spec(yaml)?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> DslResult<()> {
        validate_kind_and_slug(&self.kind, "Hook", &self.metadata.slug)?;
        validate_expr(&self.spec.when)?;
        if self.spec.actions.is_empty() {
            return Err(DslError::Validation("hook spec must define at least one server-side action".into()));
        }
        if self.spec.actions.len() > 16 {
            return Err(DslError::Validation("hook spec cannot exceed 16 actions".into()));
        }
        for action in &self.spec.actions {
            match action {
                HookAction::Webhook { url, method, headers, body } => {
                    validate_hook_webhook_url(url, true)?;
                    validate_http_method(method)?;
                    validate_template(url)?;
                    validate_header_map_templates(headers)?;
                    validate_json_templates(body)?;
                }
                HookAction::CreateNote { title, body, summary, tags, metadata } => {
                    if tags.len() > 32 {
                        return Err(DslError::Validation("hook create_note tags cannot exceed 32 entries".into()));
                    }
                    validate_template(title)?;
                    validate_template(body)?;
                    validate_opt_template(summary)?;
                    validate_templates(tags)?;
                    validate_json_templates(metadata)?;
                }
                HookAction::PublishEvent { topic, event_type, title, summary, tags, payload } => {
                    if tags.len() > 32 {
                        return Err(DslError::Validation("hook publish_event tags cannot exceed 32 entries".into()));
                    }
                    validate_templates([topic, event_type, title, summary])?;
                    validate_templates(tags)?;
                    validate_json_templates(payload)?;
                }
            }
        }
        Ok(())
    }

    pub fn evaluate(&self, source_kind: &str, ctx: &Value) -> DslResult<Option<Vec<RenderedHookAction>>> {
        if !self.spec.on.is_empty() && !self.spec.on.iter().any(|s| s == source_kind) {
            return Ok(None);
        }
        let mut budget = EvalBudget::new();
        if !eval_bool_with_budget(&self.spec.when, ctx, &mut budget)? {
            return Ok(None);
        }
        let mut rendered = Vec::with_capacity(self.spec.actions.len());
        for action in &self.spec.actions {
            rendered.push(match action {
                HookAction::Webhook { url, method, headers, body } => {
                    let rendered_url = render_template_with_budget(url, ctx, &mut budget)?;
                    validate_hook_webhook_url(&rendered_url, false)?;
                    RenderedHookAction::Webhook {
                        url: rendered_url,
                        method: method.trim().to_ascii_uppercase(),
                        headers: render_header_map_with_budget(headers, ctx, &mut budget)?,
                        body: render_json_templates_with_budget(body, ctx, &mut budget)?,
                    }
                }
                HookAction::CreateNote { title, body, summary, tags, metadata } => RenderedHookAction::CreateNote {
                    title: render_template_with_budget(title, ctx, &mut budget)?,
                    body: render_template_with_budget(body, ctx, &mut budget)?,
                    summary: summary.as_deref().map(|s| render_template_with_budget(s, ctx, &mut budget)).transpose()?,
                    tags: render_nonempty_templates_with_budget(tags, ctx, &mut budget)?,
                    metadata: render_json_templates_with_budget(metadata, ctx, &mut budget)?,
                },
                HookAction::PublishEvent { topic, event_type, title, summary, tags, payload } => {
                    RenderedHookAction::PublishEvent {
                        topic: render_template_with_budget(topic, ctx, &mut budget)?,
                        event_type: render_template_with_budget(event_type, ctx, &mut budget)?,
                        title: render_template_with_budget(title, ctx, &mut budget)?,
                        summary: render_template_with_budget(summary, ctx, &mut budget)?,
                        tags: render_nonempty_templates_with_budget(tags, ctx, &mut budget)?,
                        payload: render_json_templates_with_budget(payload, ctx, &mut budget)?,
                    }
                }
            });
        }
        Ok(Some(rendered))
    }
}
