use chrono::Utc;
use pest::iterators::{Pair, Pairs};
use pest::Parser;
use pest_derive::Parser;
use regex::RegexBuilder;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::collections::HashMap;
use thiserror::Error;

const MAX_DSL_INPUT_BYTES: usize = 32_768;
const MAX_DSL_DEPTH: usize = 48;
const MAX_DSL_OUTPUT_BYTES: usize = 262_144;
const MAX_REGEX_BYTES: usize = 262_144;

#[derive(Parser)]
#[grammar = "grammar.pest"]
pub struct BiomeDslParser;

#[derive(Debug, Error)]
pub enum DslError {
    #[error("parse error: {0}")] Parse(String),
    #[error("evaluation error: {0}")] Eval(String),
    #[error("yaml error: {0}")] Yaml(String),
    #[error("validation error: {0}")] Validation(String),
}

pub type DslResult<T> = Result<T, DslError>;

pub(crate) fn default_true() -> bool { true }
pub(crate) fn default_post() -> String { "POST".to_string() }

struct YamlLimitState {
    nodes: std::cell::Cell<usize>,
    bytes: std::cell::Cell<usize>,
    max_nodes: usize,
    max_bytes: usize,
}

impl YamlLimitState {
    fn charge<E: serde::de::Error>(&self, add_bytes: usize) -> Result<(), E> {
        let n = self.nodes.get().saturating_add(1);
        let b = self.bytes.get().saturating_add(add_bytes);
        if n > self.max_nodes || b > self.max_bytes {
            return Err(E::custom("YAML spec exceeds maximum expanded size or node count"));
        }
        self.nodes.set(n);
        self.bytes.set(b);
        Ok(())
    }
}

struct BoundedDe<'a, D> {
    inner: D,
    state: &'a YamlLimitState,
}

struct BoundedSeed<'a, T> {
    inner: T,
    state: &'a YamlLimitState,
}

struct BoundedVisitor<'a, V> {
    inner: V,
    state: &'a YamlLimitState,
}

struct BoundedSeq<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

struct BoundedMap<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

struct BoundedEnum<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

struct BoundedVariant<'a, A> {
    inner: A,
    state: &'a YamlLimitState,
}

impl<'de, 'a, T: serde::de::DeserializeSeed<'de>> serde::de::DeserializeSeed<'de> for BoundedSeed<'a, T> {
    type Value = T::Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.inner.deserialize(BoundedDe { inner: deserializer, state: self.state })
    }
}

impl<'de, 'a, A: serde::de::SeqAccess<'de>> serde::de::SeqAccess<'de> for BoundedSeq<'a, A> {
    type Error = A::Error;
    fn next_element_seed<T: serde::de::DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
        self.inner.next_element_seed(BoundedSeed { inner: seed, state: self.state })
    }
}

impl<'de, 'a, A: serde::de::MapAccess<'de>> serde::de::MapAccess<'de> for BoundedMap<'a, A> {
    type Error = A::Error;
    fn next_key_seed<K: serde::de::DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error> {
        self.inner.next_key_seed(BoundedSeed { inner: seed, state: self.state })
    }
    fn next_value_seed<V: serde::de::DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Self::Error> {
        self.inner.next_value_seed(BoundedSeed { inner: seed, state: self.state })
    }
}

impl<'de, 'a, A: serde::de::EnumAccess<'de>> serde::de::EnumAccess<'de> for BoundedEnum<'a, A> {
    type Error = A::Error;
    type Variant = BoundedVariant<'a, A::Variant>;
    fn variant_seed<V: serde::de::DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (v, va) = self.inner.variant_seed(BoundedSeed { inner: seed, state: self.state })?;
        Ok((v, BoundedVariant { inner: va, state: self.state }))
    }
}

impl<'de, 'a, A: serde::de::VariantAccess<'de>> serde::de::VariantAccess<'de> for BoundedVariant<'a, A> {
    type Error = A::Error;
    fn unit_variant(self) -> Result<(), Self::Error> { self.inner.unit_variant() }
    fn newtype_variant_seed<T: serde::de::DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Self::Error> {
        self.inner.newtype_variant_seed(BoundedSeed { inner: seed, state: self.state })
    }
    fn tuple_variant<V: serde::de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.tuple_variant(len, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn struct_variant<V: serde::de::Visitor<'de>>(self, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.struct_variant(fields, BoundedVisitor { inner: visitor, state: self.state })
    }
}

impl<'de, 'a, V: serde::de::Visitor<'de>> serde::de::Visitor<'de> for BoundedVisitor<'a, V> {
    type Value = V::Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { self.inner.expecting(f) }
    fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_bool(v) }
    fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_i64(v) }
    fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_u64(v) }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> { self.state.charge(8)?; self.inner.visit_f64(v) }
    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_str(v) }
    fn visit_borrowed_str<E: serde::de::Error>(self, v: &'de str) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_borrowed_str(v) }
    fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_string(v) }
    fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_bytes(v) }
    fn visit_borrowed_bytes<E: serde::de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_borrowed_bytes(v) }
    fn visit_byte_buf<E: serde::de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> { self.state.charge(v.len())?; self.inner.visit_byte_buf(v) }
    fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> { self.state.charge(0)?; self.inner.visit_none() }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> { self.inner.visit_some(BoundedDe { inner: d, state: self.state }) }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { self.state.charge(0)?; self.inner.visit_unit() }
    fn visit_newtype_struct<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> { self.inner.visit_newtype_struct(BoundedDe { inner: d, state: self.state }) }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.state.charge(16)?;
        self.inner.visit_seq(BoundedSeq { inner: seq, state: self.state })
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.state.charge(32)?;
        self.inner.visit_map(BoundedMap { inner: map, state: self.state })
    }
    fn visit_enum<A: serde::de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.state.charge(8)?;
        self.inner.visit_enum(BoundedEnum { inner: data, state: self.state })
    }
}

macro_rules! fwd_bounded_de {
    ($($method:ident),*) => {
        $(
            fn $method<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                self.inner.$method(BoundedVisitor { inner: visitor, state: self.state })
            }
        )*
    };
}

impl<'de, 'a, D: serde::Deserializer<'de>> serde::Deserializer<'de> for BoundedDe<'a, D> {
    type Error = D::Error;
    fwd_bounded_de!(
        deserialize_any, deserialize_bool, deserialize_i8, deserialize_i16, deserialize_i32, deserialize_i64,
        deserialize_u8, deserialize_u16, deserialize_u32, deserialize_u64, deserialize_f32, deserialize_f64,
        deserialize_char, deserialize_str, deserialize_string, deserialize_bytes, deserialize_byte_buf,
        deserialize_option, deserialize_unit, deserialize_seq, deserialize_map, deserialize_identifier,
        deserialize_ignored_any
    );
    fn deserialize_unit_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_unit_struct(name, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_newtype_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_newtype_struct(name, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_tuple<V: serde::de::Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_tuple(len, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_tuple_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, len: usize, visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_tuple_struct(name, len, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_struct<V: serde::de::Visitor<'de>>(self, name: &'static str, fields: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_struct(name, fields, BoundedVisitor { inner: visitor, state: self.state })
    }
    fn deserialize_enum<V: serde::de::Visitor<'de>>(self, name: &'static str, variants: &'static [&'static str], visitor: V) -> Result<V::Value, Self::Error> {
        self.inner.deserialize_enum(name, variants, BoundedVisitor { inner: visitor, state: self.state })
    }
}

pub(crate) fn parse_yaml_spec<T: DeserializeOwned>(yaml: &str) -> DslResult<T> {
    if yaml.len() > 262_144 {
        return Err(DslError::Validation("YAML spec exceeds 256 KiB limit".into()));
    }
    let state = YamlLimitState {
        nodes: std::cell::Cell::new(0),
        bytes: std::cell::Cell::new(0),
        max_nodes: 8_192,
        max_bytes: 512 * 1024,
    };
    let de = serde_yaml::Deserializer::from_str(yaml);
    T::deserialize(BoundedDe { inner: de, state: &state }).map_err(|e| DslError::Yaml(e.to_string()))
}

pub(crate) fn validate_kind_and_slug(kind: &str, expected: &str, slug: &str) -> DslResult<()> {
    if kind != expected {
        return Err(DslError::Validation(format!("expected kind `{}`, found `{}`", expected, kind)));
    }
    if slug.is_empty() || slug.len() > 64 {
        return Err(DslError::Validation("metadata.slug must be 1..=64 ASCII characters".into()));
    }
    let mut chars = slug.chars();
    if !chars.next().unwrap().is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(DslError::Validation(
            "metadata.slug may only contain ASCII letters, digits, `-`, and `_` and must start with an alphanumeric character".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_http_method(method: &str) -> DslResult<()> {
    if method != method.trim() {
        return Err(DslError::Validation(format!("HTTP method `{}` cannot have surrounding whitespace", method)));
    }
    let upper = method.to_ascii_uppercase();
    if !matches!(upper.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
        return Err(DslError::Validation(format!("unsupported HTTP method `{}`", method)));
    }
    Ok(())
}

pub(crate) fn validate_header_name(name: &str) -> DslResult<()> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed != name
        || trimmed.len() > 128
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(DslError::Validation(format!("invalid HTTP header name `{}`", name)));
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "host" | "content-length" | "transfer-encoding" | "connection" | "upgrade" | "te" | "trailer" | "keep-alive"
    ) {
        return Err(DslError::Validation(format!("forbidden HTTP header `{}`", name)));
    }
    Ok(())
}

pub(crate) fn validate_header_map_templates(headers: &HashMap<String, String>) -> DslResult<()> {
    if headers.len() > 32 {
        return Err(DslError::Validation("HTTP header map cannot exceed 32 entries".into()));
    }
    for (k, v) in headers {
        validate_header_name(k)?;
        validate_template(v)?;
    }
    Ok(())
}

pub(crate) fn render_header_map_with_budget(
    map: &HashMap<String, String>,
    ctx: &Value,
    budget: &mut EvalBudget,
) -> DslResult<HashMap<String, String>> {
    if map.len() > 32 {
        return Err(DslError::Validation("HTTP header map cannot exceed 32 entries".into()));
    }
    let mut out = HashMap::with_capacity(map.len());
    for (k, v) in map {
        validate_header_name(k)?;
        let rendered = render_template_with_budget(v, ctx, budget)?;
        if rendered.bytes().any(|b| b != b'\t' && (b < 0x20 || b == 0x7f)) {
            return Err(DslError::Eval(format!("rendered header `{}` contains disallowed control characters", k)));
        }
        out.insert(k.clone(), rendered);
    }
    Ok(out)
}

pub(crate) fn validate_opt_expr(expr: &Option<String>) -> DslResult<()> {
    if let Some(e) = expr { validate_expr(e)?; }
    Ok(())
}

pub(crate) fn validate_opt_template(tpl: &Option<String>) -> DslResult<()> {
    if let Some(t) = tpl { validate_template(t)?; }
    Ok(())
}

pub(crate) fn validate_templates<'a>(iter: impl IntoIterator<Item = &'a String>) -> DslResult<()> {
    for t in iter { validate_template(t)?; }
    Ok(())
}

pub(crate) fn render_nonempty_templates_with_budget(
    items: &[String],
    ctx: &Value,
    budget: &mut EvalBudget,
) -> DslResult<Vec<String>> {
    let mut out = Vec::with_capacity(items.len());
    for t in items {
        let rt = render_template_with_budget(t, ctx, budget)?;
        if !rt.is_empty() { out.push(rt); }
    }
    Ok(out)
}

pub(crate) fn lowercase_headers_value(headers: &HashMap<String, String>) -> Value {
    let mut keys: Vec<&String> = headers.keys().collect();
    keys.sort();
    let mut map = Map::new();
    for k in keys {
        if let Some(v) = headers.get(k) {
            map.insert(k.to_lowercase(), Value::String(v.clone()));
        }
    }
    Value::Object(map)
}

fn check_dsl_input_len(input: &str) -> DslResult<()> {
    if input.len() > MAX_DSL_INPUT_BYTES {
        return Err(DslError::Parse(format!("DSL input exceeds maximum length of {} bytes", MAX_DSL_INPUT_BYTES)));
    }
    Ok(())
}

fn check_ast_depth(pairs: Pairs<Rule>, depth: usize) -> DslResult<()> {
    if depth > MAX_DSL_DEPTH {
        return Err(DslError::Parse(format!("expression nesting exceeds maximum depth of {}", MAX_DSL_DEPTH)));
    }
    for pair in pairs {
        check_ast_depth(pair.into_inner(), depth + 1)?;
    }
    Ok(())
}

fn check_output_len(len: usize) -> DslResult<()> {
    if len > MAX_DSL_OUTPUT_BYTES {
        return Err(DslError::Eval(format!("expression output exceeds maximum size of {} bytes", MAX_DSL_OUTPUT_BYTES)));
    }
    Ok(())
}

const MAX_EVAL_STEPS: usize = 20_000;
const MAX_EVAL_ALLOC_BYTES: usize = 2 * 1024 * 1024;
const MAX_EVAL_REGEXES: usize = 32;

pub(crate) struct EvalBudget {
    steps: usize,
    alloc_bytes: usize,
    regexes: usize,
}

impl EvalBudget {
    pub(crate) fn new() -> Self {
        Self { steps: 0, alloc_bytes: 0, regexes: 0 }
    }

    fn tick(&mut self) -> DslResult<()> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > MAX_EVAL_STEPS {
            return Err(DslError::Eval(format!("expression exceeded maximum of {} evaluation steps", MAX_EVAL_STEPS)));
        }
        Ok(())
    }

    fn charge_bytes(&mut self, bytes: usize) -> DslResult<()> {
        self.alloc_bytes = self.alloc_bytes.saturating_add(bytes);
        if self.alloc_bytes > MAX_EVAL_ALLOC_BYTES {
            return Err(DslError::Eval(format!("expression exceeded maximum memory budget of {} bytes", MAX_EVAL_ALLOC_BYTES)));
        }
        Ok(())
    }

    fn charge_regex(&mut self) -> DslResult<()> {
        self.regexes = self.regexes.saturating_add(1);
        if self.regexes > MAX_EVAL_REGEXES {
            return Err(DslError::Eval(format!("expression exceeded maximum of {} regex evaluations", MAX_EVAL_REGEXES)));
        }
        Ok(())
    }
}

fn estimate_value_bytes(val: &Value, depth: usize) -> usize {
    if depth > MAX_DSL_DEPTH {
        return MAX_EVAL_ALLOC_BYTES.saturating_add(1);
    }
    match val {
        Value::Null | Value::Bool(_) => 8,
        Value::Number(_) => 16,
        Value::String(s) => s.len().saturating_add(24),
        Value::Array(arr) => {
            let mut total = 24usize;
            for item in arr {
                total = total.saturating_add(estimate_value_bytes(item, depth + 1));
                if total > MAX_EVAL_ALLOC_BYTES {
                    return total;
                }
            }
            total
        }
        Value::Object(map) => {
            let mut total = 48usize;
            for (k, v) in map {
                total = total.saturating_add(k.len()).saturating_add(estimate_value_bytes(v, depth + 1));
                if total > MAX_EVAL_ALLOC_BYTES {
                    return total;
                }
            }
            total
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawScanMode {
    TemplateText,
    BacktickText,
    Expr { brace_depth: usize },
    SingleQuote,
    DoubleQuote,
}

fn check_raw_nesting_depth(input: &str, is_template: bool) -> DslResult<()> {
    let bytes = input.as_bytes();
    let mut modes = vec![if is_template { RawScanMode::TemplateText } else { RawScanMode::Expr { brace_depth: 0 } }];
    let mut depth = 0usize;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let mode = *modes.last().unwrap_or(&RawScanMode::Expr { brace_depth: 0 });
        match mode {
            RawScanMode::SingleQuote | RawScanMode::DoubleQuote => {
                let closing = if mode == RawScanMode::SingleQuote { b'\'' } else { b'"' };
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == closing {
                    modes.pop();
                }
                i += 1;
            }
            RawScanMode::TemplateText => {
                if b == b'{' && bytes.get(i + 1) == Some(&b'{') {
                    depth += 1;
                    if depth > MAX_DSL_DEPTH {
                        return Err(DslError::Parse(format!("expression exceeds maximum depth of {}", MAX_DSL_DEPTH)));
                    }
                    modes.push(RawScanMode::Expr { brace_depth: 0 });
                    i += 2;
                } else {
                    i += 1;
                }
            }
            RawScanMode::BacktickText => {
                if b == b'`' {
                    depth = depth.saturating_sub(1);
                    modes.pop();
                    i += 1;
                } else if b == b'{' && bytes.get(i + 1) == Some(&b'{') {
                    depth += 1;
                    if depth > MAX_DSL_DEPTH {
                        return Err(DslError::Parse(format!("expression exceeds maximum depth of {}", MAX_DSL_DEPTH)));
                    }
                    modes.push(RawScanMode::Expr { brace_depth: 0 });
                    i += 2;
                } else {
                    i += 1;
                }
            }
            RawScanMode::Expr { brace_depth } => {
                if b == b'}' && bytes.get(i + 1) == Some(&b'}') && modes.len() > 1 && brace_depth == 0 {
                    depth = depth.saturating_sub(1);
                    modes.pop();
                    i += 2;
                    continue;
                }
                match b {
                    b'\'' => {
                        escaped = false;
                        modes.push(RawScanMode::SingleQuote);
                    }
                    b'"' => {
                        escaped = false;
                        modes.push(RawScanMode::DoubleQuote);
                    }
                    b'`' => {
                        depth += 1;
                        if depth > MAX_DSL_DEPTH {
                            return Err(DslError::Parse(format!("expression exceeds maximum depth of {}", MAX_DSL_DEPTH)));
                        }
                        modes.push(RawScanMode::BacktickText);
                    }
                    b'{' => {
                        depth += 1;
                        if depth > MAX_DSL_DEPTH {
                            return Err(DslError::Parse(format!("expression exceeds maximum depth of {}", MAX_DSL_DEPTH)));
                        }
                        if let Some(RawScanMode::Expr { brace_depth: bd }) = modes.last_mut() {
                            *bd += 1;
                        }
                    }
                    b'}' => {
                        depth = depth.saturating_sub(1);
                        if let Some(RawScanMode::Expr { brace_depth: bd }) = modes.last_mut() {
                            *bd = bd.saturating_sub(1);
                        }
                    }
                    b'(' | b'[' => {
                        depth += 1;
                        if depth > MAX_DSL_DEPTH {
                            return Err(DslError::Parse(format!("expression exceeds maximum depth of {}", MAX_DSL_DEPTH)));
                        }
                    }
                    b')' | b']' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                i += 1;
            }
        }
    }
    Ok(())
}

pub fn validate_expr(input: &str) -> DslResult<()> {
    check_dsl_input_len(input)?;
    check_raw_nesting_depth(input, false)?;
    let pairs = BiomeDslParser::parse(Rule::expr_root, input)
        .map_err(|e| DslError::Parse(format!("invalid expression `{}`: {}", input, e)))?;
    check_ast_depth(pairs, 0)
}

pub fn validate_template(input: &str) -> DslResult<()> {
    check_dsl_input_len(input)?;
    check_raw_nesting_depth(input, true)?;
    let pairs = BiomeDslParser::parse(Rule::template_root, input)
        .map_err(|e| DslError::Parse(format!("invalid template `{}`: {}", input, e)))?;
    check_ast_depth(pairs, 0)
}

pub(crate) fn eval_expr_with_budget(input: &str, ctx: &Value, budget: &mut EvalBudget) -> DslResult<Value> {
    check_dsl_input_len(input)?;
    check_raw_nesting_depth(input, false)?;
    let mut pairs = BiomeDslParser::parse(Rule::expr_root, input)
        .map_err(|e| DslError::Parse(format!("invalid expression `{}`: {}", input, e)))?;
    let root = pairs.next().ok_or_else(|| DslError::Parse("empty expression".into()))?;
    let expr_pair = root.into_inner().next().ok_or_else(|| DslError::Parse("missing inner expression".into()))?;
    let val = eval_pair(expr_pair, ctx, 0, budget)?;
    budget.charge_bytes(estimate_value_bytes(&val, 0))?;
    Ok(val)
}

pub(crate) fn eval_bool_with_budget(input: &str, ctx: &Value, budget: &mut EvalBudget) -> DslResult<bool> {
    Ok(is_truthy(&eval_expr_with_budget(input, ctx, budget)?))
}

pub fn eval_expr(input: &str, ctx: &Value) -> DslResult<Value> {
    let mut budget = EvalBudget::new();
    eval_expr_with_budget(input, ctx, &mut budget)
}

pub fn eval_bool(input: &str, ctx: &Value) -> DslResult<bool> {
    Ok(is_truthy(&eval_expr(input, ctx)?))
}

pub fn render_template(template: &str, ctx: &Value) -> DslResult<String> {
    let mut budget = EvalBudget::new();
    render_template_with_budget(template, ctx, &mut budget)
}

fn render_interp_parts(
    pairs: Pairs<Rule>,
    text_rule: Rule,
    interp_rule: Rule,
    ctx: &Value,
    depth: usize,
    budget: &mut EvalBudget,
) -> DslResult<String> {
    if depth > MAX_DSL_DEPTH {
        return Err(DslError::Eval("maximum template nesting depth exceeded".into()));
    }
    let mut out = String::new();
    for part in pairs {
        budget.tick()?;
        if part.as_rule() == text_rule {
            check_output_len(out.len().saturating_add(part.as_str().len()))?;
            out.push_str(part.as_str());
        } else if part.as_rule() == interp_rule {
            let expr_pair = part.into_inner().next().ok_or_else(|| DslError::Parse("empty interpolation".into()))?;
            let val = eval_pair(expr_pair, ctx, depth + 1, budget)?;
            let piece = value_to_display_string(&val);
            check_output_len(out.len().saturating_add(piece.len()))?;
            budget.charge_bytes(piece.len())?;
            out.push_str(&piece);
        }
    }
    Ok(out)
}

pub(crate) fn render_template_with_budget(template: &str, ctx: &Value, budget: &mut EvalBudget) -> DslResult<String> {
    check_dsl_input_len(template)?;
    check_raw_nesting_depth(template, true)?;
    let mut pairs = BiomeDslParser::parse(Rule::template_root, template)
        .map_err(|e| DslError::Parse(format!("invalid template `{}`: {}", template, e)))?;
    let root = pairs.next().ok_or_else(|| DslError::Parse("empty template".into()))?;
    render_interp_parts(root.into_inner(), Rule::template_text, Rule::template_interp, ctx, 0, budget)
}

pub(crate) fn render_json_templates_with_budget(val: &Value, ctx: &Value, budget: &mut EvalBudget) -> DslResult<Value> {
    render_json_templates_depth(val, ctx, 0, budget)
}

fn render_json_templates_depth(val: &Value, ctx: &Value, depth: usize, budget: &mut EvalBudget) -> DslResult<Value> {
    budget.tick()?;
    if depth > MAX_DSL_DEPTH {
        return Err(DslError::Eval("maximum JSON template nesting depth exceeded".into()));
    }
    match val {
        Value::String(s) => Ok(Value::String(render_template_with_budget(s, ctx, budget)?)),
        Value::Array(arr) => Ok(Value::Array(
            arr.iter().map(|i| render_json_templates_depth(i, ctx, depth + 1, budget)).collect::<DslResult<_>>()?,
        )),
        Value::Object(map) => Ok(Value::Object(
            map.iter().map(|(k, v)| Ok((k.clone(), render_json_templates_depth(v, ctx, depth + 1, budget)?))).collect::<DslResult<_>>()?,
        )),
        other => Ok(other.clone()),
    }
}

pub fn render_json_templates(val: &Value, ctx: &Value) -> DslResult<Value> {
    let mut budget = EvalBudget::new();
    render_json_templates_depth(val, ctx, 0, &mut budget)
}

fn validate_json_templates_depth(val: &Value, depth: usize) -> DslResult<()> {
    if depth > MAX_DSL_DEPTH {
        return Err(DslError::Validation("maximum JSON template nesting depth exceeded".into()));
    }
    match val {
        Value::String(s) => validate_template(s),
        Value::Array(arr) => arr.iter().try_for_each(|v| validate_json_templates_depth(v, depth + 1)),
        Value::Object(map) => map.values().try_for_each(|v| validate_json_templates_depth(v, depth + 1)),
        _ => Ok(()),
    }
}

pub fn validate_json_templates(val: &Value) -> DslResult<()> {
    validate_json_templates_depth(val, 0)
}

fn eval_short_circuit(pair: Pair<Rule>, ctx: &Value, short_val: bool, depth: usize, budget: &mut EvalBudget) -> DslResult<Value> {
    let mut inner = pair.into_inner();
    let mut acc = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
    while inner.next().is_some() {
        let rhs = inner.next().unwrap();
        if is_truthy(&acc) == short_val { return Ok(Value::Bool(short_val)); }
        acc = Value::Bool(is_truthy(&eval_pair(rhs, ctx, depth + 1, budget)?));
    }
    Ok(acc)
}

fn require_num(v: &Value, side: &str, op: &str) -> DslResult<f64> {
    v.as_f64().ok_or_else(|| DslError::Eval(format!("{} operand of `{}` must be a number", side, op)))
}

fn value_contains(haystack: &Value, needle: &Value) -> bool {
    match haystack {
        Value::Array(arr) => arr.iter().any(|item| values_equal(item, needle)),
        Value::String(s) => !needle.is_null() && s.contains(&value_to_display_string(needle)),
        Value::Object(map) => !needle.is_null() && map.contains_key(&value_to_display_string(needle)),
        _ => false,
    }
}

fn eval_pair(pair: Pair<Rule>, ctx: &Value, depth: usize, budget: &mut EvalBudget) -> DslResult<Value> {
    budget.tick()?;
    if depth > MAX_DSL_DEPTH {
        return Err(DslError::Eval(format!("expression nesting exceeds maximum depth of {}", MAX_DSL_DEPTH)));
    }
    match pair.as_rule() {
        Rule::expr => eval_pair(pair.into_inner().next().unwrap(), ctx, depth + 1, budget),
        Rule::coalesce_expr => {
            let mut inner = pair.into_inner();
            let mut acc = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
            while inner.next().is_some() {
                let rhs = inner.next().unwrap();
                if acc.is_null() { acc = eval_pair(rhs, ctx, depth + 1, budget)?; }
            }
            Ok(acc)
        }
        Rule::or_expr => eval_short_circuit(pair, ctx, true, depth, budget),
        Rule::and_expr => eval_short_circuit(pair, ctx, false, depth, budget),
        Rule::cmp_expr => {
            let mut inner = pair.into_inner();
            let lhs = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
            let Some(op) = inner.next() else { return Ok(lhs) };
            let rhs = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
            let res = match op.as_str().trim() {
                "==" => values_equal(&lhs, &rhs),
                "!=" => !values_equal(&lhs, &rhs),
                "<" => compare_numbers(&lhs, &rhs).map(|o| o.is_lt()).unwrap_or(false),
                "<=" => compare_numbers(&lhs, &rhs).map(|o| o.is_le()).unwrap_or(false),
                ">" => compare_numbers(&lhs, &rhs).map(|o| o.is_gt()).unwrap_or(false),
                ">=" => compare_numbers(&lhs, &rhs).map(|o| o.is_ge()).unwrap_or(false),
                "=~" => {
                    if lhs.is_null() || rhs.is_null() {
                        false
                    } else {
                        budget.charge_regex()?;
                        let pat = value_to_display_string(&rhs);
                        if pat.len() > 2048 {
                            return Err(DslError::Eval("regex pattern exceeds 2048 bytes".into()));
                        }
                        let re = RegexBuilder::new(&pat)
                            .size_limit(MAX_REGEX_BYTES)
                            .dfa_size_limit(MAX_REGEX_BYTES)
                            .build()
                            .map_err(|e| DslError::Eval(format!("invalid regex `{}`: {}", pat, e)))?;
                        re.is_match(&value_to_display_string(&lhs))
                    }
                }
                "in" => value_contains(&rhs, &lhs),
                "contains" => value_contains(&lhs, &rhs),
                "starts_with" => !lhs.is_null() && !rhs.is_null()
                    && value_to_display_string(&lhs).starts_with(&value_to_display_string(&rhs)),
                "ends_with" => !lhs.is_null() && !rhs.is_null()
                    && value_to_display_string(&lhs).ends_with(&value_to_display_string(&rhs)),
                other => return Err(DslError::Eval(format!("unknown operator: {}", other))),
            };
            Ok(Value::Bool(res))
        }
        Rule::add_expr => {
            let mut inner = pair.into_inner();
            let mut acc = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
            while let Some(op) = inner.next() {
                let rhs = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
                acc = match op.as_str() {
                    "+" => match (acc.as_f64(), rhs.as_f64()) {
                        (Some(a), Some(b)) => number_value(a + b)?,
                        _ => {
                            let est = estimate_value_bytes(&acc, 0).saturating_add(estimate_value_bytes(&rhs, 0));
                            check_output_len(est)?;
                            let s = format!("{}{}", value_to_display_string(&acc), value_to_display_string(&rhs));
                            check_output_len(s.len())?;
                            budget.charge_bytes(s.len())?;
                            Value::String(s)
                        }
                    },
                    "-" => number_value(require_num(&acc, "left", "-")? - require_num(&rhs, "right", "-")?)?,
                    _ => unreachable!(),
                };
            }
            Ok(acc)
        }
        Rule::mul_expr => {
            let mut inner = pair.into_inner();
            let mut acc = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
            while let Some(op) = inner.next() {
                let rhs = eval_pair(inner.next().unwrap(), ctx, depth + 1, budget)?;
                let op_str = op.as_str();
                let (a, b) = (require_num(&acc, "left", op_str)?, require_num(&rhs, "right", op_str)?);
                acc = match op_str {
                    "*" => number_value(a * b)?,
                    "/" => { if b == 0.0 { return Err(DslError::Eval("division by zero".into())); } number_value(a / b)? }
                    "%" => { if b == 0.0 { return Err(DslError::Eval("modulo by zero".into())); } number_value(a % b)? }
                    _ => unreachable!(),
                };
            }
            Ok(acc)
        }
        Rule::unary_expr => {
            let mut ops = Vec::new();
            let mut target = None;
            for item in pair.into_inner() {
                if item.as_rule() == Rule::unary_op {
                    ops.push(item.as_str().to_string());
                    if ops.len() > MAX_DSL_DEPTH {
                        return Err(DslError::Eval("maximum unary operator depth exceeded".into()));
                    }
                } else {
                    target = Some(item);
                }
            }
            let mut val = eval_pair(target.ok_or_else(|| DslError::Eval("missing unary operand".into()))?, ctx, depth + 1, budget)?;
            for op in ops.into_iter().rev() {
                val = match op.as_str() {
                    "!" => Value::Bool(!is_truthy(&val)),
                    "-" => number_value(-val.as_f64().ok_or_else(|| DslError::Eval("unary `-` requires a numeric operand".into()))?)?,
                    _ => unreachable!(),
                };
            }
            Ok(val)
        }
        Rule::bool_lit => Ok(Value::Bool(pair.as_str() == "true")),
        Rule::null_lit => Ok(Value::Null),
        Rule::number_lit => {
            let s = pair.as_str();
            if let Ok(i) = s.parse::<i64>() { Ok(Value::Number(i.into())) }
            else if let Ok(u) = s.parse::<u64>() { Ok(Value::Number(u.into())) }
            else { number_value(s.parse::<f64>().map_err(|e| DslError::Eval(format!("invalid number `{}`: {}", s, e)))?) }
        }
        Rule::double_quoted_str | Rule::single_quoted_str => {
            let s = unescape_quoted(pair.as_str());
            budget.charge_bytes(s.len())?;
            Ok(Value::String(s))
        }
        Rule::backtick_template => Ok(Value::String(render_interp_parts(pair.into_inner(), Rule::bt_text, Rule::bt_interp, ctx, depth + 1, budget)?)),
        Rule::array_lit => {
            let mut items = Vec::new();
            for i in pair.into_inner() {
                let v = eval_pair(i, ctx, depth + 1, budget)?;
                budget.charge_bytes(estimate_value_bytes(&v, 0))?;
                items.push(v);
            }
            Ok(Value::Array(items))
        }
        Rule::object_lit => {
            let mut map = Map::new();
            for entry in pair.into_inner() {
                let mut parts = entry.into_inner();
                let key_pair = parts.next().unwrap();
                let key = match key_pair.as_rule() {
                    Rule::double_quoted_str | Rule::single_quoted_str => unescape_quoted(key_pair.as_str()),
                    _ => key_pair.as_str().to_string(),
                };
                let val = eval_pair(parts.next().unwrap(), ctx, depth + 1, budget)?;
                budget.charge_bytes(key.len().saturating_add(estimate_value_bytes(&val, 0)))?;
                map.insert(key, val);
            }
            Ok(Value::Object(map))
        }
        Rule::func_call => {
            let mut inner = pair.into_inner();
            let name = inner.next().unwrap().as_str();
            let mut args = Vec::new();
            for a in inner {
                let v = eval_pair(a, ctx, depth + 1, budget)?;
                budget.charge_bytes(estimate_value_bytes(&v, 0))?;
                args.push(v);
            }
            eval_builtin(name, &args, budget)
        }
        Rule::path_expr => eval_path(pair, ctx, budget),
        other => Err(DslError::Eval(format!("unexpected AST node: {:?}", other))),
    }
}

fn eval_path(pair: Pair<Rule>, ctx: &Value, budget: &mut EvalBudget) -> DslResult<Value> {
    let mut current = ctx;
    for step in pair.into_inner() {
        match step.as_rule() {
            Rule::ident | Rule::path_field => {
                let Some(v) = current.as_object().and_then(|m| m.get(step.as_str())) else { return Ok(Value::Null) };
                current = v;
            }
            Rule::double_quoted_str | Rule::single_quoted_str => {
                let key = unescape_quoted(step.as_str());
                let Some(map) = current.as_object() else { return Ok(Value::Null) };
                let Some(v) = map.get(&key).or_else(|| map.iter().find(|(k, _)| k.eq_ignore_ascii_case(&key)).map(|(_, v)| v)) else {
                    return Ok(Value::Null);
                };
                current = v;
            }
            Rule::number_lit => {
                let idx = step.as_str().parse::<usize>()
                    .map_err(|_| DslError::Eval(format!("invalid array index: {}", step.as_str())))?;
                let Some(v) = current.as_array().and_then(|a| a.get(idx)) else { return Ok(Value::Null) };
                current = v;
            }
            _ => {}
        }
    }
    budget.charge_bytes(estimate_value_bytes(current, 0))?;
    Ok(current.clone())
}

fn arg1<'a>(args: &'a [Value], name: &str) -> DslResult<&'a Value> {
    args.first().ok_or_else(|| DslError::Eval(format!("{}() requires 1 argument", name)))
}

fn expect_argc(args: &[Value], n: usize, sig: &str) -> DslResult<()> {
    if args.len() != n { return Err(DslError::Eval(format!("{} requires {} arguments", sig, n))); }
    Ok(())
}

fn eval_builtin(name: &str, args: &[Value], budget: &mut EvalBudget) -> DslResult<Value> {
    match name {
        "len" => {
            let n = match arg1(args, "len")? {
                Value::Array(a) => a.len(),
                Value::String(s) => s.chars().count(),
                Value::Object(m) => m.len(),
                _ => 0,
            };
            Ok(Value::Number((n as u64).into()))
        }
        "lower" => {
            let a = arg1(args, "lower")?;
            check_output_len(estimate_value_bytes(a, 0))?;
            let s = value_to_display_string(a).to_lowercase();
            check_output_len(s.len())?;
            budget.charge_bytes(s.len())?;
            Ok(Value::String(s))
        }
        "upper" => {
            let a = arg1(args, "upper")?;
            check_output_len(estimate_value_bytes(a, 0))?;
            let s = value_to_display_string(a).to_uppercase();
            check_output_len(s.len())?;
            budget.charge_bytes(s.len())?;
            Ok(Value::String(s))
        }
        "trim" => {
            let a = arg1(args, "trim")?;
            check_output_len(estimate_value_bytes(a, 0))?;
            let s = value_to_display_string(a).trim().to_string();
            check_output_len(s.len())?;
            budget.charge_bytes(s.len())?;
            Ok(Value::String(s))
        }
        "str" => {
            let a = arg1(args, "str")?;
            check_output_len(estimate_value_bytes(a, 0))?;
            let s = value_to_display_string(a);
            check_output_len(s.len())?;
            budget.charge_bytes(s.len())?;
            Ok(Value::String(s))
        }
        "json" => {
            let a = arg1(args, "json")?;
            check_output_len(estimate_value_bytes(a, 0))?;
            let s = serde_json::to_string(a).map_err(|e| DslError::Eval(format!("json() failed: {}", e)))?;
            check_output_len(s.len())?;
            budget.charge_bytes(s.len())?;
            Ok(Value::String(s))
        }
        "exists" => Ok(Value::Bool(!args.first().unwrap_or(&Value::Null).is_null())),
        "coalesce" => Ok(args.iter().find(|a| !a.is_null()).cloned().unwrap_or(Value::Null)),
        "split" => {
            expect_argc(args, 2, "split(str, sep)")?;
            check_output_len(estimate_value_bytes(&args[0], 0))?;
            check_output_len(estimate_value_bytes(&args[1], 0))?;
            let (s, sep) = (value_to_display_string(&args[0]), value_to_display_string(&args[1]));
            let mut parts = Vec::new();
            for p in s.split(&sep).take(4097) {
                budget.tick()?;
                if parts.len() >= 4096 {
                    return Err(DslError::Eval("split() exceeds maximum of 4096 parts".into()));
                }
                budget.charge_bytes(p.len().saturating_add(16))?;
                parts.push(Value::String(p.to_string()));
            }
            Ok(Value::Array(parts))
        }
        "join" => {
            expect_argc(args, 2, "join(arr, sep)")?;
            check_output_len(estimate_value_bytes(&args[1], 0))?;
            let sep = value_to_display_string(&args[1]);
            let joined = match &args[0] {
                Value::Array(arr) => {
                    let mut total = 0usize;
                    let mut parts = Vec::with_capacity(arr.len());
                    for (i, item) in arr.iter().enumerate() {
                        budget.tick()?;
                        check_output_len(estimate_value_bytes(item, 0))?;
                        let piece = value_to_display_string(item);
                        if i > 0 { total = total.saturating_add(sep.len()); }
                        total = total.saturating_add(piece.len());
                        check_output_len(total)?;
                        parts.push(piece);
                    }
                    let out = parts.join(&sep);
                    budget.charge_bytes(out.len())?;
                    out
                }
                other => {
                    check_output_len(estimate_value_bytes(other, 0))?;
                    let s = value_to_display_string(other);
                    check_output_len(s.len())?;
                    budget.charge_bytes(s.len())?;
                    s
                }
            };
            Ok(Value::String(joined))
        }
        "replace" => {
            expect_argc(args, 3, "replace(str, from, to)")?;
            for a in args { check_output_len(estimate_value_bytes(a, 0))?; }
            let (s, from, to) = (
                value_to_display_string(&args[0]),
                value_to_display_string(&args[1]),
                value_to_display_string(&args[2]),
            );
            let est = if from.is_empty() {
                s.len().saturating_add(to.len().saturating_mul(s.chars().count().saturating_add(1)))
            } else {
                let count = s.matches(&from).count();
                s.len()
                    .saturating_sub(count.saturating_mul(from.len()))
                    .saturating_add(count.saturating_mul(to.len()))
            };
            check_output_len(est)?;
            let out = s.replace(&from, &to);
            check_output_len(out.len())?;
            budget.charge_bytes(out.len())?;
            Ok(Value::String(out))
        }
        "concat" => {
            let mut out = String::new();
            for a in args {
                budget.tick()?;
                check_output_len(estimate_value_bytes(a, 0))?;
                let s = value_to_display_string(a);
                check_output_len(out.len().saturating_add(s.len()))?;
                budget.charge_bytes(s.len())?;
                out.push_str(&s);
            }
            Ok(Value::String(out))
        }
        "contains" => {
            expect_argc(args, 2, "contains(haystack, needle)")?;
            Ok(Value::Bool(value_contains(&args[0], &args[1])))
        }
        "now" => Ok(Value::String(Utc::now().to_rfc3339())),
        other => Err(DslError::Eval(format!("unknown builtin function: {}()", other))),
    }
}

pub fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

pub fn value_to_display_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    if let (Some(ia), Some(ib)) = (a.as_i64(), b.as_i64()) { return ia == ib; }
    if let (Some(ua), Some(ub)) = (a.as_u64(), b.as_u64()) { return ua == ub; }
    if a.is_number() && b.is_number() {
        if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
            return fa == fb;
        }
    }
    a == b
}

fn compare_numbers(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    if let (Some(ia), Some(ib)) = (a.as_i64(), b.as_i64()) { return Some(ia.cmp(&ib)); }
    if let (Some(ua), Some(ub)) = (a.as_u64(), b.as_u64()) { return Some(ua.cmp(&ub)); }
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) { return fa.partial_cmp(&fb); }
    if let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) { return Some(sa.cmp(sb)); }
    None
}

fn number_value(f: f64) -> DslResult<Value> {
    if !f.is_finite() {
        return Err(DslError::Eval("numeric overflow or non-finite result".into()));
    }
    if f.fract() == 0.0 && f >= (i64::MIN as f64) && f < (i64::MAX as f64) {
        Ok(Value::Number((f as i64).into()))
    } else {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .ok_or_else(|| DslError::Eval("non-representable floating-point number".into()))
    }
}

fn unescape_quoted(raw: &str) -> String {
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' { out.push(c); continue; }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some('\\') => out.push('\\'),
            Some(other) => { out.push('\\'); out.push(other); }
            None => out.push('\\'),
        }
    }
    out
}
