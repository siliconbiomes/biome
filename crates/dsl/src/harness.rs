use crate::expr::{
    eval_bool, eval_expr, parse_yaml_spec, render_template, validate_expr, validate_kind_and_slug,
    validate_opt_expr, validate_template, validate_templates, DslError, DslResult,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

fn default_format() -> String { "jsonl".to_string() }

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
    pub struct HarnessSpec {
        pub api_version: String,
        pub kind: String,
        pub metadata: HarnessMetadata,
        pub spec: HarnessSpecBody,
    }
    pub struct HarnessMetadata {
        pub slug: String,
        pub name: String,
        #[serde(default)] pub description: Option<String>,
    }
    pub struct HarnessSpecBody {
        #[serde(default)] pub detect: HarnessDetectConfig,
        pub transcripts: HarnessTranscriptsConfig,
        pub turns: HarnessTurnsConfig,
        #[serde(default)] pub spawn: Option<HarnessSpawnConfig>,
        #[serde(default)] pub resume: Option<HarnessSpawnConfig>,
        #[serde(default)] pub complete: Option<HarnessCompleteConfig>,
    }
    pub struct HarnessSpawnConfig {
        pub command: String,
        #[serde(default)] pub args: Vec<String>,
    }
    pub struct HarnessCompleteConfig {
        pub command: String,
        #[serde(default)] pub args: Vec<String>,
        #[serde(default)] pub output_file_args: Vec<String>,
        #[serde(default)] pub model_args: Vec<String>,
        #[serde(default)] pub effort_args: Vec<String>,
        #[serde(default)] pub tail_args: Vec<String>,
        #[serde(default)] pub stdin: Option<String>,
    }
    #[derive(Default)] #[serde(default)]
    pub struct HarnessDetectConfig {
        pub processes: Vec<String>,
        pub paths: Vec<String>,
    }
    pub struct HarnessTranscriptsConfig {
        #[serde(default = "default_format")] pub format: String,
        pub glob: String,
        #[serde(default)] pub items_expr: Option<String>,
        pub session_key: String,
        #[serde(default)] pub agent_name: Option<String>,
        #[serde(default)] pub cwd: Option<String>,
        #[serde(default)] pub model: Option<String>,
    }
    pub struct HarnessTurnsConfig {
        #[serde(default)] pub user_when: Option<String>,
        #[serde(default)] pub user_prompt: Option<String>,
        pub assistant_when: String,
        pub assistant_response: String,
        #[serde(default)] pub turn_number: Option<String>,
        #[serde(default)] pub role: Option<String>,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedHarnessTurn {
    pub turn_number: i32,
    pub role: String,
    pub prompt: Option<String>,
    pub response: String,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub entry: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedTranscript {
    pub harness_slug: String,
    pub harness_name: String,
    pub session_key: String,
    pub agent_name: String,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub turns: Vec<ExtractedHarnessTurn>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderedCompleteCommand {
    pub command: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub uses_output_file: bool,
}

fn validate_plain_command(cmd: &str, field: &str) -> DslResult<()> {
    let lower = cmd.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .or_else(|| lower.strip_suffix(".com"))
        .unwrap_or(&lower);
    let banned_prefix = [
        "python", "pypy", "perl", "ruby", "php", "node", "bash", "zsh", "fish", "awk", "gawk", "mawk", "nawk", "lua",
    ]
    .iter()
    .any(|p| stem == *p || stem.strip_prefix(p).is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'.')));
    if cmd.is_empty()
        || cmd.len() > 64
        || cmd != cmd.trim()
        || !cmd.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        || !cmd.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || banned_prefix
        || matches!(
            stem,
            "sh" | "dash" | "ksh" | "mksh" | "ash" | "csh" | "tcsh" | "rbash" | "nu" | "nushell"
                | "xonsh" | "elvish" | "cmd" | "powershell" | "pwsh" | "wsl" | "env" | "sudo"
                | "doas" | "pkexec" | "xargs" | "parallel" | "busybox" | "deno" | "bun" | "npx"
                | "npm" | "pnpm" | "yarn" | "uv" | "uvx" | "cargo" | "go" | "java" | "javac"
                | "osascript" | "cscript" | "wscript" | "mshta" | "rundll32" | "regsvr32"
                | "ssh" | "scp" | "sftp" | "ftp" | "telnet" | "nc" | "ncat" | "netcat" | "socat"
                | "openssl" | "find" | "git" | "make" | "nohup" | "timeout" | "nice" | "ionice"
                | "taskset" | "setsid" | "stdbuf" | "flock" | "time" | "watch" | "unshare"
                | "nsenter" | "chroot" | "strace" | "gdb" | "curl" | "wget" | "rsync" | "tar"
                | "zip" | "unzip" | "gzip" | "bzip2" | "xz" | "dd" | "rm" | "cp" | "mv" | "ln"
                | "chmod" | "chown" | "cat" | "head" | "tail" | "tee" | "sed" | "vim" | "vi"
                | "nano" | "emacs" | "ed" | "sqlite3" | "psql" | "mysql" | "docker" | "podman"
                | "systemd-run" | "systemctl" | "service" | "crontab" | "at" | "batch"
                | "mount" | "umount" | "kill" | "pkill" | "killall" | "script" | "screen"
                | "tmux" | "expect" | "tclsh" | "wish" | "rscript" | "julia" | "elixir" | "erl"
                | "escript" | "ghc" | "runhaskell" | "ocaml" | "open" | "arch"
        )
    {
        return Err(DslError::Validation(format!(
            "harness {} `{}` must be a plain non-shell executable name",
            field, cmd
        )));
    }
    Ok(())
}

fn validate_safe_transcript_glob(glob: &str) -> DslResult<()> {
    let trimmed = glob.trim();
    if trimmed.is_empty()
        || trimmed != glob
        || trimmed.contains('\0')
        || !trimmed.starts_with("~/")
        || trimmed.chars().any(|c| matches!(c, '[' | ']' | '{' | '}'))
        || trimmed.split(['/', '\\']).any(|seg| seg == ".." || seg == ".")
    {
        return Err(DslError::Validation("transcripts.glob must start with `~/` without `..`, `.`, or bracket wildcards".into()));
    }
    let segs: Vec<&str> = trimmed.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 || segs[0] != "~" {
        return Err(DslError::Validation("transcripts.glob must specify a subdirectory under `~/`".into()));
    }
    let root_seg = segs[1];
    if root_seg.contains('*') || root_seg.contains('?') {
        return Err(DslError::Validation("transcripts.glob cannot use a wildcard as the top-level directory".into()));
    }
    for seg in &segs[1..] {
        let lower_seg = seg.to_ascii_lowercase();
        if (seg.starts_with('.') && (seg.contains('*') || seg.contains('?')))
            || matches!(
                lower_seg.as_str(),
                ".ssh" | ".aws" | ".gnupg" | ".kube" | ".docker" | ".config" | ".netrc"
                    | ".git-credentials" | ".biome" | ".azure" | ".gcloud" | ".npmrc"
                    | ".pypirc" | ".pgpass" | ".my.cnf" | ".env" | "etc" | "proc" | "sys"
                    | "dev" | "private" | "root" | "secrets"
            )
        {
            return Err(DslError::Validation(format!("transcripts.glob cannot scan sensitive directory `{}`", seg)));
        }
    }
    Ok(())
}

fn normalize_nonempty_opt<'a>(raw: Option<&'a str>) -> Option<&'a str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn validate_cli_value_arg(val: &str, field: &str, allow_path_sep: bool) -> DslResult<()> {
    if val.len() > 512
        || val.starts_with('-')
        || val.chars().any(|c| c.is_control())
        || val.split(['/', '\\']).any(|seg| seg == "..")
    {
        return Err(DslError::Validation(format!("invalid `{}` value for harness command", field)));
    }
    if !allow_path_sep && (val.contains('/') || val.contains('\\') || val.contains('~') || val.chars().any(char::is_whitespace)) {
        return Err(DslError::Validation(format!("invalid `{}` value for harness command", field)));
    }
    Ok(())
}

fn validate_model_arg(val: &str, field: &str) -> DslResult<()> {
    validate_cli_value_arg(val, field, true)?;
    if val.contains('\\')
        || val.contains('~')
        || val.contains("//")
        || val.contains("::")
        || val.chars().any(char::is_whitespace)
        || val.split('/').any(|s| s.is_empty() || s == ".")
    {
        return Err(DslError::Validation(format!("invalid `{}` value for harness command", field)));
    }
    Ok(())
}

impl HarnessSpec {
    pub fn from_yaml(yaml: &str) -> DslResult<Self> {
        let spec: Self = parse_yaml_spec(yaml)?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> DslResult<()> {
        if self.api_version != "biomes.dev/v1" {
            return Err(DslError::Validation(format!(
                "unsupported apiVersion `{}`; expected `biomes.dev/v1`",
                self.api_version
            )));
        }
        validate_kind_and_slug(&self.kind, "Harness", &self.metadata.slug)?;
        if self.metadata.name.trim().is_empty() {
            return Err(DslError::Validation("harness metadata.name must not be empty".into()));
        }
        let (t, u) = (&self.spec.transcripts, &self.spec.turns);
        if !matches!(t.format.as_str(), "jsonl" | "json") {
            return Err(DslError::Validation(format!(
                "unsupported transcripts.format `{}`; expected `jsonl` or `json`",
                t.format
            )));
        }
        validate_safe_transcript_glob(&t.glob)?;
        for expr in [&t.session_key, &u.assistant_when, &u.assistant_response] {
            validate_expr(expr)?;
        }
        for expr in [&t.items_expr, &t.agent_name, &t.cwd, &t.model, &u.user_when, &u.user_prompt, &u.turn_number, &u.role] {
            validate_opt_expr(expr)?;
        }
        if let Some(spawn) = &self.spec.spawn {
            validate_plain_command(&spawn.command, "spec.spawn.command")?;
            if spawn.args.len() > 64 {
                return Err(DslError::Validation("harness spec.spawn.args cannot exceed 64 entries".into()));
            }
            validate_templates(&spawn.args)?;
        }
        if let Some(resume) = &self.spec.resume {
            validate_plain_command(&resume.command, "spec.resume.command")?;
            if resume.args.len() > 64 {
                return Err(DslError::Validation("harness spec.resume.args cannot exceed 64 entries".into()));
            }
            validate_templates(&resume.args)?;
        }
        if let Some(complete) = &self.spec.complete {
            validate_plain_command(&complete.command, "spec.complete.command")?;
            let total_args = complete.args.len()
                + complete.output_file_args.len()
                + complete.model_args.len()
                + complete.effort_args.len()
                + complete.tail_args.len();
            if total_args > 64 {
                return Err(DslError::Validation("harness spec.complete args cannot exceed 64 entries".into()));
            }
            validate_templates(&complete.args)?;
            validate_templates(&complete.output_file_args)?;
            validate_templates(&complete.model_args)?;
            validate_templates(&complete.effort_args)?;
            validate_templates(&complete.tail_args)?;
            if let Some(stdin_tpl) = &complete.stdin {
                validate_template(stdin_tpl)?;
            }
        }
        Ok(())
    }

    pub fn render_complete_command(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        model: Option<&str>,
        model_base: Option<&str>,
        effort: Option<&str>,
        output_file: Option<&str>,
    ) -> DslResult<Option<RenderedCompleteCommand>> {
        let Some(complete) = &self.spec.complete else { return Ok(None) };
        validate_plain_command(&complete.command, "spec.complete.command")?;
        let model = normalize_nonempty_opt(model);
        let model_base = normalize_nonempty_opt(model_base);
        let effort = normalize_nonempty_opt(effort);
        let output_file = normalize_nonempty_opt(output_file);
        if let Some(m) = model {
            validate_model_arg(m, "model")?;
        }
        if let Some(mb) = model_base {
            validate_model_arg(mb, "model_base")?;
        }
        if let Some(ef) = effort {
            if !matches!(ef.to_ascii_lowercase().as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                return Err(DslError::Validation(format!("invalid effort `{}` for harness complete", ef)));
            }
        }
        if let Some(of) = output_file {
            validate_cli_value_arg(of, "output_file", true)?;
        }
        let combined_prompt = format!("System instructions:\n{}\n\nRequest:\n{}", system_prompt, user_prompt);
        let ctx = serde_json::json!({
            "system_prompt": system_prompt,
            "user_prompt": user_prompt,
            "combined_prompt": combined_prompt,
            "prompt": combined_prompt,
            "model": model.unwrap_or(""),
            "model_base": model_base.or(model).unwrap_or(""),
            "effort": effort.unwrap_or(""),
            "output_file": output_file.unwrap_or(""),
            "harness": { "slug": self.metadata.slug, "name": self.metadata.name }
        });
        let mut args = Vec::new();
        for a in &complete.args {
            args.push(render_template(a, &ctx)?);
        }
        if output_file.is_some() {
            for a in &complete.output_file_args {
                args.push(render_template(a, &ctx)?);
            }
        }
        if model.is_some() {
            for a in &complete.model_args {
                args.push(render_template(a, &ctx)?);
            }
        }
        if effort.is_some() {
            for a in &complete.effort_args {
                args.push(render_template(a, &ctx)?);
            }
        }
        for a in &complete.tail_args {
            args.push(render_template(a, &ctx)?);
        }
        if args.iter().any(|a| a.contains('\0')) {
            return Err(DslError::Validation("complete arguments cannot contain NUL bytes".into()));
        }
        let stdin = match &complete.stdin {
            Some(tpl) => Some(render_template(tpl, &ctx)?),
            None => None,
        };
        Ok(Some(RenderedCompleteCommand {
            command: complete.command.clone(),
            args,
            stdin,
            uses_output_file: output_file.is_some() && !complete.output_file_args.is_empty(),
        }))
    }

    pub fn render_spawn_command(
        &self,
        prompt: &str,
        title: &str,
        cwd: Option<&str>,
    ) -> DslResult<Option<(String, Vec<String>)>> {
        let Some(spawn) = &self.spec.spawn else { return Ok(None) };
        validate_plain_command(&spawn.command, "spec.spawn.command")?;
        let cwd = normalize_nonempty_opt(cwd);
        if let Some(dir) = cwd {
            validate_cli_value_arg(dir, "cwd", true)?;
        }
        let ctx = serde_json::json!({
            "prompt": prompt,
            "title": title,
            "cwd": cwd.unwrap_or(""),
            "harness": { "slug": self.metadata.slug, "name": self.metadata.name }
        });
        let args: Vec<String> = spawn.args.iter().map(|a| render_template(a, &ctx)).collect::<DslResult<_>>()?;
        if args.iter().any(|a| a.contains('\0')) {
            return Err(DslError::Validation("spawn arguments cannot contain NUL bytes".into()));
        }
        Ok(Some((spawn.command.clone(), args)))
    }

    pub fn render_resume_command(
        &self,
        session_key: &str,
        prompt: &str,
        title: &str,
        model: Option<&str>,
        model_base: Option<&str>,
        effort: Option<&str>,
        cwd: Option<&str>,
    ) -> DslResult<Option<(String, Vec<String>)>> {
        let Some(resume) = &self.spec.resume else { return Ok(None) };
        validate_plain_command(&resume.command, "spec.resume.command")?;
        let key = session_key.trim();
        if key.is_empty()
            || key.len() > 256
            || validate_cli_value_arg(key, "session_key", false).is_err()
        {
            return Err(DslError::Validation(format!(
                "invalid session_key `{}` for harness resume",
                session_key
            )));
        }
        let model = normalize_nonempty_opt(model);
        let model_base = normalize_nonempty_opt(model_base);
        let effort = normalize_nonempty_opt(effort);
        let cwd = normalize_nonempty_opt(cwd);
        if let Some(m) = model {
            validate_model_arg(m, "model")?;
        }
        if let Some(mb) = model_base {
            validate_model_arg(mb, "model_base")?;
        }
        if let Some(ef) = effort {
            if !matches!(ef.to_ascii_lowercase().as_str(), "low" | "medium" | "high" | "xhigh" | "max") {
                return Err(DslError::Validation(format!("invalid effort `{}` for harness resume", ef)));
            }
        }
        if let Some(dir) = cwd {
            validate_cli_value_arg(dir, "cwd", true)?;
        }
        let ctx = serde_json::json!({
            "session_key": key,
            "prompt": prompt,
            "title": title,
            "model": model.unwrap_or(""),
            "model_base": model_base.or(model).unwrap_or(""),
            "effort": effort.unwrap_or(""),
            "cwd": cwd.unwrap_or(""),
            "harness": { "slug": self.metadata.slug, "name": self.metadata.name }
        });
        let args: Vec<String> = resume.args.iter().map(|a| render_template(a, &ctx)).collect::<DslResult<_>>()?;
        if args.iter().any(|a| a.contains('\0')) {
            return Err(DslError::Validation("resume arguments cannot contain NUL bytes".into()));
        }
        Ok(Some((resume.command.clone(), args)))
    }

    pub fn extract_turns(&self, file_path: &Path, raw_content: &str) -> DslResult<ExtractedTranscript> {
        let file_ctx = build_file_context(file_path);
        let entries = parse_transcript_entries(
            &self.spec.transcripts.format,
            self.spec.transcripts.items_expr.as_deref(),
            raw_content,
            &file_ctx,
        )?;
        let (mut session_key, mut latest_model, mut latest_cwd, mut last_user_prompt) = (None, None, None, None);
        let (mut turns, mut turn_counter) = (Vec::new(), 0i32);
        let harness_ctx = serde_json::json!({ "slug": self.metadata.slug, "name": self.metadata.name });

        for (idx, entry) in entries.into_iter().enumerate() {
            let ctx = serde_json::json!({
                "entry": entry, "file": file_ctx, "harness": harness_ctx,
                "entry_index": (idx + 1) as i64, "turn_index": (turn_counter + 1) as i64,
                "last_user_prompt": last_user_prompt,
            });
            if session_key.is_none() {
                session_key = eval_nonempty_text(&self.spec.transcripts.session_key, &ctx);
            }
            if let Some(s) = eval_opt_text(&self.spec.transcripts.cwd, &ctx) { latest_cwd = Some(s); }
            if let Some(s) = eval_opt_text(&self.spec.transcripts.model, &ctx) { latest_model = Some(s); }

            if self.spec.turns.user_when.as_deref().is_some_and(|w| eval_bool(w, &ctx).unwrap_or(false)) {
                if let Some(text) = eval_opt_text(&self.spec.turns.user_prompt, &ctx)
                    .map(|s| clean_prompt_text(&s))
                    .filter(|s| !s.is_empty())
                {
                    last_user_prompt = Some(text);
                }
            }

            if eval_bool(&self.spec.turns.assistant_when, &ctx).unwrap_or(false) {
                let Some(response_text) = eval_nonempty_text(&self.spec.turns.assistant_response, &ctx) else {
                    continue;
                };
                turn_counter += 1;
                let turn_ctx = serde_json::json!({
                    "entry": ctx["entry"], "file": file_ctx, "harness": harness_ctx,
                    "entry_index": (idx + 1) as i64, "turn_index": turn_counter as i64,
                    "last_user_prompt": last_user_prompt, "model": latest_model, "cwd": latest_cwd,
                });
                let turn_number = self.spec.turns.turn_number.as_deref()
                    .and_then(|e| parse_positive_turn(e, &turn_ctx))
                    .unwrap_or(turn_counter);
                let role = eval_opt_text(&self.spec.turns.role, &turn_ctx)
                    .unwrap_or_else(|| "assistant".to_string());
                let prompt = match (&self.spec.turns.user_prompt, &self.spec.turns.user_when) {
                    (Some(pe), None) => eval_nonempty_text(pe, &turn_ctx)
                        .map(|s| clean_prompt_text(&s))
                        .filter(|s| !s.is_empty()),
                    _ => last_user_prompt.clone(),
                };
                turns.push(ExtractedHarnessTurn {
                    turn_number, role, prompt, response: response_text,
                    model: latest_model.clone(), cwd: latest_cwd.clone(), entry: ctx["entry"].clone(),
                });
            }
        }

        let final_ctx = serde_json::json!({
            "entry": Value::Null, "file": file_ctx, "harness": harness_ctx,
            "model": latest_model, "cwd": latest_cwd,
        });
        let resolved_session_key = session_key
            .or_else(|| eval_nonempty_text(&self.spec.transcripts.session_key, &final_ctx))
            .unwrap_or_else(|| {
                file_path.file_stem().and_then(|s| s.to_str()).unwrap_or(&self.metadata.slug).to_string()
            });
        let resolved_agent_name = eval_opt_text(&self.spec.transcripts.agent_name, &final_ctx)
            .unwrap_or_else(|| default_agent_name(&self.metadata.slug, latest_model.as_deref()));

        Ok(ExtractedTranscript {
            harness_slug: self.metadata.slug.clone(),
            harness_name: self.metadata.name.clone(),
            session_key: resolved_session_key,
            agent_name: resolved_agent_name,
            model: latest_model,
            cwd: latest_cwd,
            turns,
        })
    }
}

fn eval_nonempty_text(expr: &str, ctx: &Value) -> Option<String> {
    eval_expr(expr, ctx).ok().map(|v| extract_text_from_value(&v)).filter(|s| !s.is_empty())
}

fn eval_opt_text(expr: &Option<String>, ctx: &Value) -> Option<String> {
    expr.as_deref().and_then(|e| eval_nonempty_text(e, ctx))
}

fn parse_positive_turn(expr: &str, ctx: &Value) -> Option<i32> {
    match eval_expr(expr, ctx).ok()? {
        Value::Number(n) => n.as_i64().filter(|&v| v > 0).and_then(|v| i32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<i32>().ok().filter(|&v| v > 0),
        _ => None,
    }
}

fn default_agent_name(slug: &str, model: Option<&str>) -> String {
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("{} ({})", slug, m),
        None => slug.to_string(),
    }
}

fn build_file_context(path: &Path) -> Value {
    let mut ancestors = Vec::new();
    let mut cur = path.parent();
    while let Some(p) = cur {
        if let Some(seg) = p.file_name().and_then(|s| s.to_str()) {
            ancestors.push(Value::String(seg.to_string()));
        }
        cur = p.parent();
    }
    serde_json::json!({
        "path": path.to_string_lossy().to_string(),
        "name": path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
        "stem": path.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
        "parent_name": ancestors.first().and_then(|v| v.as_str()).unwrap_or(""),
        "ancestors": ancestors,
    })
}

fn parse_transcript_entries(
    format: &str,
    items_expr: Option<&str>,
    raw_content: &str,
    file_ctx: &Value,
) -> DslResult<Vec<Value>> {
    if format == "jsonl" {
        return Ok(raw_content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect());
    }
    let trimmed = raw_content.trim();
    if trimmed.is_empty() { return Ok(Vec::new()); }
    let payload: Value = serde_json::from_str(trimmed)
        .map_err(|e| DslError::Eval(format!("invalid JSON: {}", e)))?;
    let val = match items_expr {
        Some(expr) => eval_expr(expr, &serde_json::json!({ "payload": payload, "file": file_ctx }))?,
        None => payload,
    };
    Ok(match val {
        Value::Array(arr) => arr,
        Value::Null => Vec::new(),
        other => vec![other],
    })
}

fn extract_text_from_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.trim()).filter(|t| !t.is_empty()).map(str::to_string),
                Value::Object(map) => {
                    if matches!(
                        map.get("type").and_then(|k| k.as_str()),
                        Some("tool_use" | "tool_result" | "tool_call" | "toolCall" | "thinking")
                    ) {
                        return None;
                    }
                    map.get("text")
                        .or_else(|| map.get("content"))
                        .and_then(|x| x.as_str())
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => map
            .get("text")
            .or_else(|| map.get("content"))
            .or_else(|| map.get("message"))
            .map(extract_text_from_value)
            .unwrap_or_default(),
    }
}

fn clean_prompt_text(raw: &str) -> String {
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim().to_string();
        }
    }
    raw.trim().to_string()
}
