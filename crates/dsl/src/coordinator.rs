use crate::expr::{
    eval_bool, parse_yaml_spec, render_json_templates_with_budget,
    render_nonempty_templates_with_budget, render_template, render_template_with_budget,
    validate_expr, validate_json_templates, validate_kind_and_slug, validate_opt_expr,
    validate_opt_template, validate_template, validate_templates, DslError, DslResult, EvalBudget,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn default_mode() -> String { "one".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorRuleSpec {
    pub api_version: String,
    pub kind: String,
    pub metadata: CoordinatorMetadata,
    pub spec: CoordinatorBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorMetadata {
    pub slug: String,
    pub name: String,
    #[serde(default)] pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorBody {
    #[serde(default)] pub on: Vec<String>,
    pub when: String,
    #[serde(default)] pub stop_after_match: bool,
    #[serde(default)] pub targets: Option<CoordinatorTargets>,
    #[serde(default)] pub message: Option<CoordinatorMessageTemplate>,
    #[serde(default)] pub actions: Vec<CoordinatorRuleAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorTargets {
    #[serde(default = "default_mode")] pub mode: String,
    #[serde(default)] pub session_keys: Vec<String>,
    #[serde(default)] pub session_where: Option<String>,
    #[serde(default)] pub wake: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorMessageTemplate {
    pub title: String,
    pub body: String,
    #[serde(default)] pub new_thread: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorRuleAction {
    #[serde(rename = "type")] pub action_type: String,
    #[serde(default)] pub worker_name: Option<String>,
    #[serde(default)] pub harness: Option<String>,
    #[serde(default)] pub title: Option<String>,
    #[serde(default, alias = "message")] pub body: Option<String>,
    #[serde(default)] pub prompt: Option<String>,
    #[serde(default)] pub cwd: Option<String>,
    #[serde(default)] pub skills: Vec<String>,
    #[serde(default)] pub skills_dir: Option<String>,
    #[serde(default)] pub skills_dirs: Vec<String>,
    #[serde(default)] pub skills_repo: Option<String>,
    #[serde(default)] pub skills_repo_ref: Option<String>,
    #[serde(default)] pub skills_repo_subdir: Option<String>,
    #[serde(default)] pub approval_required: Option<bool>,
    #[serde(default)] pub destinations: Vec<String>,
    #[serde(default)] pub max_cost_usd: Option<f64>,
    #[serde(default)] pub params: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedCoordinatorMessage {
    pub title: String,
    pub body: String,
    pub new_thread: bool,
}

fn render_opt_tpl(tpl: &Option<String>, ctx: &Value, budget: &mut EvalBudget) -> DslResult<Option<String>> {
    tpl.as_deref().map(|s| render_template_with_budget(s, ctx, budget)).transpose()
}

fn reject_template_expr(field: &str, raw: &str) -> DslResult<()> {
    if raw.contains("{{") || raw.contains("}}") {
        return Err(DslError::Validation(format!(
            "action `{}` cannot contain template expressions",
            field
        )));
    }
    Ok(())
}

fn reject_opt_template_expr(field: &str, raw: &Option<String>) -> DslResult<()> {
    if let Some(v) = raw {
        reject_template_expr(field, v)?;
    }
    Ok(())
}

impl CoordinatorRuleSpec {
    pub fn from_yaml(yaml: &str) -> DslResult<Self> {
        let spec: Self = parse_yaml_spec(yaml)?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> DslResult<()> {
        validate_kind_and_slug(&self.kind, "CoordinatorRule", &self.metadata.slug)?;
        validate_expr(&self.spec.when)?;
        let has_route = self.spec.targets.is_some() || self.spec.message.is_some();
        if !has_route && self.spec.actions.is_empty() {
            return Err(DslError::Validation(
                "coordinator rule must define `targets` + `message`, `actions`, or both".into(),
            ));
        }
        if has_route {
            let targets = self.spec.targets.as_ref().ok_or_else(|| {
                DslError::Validation("`targets` is required when `message` is set".into())
            })?;
            let message = self.spec.message.as_ref().ok_or_else(|| {
                DslError::Validation("`message` is required when `targets` is set".into())
            })?;
            if !matches!(targets.mode.as_str(), "one" | "all") {
                return Err(DslError::Validation(format!(
                    "unsupported targets.mode `{}` (expected `one` or `all`)",
                    targets.mode
                )));
            }
            if targets.session_keys.len() > 64 {
                return Err(DslError::Validation("targets.sessionKeys cannot exceed 64 entries".into()));
            }
            if targets.session_keys.iter().any(|k| k.trim().is_empty()) {
                return Err(DslError::Validation("targets.sessionKeys cannot contain empty entries".into()));
            }
            if targets.session_keys.is_empty() && targets.session_where.is_none() {
                return Err(DslError::Validation(
                    "targets must specify `sessionKeys`, `sessionWhere`, or both".into(),
                ));
            }
            validate_opt_expr(&targets.session_where)?;
            validate_template(&message.title)?;
            validate_template(&message.body)?;
        }
        if self.spec.actions.len() > 16 {
            return Err(DslError::Validation("coordinator rule cannot exceed 16 actions".into()));
        }
        for action in &self.spec.actions {
            let at = action.action_type.trim();
            if !matches!(at, "spawn_worker" | "create_worker" | "spawn_agent" | "notify") {
                return Err(DslError::Validation(format!(
                    "unsupported coordinator action type `{}` (expected `spawn_worker`, `create_worker`, `spawn_agent`, or `notify`)",
                    action.action_type
                )));
            }
            if let Some(cost) = action.max_cost_usd {
                if !cost.is_finite() || cost <= 0.0 || cost > 10_000.0 {
                    return Err(DslError::Validation("action `maxCostUsd` must be finite and in (0, 10000]".into()));
                }
            }
            validate_opt_template(&action.worker_name)?;
            reject_opt_template_expr("harness", &action.harness)?;
            validate_opt_template(&action.title)?;
            validate_opt_template(&action.body)?;
            validate_opt_template(&action.prompt)?;
            reject_opt_template_expr("cwd", &action.cwd)?;
            if action.skills.len() > 32 {
                return Err(DslError::Validation("action `skills` cannot exceed 32 entries".into()));
            }
            if action.skills_dirs.len() > 8 {
                return Err(DslError::Validation("action `skillsDirs` cannot exceed 8 entries".into()));
            }
            if action.destinations.len() > 16 {
                return Err(DslError::Validation("action `destinations` cannot exceed 16 entries".into()));
            }
            if action.params.len() > 32 {
                return Err(DslError::Validation("action `params` cannot exceed 32 entries".into()));
            }
            for s in &action.skills {
                reject_template_expr("skills", s)?;
                if s.trim().is_empty() || s.len() > 64 || s.contains("..") || s.contains('/') || s.contains('\\') || s.chars().any(char::is_control) {
                    return Err(DslError::Validation(format!("invalid action skill name `{}`", s)));
                }
            }
            if let Some(ref c) = action.cwd {
                if c.contains('\0') || c.chars().any(char::is_control) || c.split(['/', '\\']).any(|s| s == "..") {
                    return Err(DslError::Validation("invalid action `cwd` path".into()));
                }
            }
            for d in action.skills_dir.iter().chain(action.skills_dirs.iter()) {
                reject_template_expr("skillsDirs", d)?;
                if d.contains('\0') || d.chars().any(char::is_control) || d.split(['/', '\\']).any(|s| s == "..") {
                    return Err(DslError::Validation("invalid action `skillsDir` path".into()));
                }
            }
            reject_opt_template_expr("skillsRepo", &action.skills_repo)?;
            if let Some(ref repo) = action.skills_repo {
                if repo.trim().starts_with('-') || repo.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(DslError::Validation("invalid action `skillsRepo` URL".into()));
                }
            }
            reject_opt_template_expr("skillsRepoRef", &action.skills_repo_ref)?;
            if let Some(ref r) = action.skills_repo_ref {
                let tr = r.trim();
                if tr.starts_with('-') || tr.contains("..") || tr.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(DslError::Validation("invalid action `skillsRepoRef`".into()));
                }
            }
            reject_opt_template_expr("skillsRepoSubdir", &action.skills_repo_subdir)?;
            if let Some(ref sub) = action.skills_repo_subdir {
                if sub.starts_with('/') || sub.contains('\0') || sub.chars().any(char::is_control) || sub.split(['/', '\\']).any(|s| s == ".." || s == ".") {
                    return Err(DslError::Validation("invalid action `skillsRepoSubdir`".into()));
                }
            }
            validate_templates(&action.destinations)?;
            for v in action.params.values() {
                validate_json_templates(v)?;
            }
        }
        Ok(())
    }

    pub fn matches_event(&self, source_kind: &str, event_ctx: &Value) -> DslResult<bool> {
        if !self.spec.on.is_empty() && !self.spec.on.iter().any(|s| s == source_kind) {
            return Ok(false);
        }
        if self.spec.on.is_empty() && source_kind == "thread" {
            return Ok(false);
        }
        eval_bool(&self.spec.when, event_ctx)
    }

    pub fn matches_session(&self, session_key: &str, session_ctx: &Value) -> DslResult<bool> {
        let Some(targets) = &self.spec.targets else {
            return Ok(false);
        };
        if !targets.session_keys.is_empty()
            && !targets.session_keys.iter().any(|k| k == session_key)
        {
            return Ok(false);
        }
        match &targets.session_where {
            Some(expr) => eval_bool(expr, session_ctx),
            None => Ok(true),
        }
    }

    pub fn render_message(&self, ctx: &Value) -> DslResult<RenderedCoordinatorMessage> {
        let message = self.spec.message.as_ref().ok_or_else(|| {
            DslError::Validation("coordinator rule has no `message` template".into())
        })?;
        Ok(RenderedCoordinatorMessage {
            title: render_template(&message.title, ctx)?,
            body: render_template(&message.body, ctx)?,
            new_thread: message.new_thread,
        })
    }

    pub fn render_actions(&self, ctx: &Value) -> DslResult<Vec<CoordinatorRuleAction>> {
        let mut out = Vec::with_capacity(self.spec.actions.len());
        let mut budget = EvalBudget::new();
        for a in &self.spec.actions {
            let mut rendered_params = Map::with_capacity(a.params.len());
            for (k, v) in &a.params {
                rendered_params.insert(k.clone(), render_json_templates_with_budget(v, ctx, &mut budget)?);
            }
            out.push(CoordinatorRuleAction {
                action_type: a.action_type.trim().to_string(),
                worker_name: render_opt_tpl(&a.worker_name, ctx, &mut budget)?,
                harness: a.harness.clone(),
                title: render_opt_tpl(&a.title, ctx, &mut budget)?,
                body: render_opt_tpl(&a.body, ctx, &mut budget)?,
                prompt: render_opt_tpl(&a.prompt, ctx, &mut budget)?,
                cwd: a.cwd.clone(),
                skills: a.skills.clone(),
                skills_dir: a.skills_dir.clone(),
                skills_dirs: a.skills_dirs.clone(),
                skills_repo: a.skills_repo.clone(),
                skills_repo_ref: a.skills_repo_ref.clone(),
                skills_repo_subdir: a.skills_repo_subdir.clone(),
                approval_required: a.approval_required,
                destinations: render_nonempty_templates_with_budget(&a.destinations, ctx, &mut budget)?,
                max_cost_usd: a.max_cost_usd,
                params: rendered_params,
            });
        }
        Ok(out)
    }
}
