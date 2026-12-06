use crate::expr::{
    default_post, default_true, eval_bool, eval_bool_with_budget, eval_expr, eval_expr_with_budget,
    lowercase_headers_value, parse_yaml_spec, render_header_map_with_budget,
    render_json_templates_with_budget, render_template, render_template_with_budget,
    validate_expr, validate_header_map_templates, validate_http_method, validate_json_templates,
    validate_kind_and_slug, validate_opt_expr, validate_opt_template, validate_template,
    value_to_display_string, DslError, DslResult, EvalBudget,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

fn default_oauth2_kind() -> String { "oauth2".to_string() }
fn default_token_field() -> String { "access_token".to_string() }
fn default_match_mode() -> String { "first".to_string() }
fn default_poll_interval() -> u64 { 60 }

macro_rules! camel_dto {
    ($($(#[$meta:meta])* pub struct $name:ident { $($body:tt)* })*) => {
        $(
            #[derive(Debug, Clone, Serialize, Deserialize)]
            #[serde(rename_all = "camelCase")]
            $(#[$meta])*
            pub struct $name { $($body)* }
        )*
    };
}

camel_dto! {
    pub struct ProviderSpec {
        pub api_version: String,
        pub kind: String,
        pub metadata: ProviderMetadata,
        pub spec: ProviderBody,
    }
    pub struct ProviderMetadata {
        pub slug: String,
        pub name: String,
        #[serde(default)] pub description: Option<String>,
    }
    pub struct ProviderBody {
        pub source: ProviderSource,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub auth: Option<ProviderAuthSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub connect: Option<ProviderConnectSpec>,
        #[serde(default)] pub pubsub: Option<ProviderPubSubConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub retention_days: Option<u32>,
        #[serde(default)] pub events: HashMap<String, EventSchemaSpec>,
        #[serde(default = "default_true")] pub strict_events: bool,
        #[serde(default = "default_match_mode")] pub match_mode: String,
        pub rules: Vec<ProviderRule>,
    }
    pub struct ProviderAuthSpec {
        #[serde(default = "default_oauth2_kind")] pub kind: String,
        pub authorize_url: String,
        pub token_url: String,
        #[serde(default)] pub scopes: Vec<String>,
        pub client_id_secret_ref: String,
        pub client_secret_ref: String,
        pub save_token_as: String,
        #[serde(default = "default_token_field")] pub token_field: String,
    }
    #[derive(Default)]
    pub struct ProviderConnectSpec {
        #[serde(default)] pub params: HashMap<String, ConnectParamSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub webhook_secret_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub token: Option<ConnectTokenSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub register: Option<ConnectHttpSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub manual_instructions: Option<String>,
    }
    #[derive(Default)]
    pub struct ConnectParamSpec {
        #[serde(default)] pub required: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub default: Option<String>,
    }
    #[derive(Default)]
    pub struct ConnectTokenSpec {
        #[serde(default, skip_serializing_if = "Option::is_none")] pub secret_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub env_var: Option<String>,
        #[serde(default)] pub cli_fallback: Vec<String>,
    }
    pub struct ConnectHttpSpec {
        #[serde(default = "default_post")] pub method: String,
        pub url: String,
        #[serde(default)] pub headers: HashMap<String, String>,
        #[serde(default)] pub body: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub remote_id_expr: Option<String>,
    }
    pub struct EventSchemaSpec {
        #[serde(default)] pub description: Option<String>,
        #[serde(default)] pub fields: HashMap<String, EventFieldSchema>,
    }
    pub struct EventFieldSchema {
        #[serde(rename = "type")] pub field_type: String,
        #[serde(default)] pub required: bool,
        #[serde(rename = "enum", default)] pub allowed_values: Vec<Value>,
    }
    pub struct ProviderSource {
        #[serde(rename = "type")] pub source_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub signature: Option<WebhookSignatureConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub challenge: Option<WebhookChallengeConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub poll: Option<PollSourceConfig>,
    }
    pub struct WebhookChallengeConfig {
        pub when: String,
        pub response_expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub response_key: Option<String>,
    }
    pub struct WebhookSignatureConfig {
        pub header: String,
        pub algorithm: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub secret_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub secret_env: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub secret_value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub prefix: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub timestamp_header: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")] pub signature_version: Option<String>,
    }
    pub struct PollEndpointConfig {
        pub url: String,
        #[serde(default)] pub headers: HashMap<String, String>,
        #[serde(default)] pub items_expr: Option<String>,
        #[serde(default)] pub source_header: Option<String>,
    }
    pub struct PollSourceConfig {
        #[serde(default)] pub url: String,
        #[serde(default = "default_poll_interval")] pub interval_seconds: u64,
        #[serde(default)] pub headers: HashMap<String, String>,
        #[serde(default)] pub items_expr: Option<String>,
        #[serde(default)] pub endpoints: Vec<PollEndpointConfig>,
    }
    pub struct ProviderPubSubConfig { pub topic: String }
    pub struct ProviderRule { pub name: String, pub when: String, pub extract: ProviderExtract }
    pub struct ProviderExtract {
        pub event_type: String,
        #[serde(default)] pub external_id: Option<String>,
        pub actor: String,
        pub title: String,
        #[serde(default)] pub summary: Option<String>,
        #[serde(default)] pub tags: Option<String>,
        #[serde(default)] pub metadata: HashMap<String, String>,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedConnectHttp {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NormalizedProviderEvent {
    pub rule_name: String,
    pub topic: String,
    pub event_type: String,
    pub external_id: Option<String>,
    pub actor: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub metadata: Value,
}

fn validate_provider_url_template(field: &str, raw: &str) -> DslResult<()> {
    if raw != raw.trim() || raw.is_empty() {
        return Err(DslError::Validation(format!("provider {} must be a trimmed non-empty URL", field)));
    }
    let lower = raw.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(DslError::Validation(format!("provider {} must start with http:// or https://", field)));
    }
    if raw.chars().any(|c| c.is_control()) {
        return Err(DslError::Validation(format!("provider {} cannot contain control characters", field)));
    }
    let after_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') || authority.contains("{{") {
        return Err(DslError::Validation(format!(
            "provider {} must have a static host without credentials, backslashes, or template expressions",
            field
        )));
    }
    Ok(())
}

fn validate_url_params_safe(ctx: &Value) -> DslResult<()> {
    if let Some(params) = ctx.get("params").and_then(|v| v.as_object()) {
        for (k, v) in params {
            if let Some(s) = v.as_str() {
                if s.contains("..")
                    || s.contains('?')
                    || s.contains('#')
                    || s.contains('\\')
                    || s.contains('@')
                    || s.contains(':')
                    || s.contains('%')
                    || s.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    return Err(DslError::Validation(format!(
                        "connect parameter `{}` contains disallowed URL characters",
                        k
                    )));
                }
            }
        }
    }
    Ok(())
}

fn validate_rendered_http_url(field: &str, url: &str) -> DslResult<()> {
    let lower = url.to_ascii_lowercase();
    if url != url.trim()
        || !(lower.starts_with("https://") || lower.starts_with("http://"))
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(DslError::Validation(format!("rendered {} must be a valid http:// or https:// URL", field)));
    }
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return Err(DslError::Validation(format!("rendered {} has missing host or disallowed authority characters", field)));
    }
    Ok(())
}

impl ProviderSpec {
    pub fn from_yaml(yaml: &str) -> DslResult<Self> {
        let spec: Self = parse_yaml_spec(yaml)?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn to_yaml(&self) -> DslResult<String> {
        self.validate()?;
        serde_yaml::to_string(self).map_err(|e| DslError::Yaml(e.to_string()))
    }

    pub fn validate(&self) -> DslResult<()> {
        validate_kind_and_slug(&self.kind, "Provider", &self.metadata.slug)?;
        if !matches!(self.spec.source.source_type.as_str(), "webhook" | "poll") {
            return Err(DslError::Validation(format!(
                "unsupported source.type `{}` (expected `webhook` or `poll`)",
                self.spec.source.source_type
            )));
        }
        if !matches!(self.spec.match_mode.as_str(), "first" | "all") {
            return Err(DslError::Validation(format!(
                "unsupported matchMode `{}` (expected `first` or `all`)",
                self.spec.match_mode
            )));
        }
        if self.spec.events.len() > 64 {
            return Err(DslError::Validation("provider spec cannot exceed 64 declared event schemas".into()));
        }
        for (ev_name, schema) in &self.spec.events {
            if ev_name.trim().is_empty() {
                return Err(DslError::Validation("declared event schema name cannot be empty".into()));
            }
            for (field_name, field_schema) in &schema.fields {
                if !matches!(
                    field_schema.field_type.as_str(),
                    "string" | "number" | "integer" | "boolean" | "array" | "object" | "any"
                ) {
                    return Err(DslError::Validation(format!(
                        "event `{}` field `{}` has unsupported type `{}`",
                        ev_name, field_name, field_schema.field_type
                    )));
                }
            }
        }
        if let Some(days) = self.spec.retention_days {
            if days > 36_500 {
                return Err(DslError::Validation("spec.retentionDays must be <= 36500 (or 0 to keep forever)".into()));
            }
        }
        if self.spec.source.source_type == "poll" {
            let poll = self.spec.source.poll.as_ref().ok_or_else(|| {
                DslError::Validation("source.poll is required when source.type is `poll`".into())
            })?;
            if poll.url.trim().is_empty() && poll.endpoints.is_empty() {
                return Err(DslError::Validation("source.poll.url or source.poll.endpoints is required".into()));
            }
            if poll.endpoints.len() > 8 {
                return Err(DslError::Validation("source.poll.endpoints cannot exceed 8 entries".into()));
            }
            if !poll.url.trim().is_empty() {
                validate_provider_url_template("source.poll.url", &poll.url)?;
                validate_template(&poll.url)?;
            }
            validate_header_map_templates(&poll.headers)?;
            validate_opt_expr(&poll.items_expr)?;
            for ep in &poll.endpoints {
                if ep.url.trim().is_empty() {
                    return Err(DslError::Validation("source.poll.endpoints[].url cannot be empty".into()));
                }
                validate_provider_url_template("source.poll.endpoints[].url", &ep.url)?;
                validate_template(&ep.url)?;
                validate_header_map_templates(&ep.headers)?;
                validate_opt_expr(&ep.items_expr)?;
            }
            if poll.interval_seconds < 5 {
                return Err(DslError::Validation("source.poll.intervalSeconds must be >= 5".into()));
            }
        } else if let Some(poll) = &self.spec.source.poll {
            validate_opt_expr(&poll.items_expr)?;
            for ep in &poll.endpoints {
                validate_opt_expr(&ep.items_expr)?;
            }
        }
        if let Some(sig) = &self.spec.source.signature {
            if sig.header.trim().is_empty() {
                return Err(DslError::Validation("source.signature.header cannot be empty".into()));
            }
            if !matches!(sig.algorithm.as_str(), "hmac-sha256" | "token") {
                return Err(DslError::Validation(format!(
                    "unsupported source.signature.algorithm `{}` (expected `hmac-sha256` or `token`)",
                    sig.algorithm
                )));
            }
            if sig.secret_env.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return Err(DslError::Validation(
                    "source.signature.secretEnv is not permitted; use secretRef with team secrets".into(),
                ));
            }
            if sig.secret_value.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return Err(DslError::Validation(
                    "source.signature.secretValue is not permitted; use secretRef with encrypted team secrets".into(),
                ));
            }
            if !sig.secret_ref.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return Err(DslError::Validation(
                    "source.signature requires `secretRef`".into(),
                ));
            }
        }
        if let Some(ch) = &self.spec.source.challenge {
            validate_expr(&ch.when)?;
            validate_expr(&ch.response_expr)?;
        }
        if let Some(auth) = &self.spec.auth {
            if auth.kind != "oauth2" {
                return Err(DslError::Validation(format!(
                    "unsupported provider auth kind `{}` (expected `oauth2`)",
                    auth.kind
                )));
            }
            if auth.authorize_url.trim().is_empty() || auth.token_url.trim().is_empty() {
                return Err(DslError::Validation("provider auth.authorizeUrl and auth.tokenUrl are required".into()));
            }
            for (field, u) in [("auth.authorizeUrl", &auth.authorize_url), ("auth.tokenUrl", &auth.token_url)] {
                validate_rendered_http_url(field, u)?;
            }
            if auth.client_id_secret_ref.trim().is_empty()
                || auth.client_secret_ref.trim().is_empty()
                || auth.save_token_as.trim().is_empty()
            {
                return Err(DslError::Validation(
                    "provider auth secret refs (clientIdSecretRef, clientSecretRef, saveTokenAs) are required".into(),
                ));
            }
            if auth.token_field.trim().is_empty() {
                return Err(DslError::Validation("provider auth.tokenField cannot be empty".into()));
            }
        }
        if let Some(conn) = &self.spec.connect {
            if let Some(reg) = &conn.register {
                if reg.url.trim().is_empty() {
                    return Err(DslError::Validation("provider connect.register.url cannot be empty".into()));
                }
                validate_provider_url_template("connect.register.url", &reg.url)?;
                validate_http_method(&reg.method)?;
                validate_template(&reg.url)?;
                validate_header_map_templates(&reg.headers)?;
                validate_json_templates(&reg.body)?;
                validate_opt_expr(&reg.remote_id_expr)?;
            }
            validate_opt_template(&conn.manual_instructions)?;
        }
        if self.spec.rules.is_empty() {
            return Err(DslError::Validation("provider spec must define at least one rule".into()));
        }
        if self.spec.rules.len() > 64 {
            return Err(DslError::Validation("provider spec cannot exceed 64 rules".into()));
        }
        for rule in &self.spec.rules {
            let ex = &rule.extract;
            if ex.metadata.len() > 64 {
                return Err(DslError::Validation("provider rule extract.metadata cannot exceed 64 entries".into()));
            }
            for e in [&rule.when, &ex.event_type, &ex.actor, &ex.title] { validate_expr(e)?; }
            for e in [&ex.external_id, &ex.summary, &ex.tags] { validate_opt_expr(e)?; }
            ex.metadata.values().try_for_each(|e| validate_expr(e))?;
        }
        Ok(())
    }

    pub fn render_connect_http(&self, ctx: &Value) -> DslResult<Option<RenderedConnectHttp>> {
        let Some(reg) = self.spec.connect.as_ref().and_then(|c| c.register.as_ref()) else {
            return Ok(None);
        };
        validate_url_params_safe(ctx)?;
        let mut budget = EvalBudget::new();
        let url = render_template_with_budget(&reg.url, ctx, &mut budget)?;
        validate_rendered_http_url("connect.register.url", &url)?;
        Ok(Some(RenderedConnectHttp {
            method: reg.method.trim().to_ascii_uppercase(),
            url,
            headers: render_header_map_with_budget(&reg.headers, ctx, &mut budget)?,
            body: render_json_templates_with_budget(&reg.body, ctx, &mut budget)?,
        }))
    }

    pub fn render_manual_instructions(&self, ctx: &Value) -> DslResult<Option<String>> {
        let Some(instr) = self.spec.connect.as_ref().and_then(|c| c.manual_instructions.as_deref()) else {
            return Ok(None);
        };
        Ok(Some(render_template(instr, ctx)?))
    }

    pub fn evaluate_challenge(&self, headers: &HashMap<String, String>, payload: &Value) -> DslResult<Option<Value>> {
        let Some(ch) = &self.spec.source.challenge else { return Ok(None) };
        let ctx = serde_json::json!({ "headers": lowercase_headers_value(headers), "payload": payload });
        if !eval_bool(&ch.when, &ctx)? { return Ok(None); }
        let val = eval_expr(&ch.response_expr, &ctx)?;
        Ok(Some(match ch.response_key.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(key) => Value::Object(Map::from_iter([(key.to_string(), val)])),
            None => val,
        }))
    }

    pub fn evaluate(&self, headers: &HashMap<String, String>, payload: &Value) -> DslResult<Option<NormalizedProviderEvent>> {
        Ok(self.evaluate_all(headers, payload)?.into_iter().next())
    }

    pub fn evaluate_all(&self, headers: &HashMap<String, String>, payload: &Value) -> DslResult<Vec<NormalizedProviderEvent>> {
        let ctx = serde_json::json!({
            "headers": lowercase_headers_value(headers),
            "payload": payload,
            "provider": { "slug": self.metadata.slug, "name": self.metadata.name }
        });
        let topic = self.spec.pubsub.as_ref().map(|p| p.topic.clone()).unwrap_or_else(|| "biome-events".to_string());
        let mut results = Vec::new();
        let mut budget = EvalBudget::new();
        for rule in &self.spec.rules {
            if !eval_bool_with_budget(&rule.when, &ctx, &mut budget)? { continue; }
            let ex = &rule.extract;
            let event_type = value_to_display_string(&eval_expr_with_budget(&ex.event_type, &ctx, &mut budget)?);
            let actor = value_to_display_string(&eval_expr_with_budget(&ex.actor, &ctx, &mut budget)?);
            let title = value_to_display_string(&eval_expr_with_budget(&ex.title, &ctx, &mut budget)?);
            let external_id = match &ex.external_id {
                Some(e) => match eval_expr_with_budget(e, &ctx, &mut budget)? {
                    Value::Null => None,
                    v => Some(value_to_display_string(&v)),
                },
                None => None,
            };
            let summary = match &ex.summary {
                Some(e) => value_to_display_string(&eval_expr_with_budget(e, &ctx, &mut budget)?),
                None => String::new(),
            };
            let tags = match &ex.tags {
                Some(e) => match eval_expr_with_budget(e, &ctx, &mut budget)? {
                    Value::Array(arr) => arr.into_iter()
                        .filter(|v| !v.is_null())
                        .map(|v| value_to_display_string(&v))
                        .filter(|s| !s.is_empty())
                        .collect(),
                    Value::String(s) if !s.is_empty() => vec![s],
                    _ => vec![],
                },
                None => vec![],
            };
            let metadata = Value::Object(
                ex.metadata
                    .iter()
                    .map(|(k, expr)| Ok((k.clone(), eval_expr_with_budget(expr, &ctx, &mut budget)?)))
                    .collect::<DslResult<_>>()?,
            );
            self.validate_event_against_schema(&event_type, &metadata)?;
            results.push(NormalizedProviderEvent {
                rule_name: rule.name.clone(), topic: topic.clone(), event_type,
                external_id, actor, title, summary, tags, metadata,
            });
            if self.spec.match_mode == "first" { break; }
        }
        Ok(results)
    }

    fn validate_event_against_schema(&self, event_type: &str, metadata: &Value) -> DslResult<()> {
        if self.spec.events.is_empty() { return Ok(()); }
        let Some(schema) = self.spec.events.get(event_type) else {
            return if self.spec.strict_events {
                Err(DslError::Validation(format!(
                    "event type `{}` is not declared in provider `{}` event schemas",
                    event_type, self.metadata.slug
                )))
            } else {
                Ok(())
            };
        };
        let meta_obj = metadata.as_object();
        for (field_name, field_schema) in &schema.fields {
            match meta_obj.and_then(|m| m.get(field_name)) {
                None | Some(Value::Null) if field_schema.required => {
                    return Err(DslError::Validation(format!(
                        "event `{}` missing required metadata field `{}`",
                        event_type, field_name
                    )));
                }
                None | Some(Value::Null) => {}
                Some(v) => {
                    let type_ok = match field_schema.field_type.as_str() {
                        "string" => v.is_string(),
                        "number" => v.is_number(),
                        "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
                        "boolean" => v.is_boolean(),
                        "array" => v.is_array(),
                        "object" => v.is_object(),
                        "any" => true,
                        _ => false,
                    };
                    if !type_ok {
                        return Err(DslError::Validation(format!(
                            "event `{}` field `{}` expected type `{}`, got `{}`",
                            event_type, field_name, field_schema.field_type, v
                        )));
                    }
                    if !field_schema.allowed_values.is_empty() && !field_schema.allowed_values.contains(v) {
                        return Err(DslError::Validation(format!(
                            "event `{}` field `{}` value `{}` is not in allowed enum",
                            event_type, field_name, v
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}
