use std::fs;
use std::path::{Path, PathBuf};

fn is_rust_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\x0B' | '\x0C' | '\r' | ' ' | '\u{0085}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
    )
}

fn is_ident_continue(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || (!c.is_ascii() && !is_rust_whitespace(c) && c != '\u{FEFF}')
}

fn skip_rust_ws(input: &str, mut idx: usize) -> usize {
    while idx < input.len() {
        let ch = input[idx..].chars().next().unwrap();
        if is_rust_whitespace(ch) {
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    idx
}

pub fn enforce() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR must be set during build.rs execution");
    enforce_crate_dir(Path::new(&manifest_dir));
}

pub fn enforce_crate_dir(crate_dir: &Path) {
    let (res, visited_dirs, checked_files) = check_crate_dir_with_paths(crate_dir);
    println!("cargo:rerun-if-changed={}", crate_dir.display());
    println!("cargo:rerun-if-changed={}", crate_dir.join("Cargo.toml").display());
    for rel in ["tests", "benches", "examples", "src", "build.rs"] {
        println!("cargo:rerun-if-changed={}", crate_dir.join(rel).display());
    }
    for dir in visited_dirs {
        println!("cargo:rerun-if-changed={}", dir.display());
    }
    for file in checked_files {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    if let Err(violations) = res {
        eprintln!("==================================================================");
        eprintln!("BUILD FAILED: Deterministic repository policy violated!");
        eprintln!("Banned: Rust unit/integration tests AND all Rust code comments.");
        eprintln!("Write YAML specs under `specs/` and run them with `spec-runner`.");
        eprintln!("Violations found:");
        for v in &violations {
            eprintln!("  - {}", v);
        }
        eprintln!("==================================================================");
        std::process::exit(1);
    }
}

pub fn check_crate_dir(crate_dir: &Path) -> Result<(), Vec<String>> {
    check_crate_dir_with_paths(crate_dir).0
}

fn check_crate_dir_with_paths(crate_dir: &Path) -> (Result<(), Vec<String>>, Vec<PathBuf>, Vec<PathBuf>) {
    let mut violations = Vec::new();
    let mut visited_dirs = Vec::new();
    let mut to_check = Vec::new();

    if let Ok(entries) = fs::read_dir(crate_dir) {
        for entry_res in entries {
            let entry = match entry_res {
                Ok(e) => e,
                Err(e) => {
                    violations.push(format!("{}: failed reading directory entry: {}", crate_dir.display(), e));
                    continue;
                }
            };
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    violations.push(format!("{}: failed reading metadata: {}", path.display(), e));
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                violations.push(format!("{}: symlinks in crate source tree are banned", path.display()));
                continue;
            }
            if matches!(name_str.as_ref(), "target" | ".git") {
                continue;
            }
            if meta.is_dir() {
                visited_dirs.push(path.clone());
                if name_str == "src" {
                    collect_rs_files(&path, &mut to_check, &mut visited_dirs, &mut violations);
                } else {
                    let mut extra_rs = Vec::new();
                    collect_rs_files(&path, &mut extra_rs, &mut visited_dirs, &mut violations);
                    for file in extra_rs {
                        violations.push(format!(
                            "{}: Rust files under `{}/` are banned; use YAML specs instead",
                            file.display(),
                            name_str
                        ));
                    }
                }
            } else if name_str == "Cargo.toml" {
                if let Ok(toml_src) = fs::read_to_string(&path) {
                    check_cargo_toml(&path, &toml_src, &mut violations);
                }
            } else if name_str == "build.rs" {
                to_check.push(path);
            } else if name_str.ends_with(".rs") {
                violations.push(format!(
                    "{}: Rust files outside `src/` (other than `build.rs`) are banned",
                    path.display()
                ));
            }
        }
    }
    to_check.sort();

    for file in &to_check {
        let content = fs::read_to_string(file)
            .unwrap_or_else(|e| panic!("failed to read {}: {}", file.display(), e));
        check_source(file, &content, &mut violations);
    }

    let res = if violations.is_empty() { Ok(()) } else { Err(violations) };
    (res, visited_dirs, to_check)
}

#[derive(Debug, PartialEq)]
enum TomlTok {
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Eq,
    Dot,
    Comma,
    Newline,
    Atom(String),
}

enum TomlVal {
    Scalar(String),
    Table(Vec<(Vec<String>, TomlVal, usize)>),
    Array(Vec<(TomlVal, usize)>),
}

fn parse_toml_unicode_escape(bytes: &[u8], start: usize, digits: usize) -> Option<(char, usize)> {
    let end = start + digits;
    if end > bytes.len() {
        return None;
    }
    let hex_str = std::str::from_utf8(&bytes[start..end]).ok()?;
    let code = u32::from_str_radix(hex_str, 16).ok()?;
    let ch = char::from_u32(code)?;
    Some((ch, end))
}

fn parse_toml_basic_string(input: &str, start: usize, multiline: bool, line_no: &mut usize) -> (String, usize) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = if multiline { start + 3 } else { start + 1 };
    if multiline {
        if bytes.get(i) == Some(&b'\r') && bytes.get(i + 1) == Some(&b'\n') {
            *line_no += 1;
            i += 2;
        } else if bytes.get(i) == Some(&b'\n') {
            *line_no += 1;
            i += 1;
        }
    }
    let mut out = String::new();
    while i < len {
        if multiline && bytes[i] == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
            let mut end = i + 3;
            while end < len && bytes[end] == b'"' && end - (i + 3) < 2 {
                out.push('"');
                end += 1;
            }
            return (out, end);
        }
        if !multiline && bytes[i] == b'"' {
            return (out, i + 1);
        }
        if bytes[i] == b'\\' {
            i += 1;
            if i >= len {
                break;
            }
            match bytes[i] {
                b'b' => { out.push('\u{0008}'); i += 1; }
                b't' => { out.push('\t'); i += 1; }
                b'n' => { out.push('\n'); i += 1; }
                b'f' => { out.push('\u{000C}'); i += 1; }
                b'r' => { out.push('\r'); i += 1; }
                b'"' => { out.push('"'); i += 1; }
                b'\\' => { out.push('\\'); i += 1; }
                b'e' => { out.push('\u{001B}'); i += 1; }
                b'x' => {
                    if let Some((ch, next)) = parse_toml_unicode_escape(bytes, i + 1, 2) {
                        out.push(ch);
                        i = next;
                    } else {
                        i += 1;
                    }
                }
                b'u' => {
                    if let Some((ch, next)) = parse_toml_unicode_escape(bytes, i + 1, 4) {
                        out.push(ch);
                        i = next;
                    } else {
                        i += 1;
                    }
                }
                b'U' => {
                    if let Some((ch, next)) = parse_toml_unicode_escape(bytes, i + 1, 8) {
                        out.push(ch);
                        i = next;
                    } else {
                        i += 1;
                    }
                }
                b' ' | b'\t' | b'\r' | b'\n' if multiline => {
                    while i < len && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                        if bytes[i] == b'\n' {
                            *line_no += 1;
                        }
                        i += 1;
                    }
                }
                other => {
                    out.push(other as char);
                    i += 1;
                }
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        if ch == '\n' {
            *line_no += 1;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, len)
}

fn parse_toml_literal_string(input: &str, start: usize, multiline: bool, line_no: &mut usize) -> (String, usize) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = if multiline { start + 3 } else { start + 1 };
    if multiline {
        if bytes.get(i) == Some(&b'\r') && bytes.get(i + 1) == Some(&b'\n') {
            *line_no += 1;
            i += 2;
        } else if bytes.get(i) == Some(&b'\n') {
            *line_no += 1;
            i += 1;
        }
    }
    let mut out = String::new();
    while i < len {
        if multiline && bytes[i] == b'\'' && bytes.get(i + 1) == Some(&b'\'') && bytes.get(i + 2) == Some(&b'\'') {
            let mut end = i + 3;
            while end < len && bytes[end] == b'\'' && end - (i + 3) < 2 {
                out.push('\'');
                end += 1;
            }
            return (out, end);
        }
        if !multiline && bytes[i] == b'\'' {
            return (out, i + 1);
        }
        let ch = input[i..].chars().next().unwrap();
        if ch == '\n' {
            *line_no += 1;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, len)
}

fn tokenize_toml(input: &str) -> Vec<(TomlTok, usize)> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut toks = Vec::new();
    let mut i = 0usize;
    let mut line_no = 1usize;
    while i < len {
        match bytes[i] {
            b' ' | b'\t' | b'\r' => { i += 1; }
            b'\n' => {
                toks.push((TomlTok::Newline, line_no));
                line_no += 1;
                i += 1;
            }
            b'#' => {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'[' => { toks.push((TomlTok::LBracket, line_no)); i += 1; }
            b']' => { toks.push((TomlTok::RBracket, line_no)); i += 1; }
            b'{' => { toks.push((TomlTok::LBrace, line_no)); i += 1; }
            b'}' => { toks.push((TomlTok::RBrace, line_no)); i += 1; }
            b'=' => { toks.push((TomlTok::Eq, line_no)); i += 1; }
            b'.' => { toks.push((TomlTok::Dot, line_no)); i += 1; }
            b',' => { toks.push((TomlTok::Comma, line_no)); i += 1; }
            b'"' => {
                let tok_line = line_no;
                let multiline = bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"');
                let (s, next) = parse_toml_basic_string(input, i, multiline, &mut line_no);
                toks.push((TomlTok::Atom(s), tok_line));
                i = next;
            }
            b'\'' => {
                let tok_line = line_no;
                let multiline = bytes.get(i + 1) == Some(&b'\'') && bytes.get(i + 2) == Some(&b'\'');
                let (s, next) = parse_toml_literal_string(input, i, multiline, &mut line_no);
                toks.push((TomlTok::Atom(s), tok_line));
                i = next;
            }
            _ => {
                let tok_line = line_no;
                let start = i;
                while i < len
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'#' | b'[' | b']' | b'{' | b'}' | b'=' | b'.' | b',' | b'"' | b'\''
                    )
                {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
                toks.push((TomlTok::Atom(input[start..i].to_string()), tok_line));
            }
        }
    }
    toks
}

fn skip_toml_newlines(toks: &[(TomlTok, usize)], pos: &mut usize) {
    while *pos < toks.len() && toks[*pos].0 == TomlTok::Newline {
        *pos += 1;
    }
}

fn parse_toml_dotted_key(toks: &[(TomlTok, usize)], pos: &mut usize) -> Vec<String> {
    let mut parts = Vec::new();
    while *pos < toks.len() {
        match &toks[*pos].0 {
            TomlTok::Atom(s) => {
                parts.push(s.clone());
                *pos += 1;
                if *pos < toks.len() && toks[*pos].0 == TomlTok::Dot {
                    *pos += 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    parts
}

fn parse_toml_value(
    path: &Path,
    toks: &[(TomlTok, usize)],
    pos: &mut usize,
    depth: usize,
    violations: &mut Vec<String>,
) -> Option<(TomlVal, usize)> {
    if *pos >= toks.len() {
        return None;
    }
    let line_no = toks[*pos].1;
    if depth > 32 {
        violations.push(format!(
            "{}:{}: Cargo.toml nesting depth exceeded limit",
            path.display(),
            line_no
        ));
        *pos = toks.len();
        return None;
    }
    match &toks[*pos].0 {
        TomlTok::Atom(s) => {
            let mut val = s.clone();
            *pos += 1;
            while *pos + 1 < toks.len() && toks[*pos].0 == TomlTok::Dot {
                if let TomlTok::Atom(part) = &toks[*pos + 1].0 {
                    val.push('.');
                    val.push_str(part);
                    *pos += 2;
                } else {
                    break;
                }
            }
            Some((TomlVal::Scalar(val), line_no))
        }
        TomlTok::LBracket => {
            *pos += 1;
            let mut items = Vec::new();
            let mut closed = false;
            loop {
                skip_toml_newlines(toks, pos);
                if *pos >= toks.len() {
                    break;
                }
                if toks[*pos].0 == TomlTok::RBracket {
                    *pos += 1;
                    closed = true;
                    break;
                }
                if let Some(item) = parse_toml_value(path, toks, pos, depth + 1, violations) {
                    items.push(item);
                } else {
                    violations.push(format!(
                        "{}:{}: malformed Cargo.toml array value",
                        path.display(),
                        toks.get(*pos).map(|t| t.1).unwrap_or(line_no)
                    ));
                    *pos = toks.len();
                    return None;
                }
                skip_toml_newlines(toks, pos);
                if *pos < toks.len() && toks[*pos].0 == TomlTok::Comma {
                    *pos += 1;
                }
            }
            if !closed {
                violations.push(format!(
                    "{}:{}: unclosed `[` in Cargo.toml",
                    path.display(),
                    line_no
                ));
            }
            Some((TomlVal::Array(items), line_no))
        }
        TomlTok::LBrace => {
            *pos += 1;
            let mut entries = Vec::new();
            let mut closed = false;
            loop {
                skip_toml_newlines(toks, pos);
                if *pos >= toks.len() {
                    break;
                }
                if toks[*pos].0 == TomlTok::RBrace {
                    *pos += 1;
                    closed = true;
                    break;
                }
                let entry_line = toks[*pos].1;
                let key = parse_toml_dotted_key(toks, pos);
                if key.is_empty() {
                    violations.push(format!(
                        "{}:{}: malformed Cargo.toml inline table key",
                        path.display(),
                        entry_line
                    ));
                    *pos = toks.len();
                    return None;
                }
                if *pos < toks.len() && toks[*pos].0 == TomlTok::Eq {
                    *pos += 1;
                    if let Some((v, v_line)) = parse_toml_value(path, toks, pos, depth + 1, violations) {
                        entries.push((key, v, v_line));
                    } else {
                        return None;
                    }
                } else {
                    violations.push(format!(
                        "{}:{}: expected `=` in Cargo.toml inline table",
                        path.display(),
                        entry_line
                    ));
                    *pos = toks.len();
                    return None;
                }
                skip_toml_newlines(toks, pos);
                if *pos < toks.len() && toks[*pos].0 == TomlTok::Comma {
                    *pos += 1;
                }
            }
            if !closed {
                violations.push(format!(
                    "{}:{}: unclosed `{{` in Cargo.toml",
                    path.display(),
                    line_no
                ));
            }
            Some((TomlVal::Table(entries), line_no))
        }
        _ => None,
    }
}

fn validate_cargo_target_path(path: &Path, line_no: usize, p: &str, violations: &mut Vec<String>) {
    let file_name = p.rsplit('/').next().unwrap_or("");
    if !p.starts_with("src/")
        || !p.ends_with(".rs")
        || p.contains("..")
        || p.contains('\\')
        || file_name == ".rs"
        || file_name.starts_with('.')
    {
        violations.push(format!(
            "{}:{}: Cargo target `path` must be a `.rs` file inside `src/` (`{}`)",
            path.display(),
            line_no,
            p
        ));
    }
}

fn inspect_cargo_kv(path: &Path, full_key: &[String], val: &TomlVal, line_no: usize, violations: &mut Vec<String>) {
    let top = full_key.first().map(String::as_str).unwrap_or("");
    if matches!(top, "test" | "bench" | "example") {
        violations.push(format!(
            "{}:{}: banned Cargo target key `{}`",
            path.display(),
            line_no,
            full_key.join(".")
        ));
    }
    if full_key.len() == 2 && matches!(full_key[0].as_str(), "package" | "project") && full_key[1] == "build" {
        violations.push(format!(
            "{}:{}: custom `package.build` script overrides are banned",
            path.display(),
            line_no
        ));
    }
    if full_key.len() == 2 && matches!(full_key[0].as_str(), "lib" | "bin") && full_key[1] == "path" {
        match val {
            TomlVal::Scalar(p) => validate_cargo_target_path(path, line_no, p, violations),
            _ => validate_cargo_target_path(path, line_no, "", violations),
        }
    }
    match val {
        TomlVal::Table(entries) => {
            for (sub_k, sub_v, sub_line) in entries {
                let mut child_key = full_key.to_vec();
                child_key.extend(sub_k.iter().cloned());
                inspect_cargo_kv(path, &child_key, sub_v, *sub_line, violations);
            }
        }
        TomlVal::Array(items) => {
            for (item, item_line) in items {
                inspect_cargo_kv(path, full_key, item, *item_line, violations);
            }
        }
        TomlVal::Scalar(_) => {}
    }
}

fn check_cargo_toml(path: &Path, content: &str, violations: &mut Vec<String>) {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let toks = tokenize_toml(content);
    let mut pos = 0usize;
    let mut current_section: Vec<String> = Vec::new();
    while pos < toks.len() {
        skip_toml_newlines(&toks, &mut pos);
        if pos >= toks.len() {
            break;
        }
        if toks[pos].0 == TomlTok::LBracket {
            let line_no = toks[pos].1;
            pos += 1;
            let is_array_table = pos < toks.len() && toks[pos].0 == TomlTok::LBracket;
            if is_array_table {
                pos += 1;
            }
            let header = parse_toml_dotted_key(&toks, &mut pos);
            while pos < toks.len() && toks[pos].0 != TomlTok::Newline {
                pos += 1;
            }
            let first = header.first().map(String::as_str).unwrap_or("");
            if matches!(first, "test" | "bench" | "example") {
                violations.push(format!(
                    "{}:{}: banned Cargo target table `[{}]`",
                    path.display(),
                    line_no,
                    header.join(".")
                ));
            }
            current_section = header;
            continue;
        }
        let line_no = toks[pos].1;
        let key = parse_toml_dotted_key(&toks, &mut pos);
        if key.is_empty() {
            pos += 1;
            continue;
        }
        if pos < toks.len() && toks[pos].0 == TomlTok::Eq {
            pos += 1;
            let mut full_key = current_section.clone();
            full_key.extend(key);
            if let Some((val, v_line)) = parse_toml_value(path, &toks, &mut pos, 0, violations) {
                inspect_cargo_kv(path, &full_key, &val, v_line, violations);
            } else {
                inspect_cargo_kv(path, &full_key, &TomlVal::Scalar(String::new()), line_no, violations);
            }
        } else {
            while pos < toks.len() && toks[pos].0 != TomlTok::Newline {
                pos += 1;
            }
        }
    }
}

fn collect_rs_files(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
    violations: &mut Vec<String>,
) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read directory {}: {}", dir.display(), e));
    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(e) => {
                violations.push(format!("{}: failed reading directory entry: {}", dir.display(), e));
                continue;
            }
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                violations.push(format!("{}: failed reading metadata: {}", path.display(), e));
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            violations.push(format!("{}: symlinks in crate source tree are banned", path.display()));
            continue;
        }
        if meta.is_dir() {
            dirs.push(path.clone());
            collect_rs_files(&path, out, dirs, violations);
        } else if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".rs")) {
            out.push(path);
        }
    }
}

pub fn check_source(file: &Path, source: &str, violations: &mut Vec<String>) {
    let source = source.strip_prefix('\u{FEFF}').unwrap_or(source);
    if let Some(after_shebang) = source.strip_prefix("#!") {
        let next = skip_rust_ws(after_shebang, 0);
        if after_shebang.as_bytes().get(next) != Some(&b'[') {
            violations.push(format!(
                "{}:1: Rust shebang comments (`#! ...`) are banned",
                file.display()
            ));
        }
    }
    let sanitized = strip_literals_and_check_comments(file, source, violations);
    let is_build_rs = file.file_name().and_then(|n| n.to_str()) == Some("build.rs");

    let bytes = sanitized.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let is_raw_ident = i > 0
                && bytes[i - 1] == b'r'
                && !is_preceded_by_ident_char(&sanitized, i - 1)
                && sanitized[i + 1..].chars().next().is_some_and(|c| {
                    c.is_alphabetic() || c == '_' || (!c.is_ascii() && !is_rust_whitespace(c) && c != '\u{FEFF}')
                });
            if is_raw_ident {
                i += 1;
                continue;
            }
            let start = i;
            let mut j = skip_rust_ws(&sanitized, i + 1);
            if j < bytes.len() && bytes[j] == b'!' {
                j = skip_rust_ws(&sanitized, j + 1);
            }
            if j < bytes.len() && bytes[j] == b'[' {
                let mut depth = 0usize;
                while j < bytes.len() {
                    if bytes[j] == b'[' {
                        depth += 1;
                    } else if bytes[j] == b']' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
                let attr = &sanitized[start..j];
                let no_ws: String = attr.chars().filter(|c| !is_rust_whitespace(*c)).collect();
                if has_banned_test_attribute(&no_ws) {
                    let line_no = sanitized[..start].bytes().filter(|&b| b == b'\n').count() + 1;
                    violations.push(format!(
                        "{}:{}: banned Rust test attribute detected (`{}`)",
                        file.display(),
                        line_no,
                        attr.lines().next().unwrap_or(attr).trim()
                    ));
                } else if has_banned_doc_attribute(&no_ws) {
                    let line_no = sanitized[..start].bytes().filter(|&b| b == b'\n').count() + 1;
                    violations.push(format!(
                        "{}:{}: banned Rust doc attribute detected (`{}`)",
                        file.display(),
                        line_no,
                        attr.lines().next().unwrap_or(attr).trim()
                    ));
                } else if is_banned_path_attribute(&no_ws, is_build_rs, &source[start..j]) {
                    let line_no = sanitized[..start].bytes().filter(|&b| b == b'\n').count() + 1;
                    violations.push(format!(
                        "{}:{}: banned `#[path = ...]` module redirection attribute detected",
                        file.display(),
                        line_no
                    ));
                } else if is_banned_macro_attr(&no_ws, &sanitized) {
                    let line_no = sanitized[..start].bytes().filter(|&b| b == b'\n').count() + 1;
                    violations.push(format!(
                        "{}:{}: banned macro-generated attribute detected (`{}`)",
                        file.display(),
                        line_no,
                        attr.lines().next().unwrap_or(attr).trim()
                    ));
                }
                i += 1;
                continue;
            }
            let line_no = sanitized[..start].bytes().filter(|&b| b == b'\n').count() + 1;
            violations.push(format!(
                "{}:{}: banned standalone `#` token outside attribute or raw identifier",
                file.display(),
                line_no
            ));
            i += 1;
            continue;
        }
        i += 1;
    }

    check_banned_test_modules(file, &sanitized, violations);
    if is_build_rs {
        check_banned_build_rs_mods(file, source, &sanitized, violations);
    }
    check_banned_include_macros(file, &sanitized, violations);
    check_banned_macro_invocations(file, &sanitized, violations);
    check_banned_use_imports(file, &sanitized, violations);
}

fn check_banned_build_rs_mods(file: &Path, source: &str, sanitized: &str, violations: &mut Vec<String>) {
    let bytes = sanitized.as_bytes();
    let mut i = 0usize;
    let mut line_no = 1usize;
    while i < bytes.len() {
        let ch = sanitized[i..].chars().next().unwrap();
        if ch == '\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        if is_ident_continue(ch) {
            let start = i;
            let tok_line = line_no;
            while i < bytes.len() {
                let c = sanitized[i..].chars().next().unwrap();
                if is_ident_continue(c) {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            if &sanitized[start..i] == "mod" && !(start >= 2 && &sanitized[start - 2..start] == "r#") {
                let compact_before: String = source[..start].chars().filter(|c| !is_rust_whitespace(*c)).collect();
                let mut after = skip_rust_ws(sanitized, i);
                while after < bytes.len() {
                    let c = sanitized[after..].chars().next().unwrap();
                    if is_ident_continue(c) {
                        after += c.len_utf8();
                    } else {
                        break;
                    }
                }
                let after_ident = skip_rust_ws(sanitized, after);
                let is_allowed_enforcer_mod = compact_before.ends_with("#[path=\"src/lib.rs\"]")
                    && bytes.get(after_ident) == Some(&b';');
                if !is_allowed_enforcer_mod {
                    violations.push(format!(
                        "{}:{}: external `mod` declarations in `build.rs` are banned",
                        file.display(),
                        tok_line
                    ));
                }
            }
        } else {
            i += ch.len_utf8();
        }
    }
}

fn is_pure_attr_meta_passthrough(compact: &str, var_name: &str) -> bool {
    let needle = format!("${}:", var_name);
    let mut found_meta_attr_capture = false;
    let mut search_from = 0usize;
    while let Some(rel) = compact[search_from..].find(&needle) {
        let pos = search_from + rel;
        let prefix = &compact[..pos];
        let after = &compact[pos + needle.len()..];
        let is_attr_meta = (prefix.ends_with("#[") || prefix.ends_with("#![")) && after.starts_with("meta]");
        if !is_attr_meta {
            return false;
        }
        found_meta_attr_capture = true;
        search_from = pos + needle.len();
    }
    found_meta_attr_capture
}

fn is_banned_macro_attr(no_ws: &str, sanitized: &str) -> bool {
    let inner = no_ws
        .strip_prefix("#![")
        .or_else(|| no_ws.strip_prefix("#["))
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    if !inner.contains('$') {
        return false;
    }
    let Some(after_dollar) = inner.strip_prefix('$') else {
        return true;
    };
    let ident_len = after_dollar.chars().take_while(|c| is_ident_continue(*c)).map(char::len_utf8).sum::<usize>();
    if ident_len == 0 {
        return true;
    }
    let var_name = &after_dollar[..ident_len];
    let rest = &after_dollar[ident_len..];
    if rest == ":meta" {
        return false;
    }
    if rest.is_empty() {
        let compact: String = sanitized.chars().filter(|c| !is_rust_whitespace(*c)).collect();
        return !is_pure_attr_meta_passthrough(&compact, var_name);
    }
    true
}

fn read_ident_at(input: &str, start: usize) -> Option<&str> {
    if start >= input.len() {
        return None;
    }
    if input.as_bytes().get(start) == Some(&b'r') && input.as_bytes().get(start + 1) == Some(&b'#') {
        let end = try_consume_raw_ident(input, start)?;
        return Some(&input[start + 2..end]);
    }
    let mut j = start;
    while j < input.len() {
        let c = input[j..].chars().next().unwrap();
        if is_ident_continue(c) {
            j += c.len_utf8();
        } else {
            break;
        }
    }
    (j > start).then_some(&input[start..j])
}

fn is_pure_unseparated_tt_passthrough(compact: &str, var_name: &str) -> bool {
    let needle = format!("${}:", var_name);
    let mut found = false;
    let mut search_from = 0usize;
    while let Some(rel) = compact[search_from..].find(&needle) {
        let pos = search_from + rel;
        let prefix = &compact[..pos];
        let after = &compact[pos + needle.len()..];
        let is_braced_unsep_tt =
            prefix.ends_with("{$(") && (after.starts_with("tt)*}") || after.starts_with("tt)+}"));
        if !is_braced_unsep_tt {
            return false;
        }
        found = true;
        search_from = pos + needle.len();
    }
    found
}

fn check_banned_macro_invocations(file: &Path, sanitized: &str, violations: &mut Vec<String>) {
    let bytes = sanitized.as_bytes();
    let mut compact_cache: Option<String> = None;
    let mut i = 0usize;
    let mut line_no = 1usize;
    while i < bytes.len() {
        let ch = sanitized[i..].chars().next().unwrap();
        if ch == '\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'$' {
            let tok_line = line_no;
            let mut j = skip_rust_ws(sanitized, i + 1);
            if j < bytes.len() && bytes[j] == b'(' {
                let inner_start = j + 1;
                let mut depth = 0usize;
                while j < bytes.len() {
                    if bytes[j] == b'(' {
                        depth += 1;
                    } else if bytes[j] == b')' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
                let inner_end = j.saturating_sub(1);
                j = skip_rust_ws(sanitized, j);
                let mut has_comma_sep = false;
                if bytes.get(j) == Some(&b',') {
                    has_comma_sep = true;
                    j = skip_rust_ws(sanitized, j + 1);
                }
                let is_valid_op = match bytes.get(j) {
                    Some(b'*' | b'+') => bytes.get(j + 1) != Some(&b'='),
                    Some(b'?') => !has_comma_sep,
                    _ => false,
                };
                if !is_valid_op {
                    violations.push(format!(
                        "{}:{}: banned macro repetition separator or syntax detected",
                        file.display(),
                        tok_line
                    ));
                } else {
                    if inner_end >= inner_start {
                        let inner_compact: String = sanitized[inner_start..inner_end]
                            .chars()
                            .filter(|c| !is_rust_whitespace(*c))
                            .collect();
                        let nested_boundary = (inner_compact.starts_with("$(") && !inner_compact.starts_with("$(#["))
                            || inner_compact.ends_with(")*")
                            || inner_compact.ends_with(")+")
                            || inner_compact.ends_with(")?");
                        if nested_boundary {
                            violations.push(format!(
                                "{}:{}: banned nested macro repetition token splicer detected",
                                file.display(),
                                tok_line
                            ));
                        }
                        if !has_comma_sep && matches!(bytes.get(j), Some(b'*' | b'+')) {
                            if let Some(var_name) = inner_compact.strip_prefix('$') {
                                if !var_name.is_empty() && var_name.chars().all(is_ident_continue) {
                                    let prev_non_ws = sanitized[..i].chars().rev().find(|c| !is_rust_whitespace(*c));
                                    let next_after_op = skip_rust_ws(sanitized, j + 1);
                                    let enclosed_in_braces =
                                        prev_non_ws == Some('{') && bytes.get(next_after_op) == Some(&b'}');
                                    let compact = compact_cache.get_or_insert_with(|| {
                                        sanitized.chars().filter(|c| !is_rust_whitespace(*c)).collect()
                                    });
                                    if !enclosed_in_braces || !is_pure_unseparated_tt_passthrough(compact, var_name) {
                                        violations.push(format!(
                                            "{}:{}: banned separator-dropping macro repetition (`$(${})*`) detected",
                                            file.display(),
                                            tok_line,
                                            var_name
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    j += 1;
                }
                let next = skip_rust_ws(sanitized, j);
                let next_is_colon_dollar = bytes.get(next) == Some(&b':')
                    && bytes.get(next + 1) == Some(&b':')
                    && bytes.get(skip_rust_ws(sanitized, next + 2)) == Some(&b'$');
                let next_is_test_mod = matches!(read_ident_at(sanitized, next), Some("test" | "tests"));
                if matches!(bytes.get(next), Some(b'!' | b'$' | b'[')) || next_is_colon_dollar || next_is_test_mod {
                    violations.push(format!(
                        "{}:{}: banned dynamic macro invocation syntax detected",
                        file.display(),
                        tok_line
                    ));
                }
            } else if bytes.get(j) == Some(&b'r') && bytes.get(j + 1) == Some(&b'#') {
                violations.push(format!(
                    "{}:{}: banned raw-identifier macro metavariable (`$r#...`) detected",
                    file.display(),
                    tok_line
                ));
            } else {
                let ident_start = j;
                while j < bytes.len() {
                    let c = sanitized[j..].chars().next().unwrap();
                    if is_ident_continue(c) {
                        j += c.len_utf8();
                    } else {
                        break;
                    }
                }
                if j == ident_start {
                    violations.push(format!(
                        "{}:{}: banned standalone `$` token detected",
                        file.display(),
                        tok_line
                    ));
                } else {
                    let var_name = &sanitized[ident_start..j];
                    let next = skip_rust_ws(sanitized, j);
                    let next_is_colon_dollar = var_name != "crate"
                        && bytes.get(next) == Some(&b':')
                        && bytes.get(next + 1) == Some(&b':')
                        && bytes.get(skip_rust_ws(sanitized, next + 2)) == Some(&b'$');
                    if bytes.get(next) == Some(&b'!') {
                        violations.push(format!(
                            "{}:{}: banned dynamic macro invocation (`${}!`) detected",
                            file.display(),
                            tok_line,
                            var_name
                        ));
                    } else if bytes.get(next) == Some(&b'$') || next_is_colon_dollar {
                        violations.push(format!(
                            "{}:{}: banned adjacent dynamic macro metavariables (`${} $...`) detected",
                            file.display(),
                            tok_line,
                            var_name
                        ));
                    } else if bytes.get(next) == Some(&b'[') {
                        violations.push(format!(
                            "{}:{}: banned macro-synthesized bracket attribute (`${} [...]`) detected",
                            file.display(),
                            tok_line,
                            var_name
                        ));
                    } else if matches!(read_ident_at(sanitized, next), Some("test" | "tests")) {
                        violations.push(format!(
                            "{}:{}: banned macro-synthesized test module (`${} test(s)`) detected",
                            file.display(),
                            tok_line,
                            var_name
                        ));
                    }
                }
            }
            i += 1;
        } else {
            i += ch.len_utf8();
        }
    }
}

fn is_banned_path_attribute(no_ws: &str, is_build_rs: bool, raw_attr: &str) -> bool {
    let normalized = no_ws.replace("r#", "");
    let inner = normalized
        .strip_prefix("#![")
        .or_else(|| normalized.strip_prefix("#["))
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    let head = inner.split(['(', '[', '{', '=']).next().unwrap_or("");
    let head_leaf = head.rsplit("::").next().unwrap_or(head);
    if head_leaf == "cfg_attr" {
        if let Some(args) = inner.split_once('(').map(|(_, r)| r).and_then(|r| r.strip_suffix(')')) {
            if args.contains(",path=") || args.contains("::path=") {
                return true;
            }
        }
        return false;
    }
    if head_leaf != "path" || !inner.contains('=') {
        return false;
    }
    if is_build_rs {
        let compact_raw: String = raw_attr.chars().filter(|c| !is_rust_whitespace(*c)).collect();
        if compact_raw == "#[path=\"src/lib.rs\"]" {
            return false;
        }
    }
    true
}

fn check_banned_use_imports(file: &Path, sanitized: &str, violations: &mut Vec<String>) {
    let bytes = sanitized.as_bytes();
    let mut i = 0usize;
    let mut line_no = 1usize;
    let mut delim_stack: Vec<bool> = Vec::new();
    let mut pending_macro_delim: Option<usize> = None;
    while i < bytes.len() {
        let ch = sanitized[i..].chars().next().unwrap();
        if ch == '\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        match ch {
            '(' | '[' | '{' => {
                delim_stack.push(pending_macro_delim == Some(i));
                if pending_macro_delim == Some(i) {
                    pending_macro_delim = None;
                }
                i += 1;
                continue;
            }
            ')' | ']' | '}' => {
                delim_stack.pop();
                i += 1;
                continue;
            }
            _ => {}
        }
        if is_ident_continue(ch) {
            let start = i;
            let tok_line = line_no;
            while i < bytes.len() {
                let c = sanitized[i..].chars().next().unwrap();
                if is_ident_continue(c) {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            let tok = &sanitized[start..i];
            let after_tok = skip_rust_ws(sanitized, i);
            if bytes.get(after_tok) == Some(&b'!') {
                let after_bang = skip_rust_ws(sanitized, after_tok + 1);
                if matches!(bytes.get(after_bang), Some(b'(' | b'[' | b'{')) {
                    pending_macro_delim = Some(after_bang);
                }
            }
            if tok == "use" && !(start >= 2 && &sanitized[start - 2..start] == "r#") {
                let next = after_tok;
                let in_macro_call = delim_stack.iter().any(|&m| m);
                let valid_use_start = next < bytes.len()
                    && ((next > i && sanitized[next..].chars().next().is_some_and(is_ident_continue))
                        || matches!(bytes[next], b':' | b'{'));
                if !valid_use_start || in_macro_call {
                    violations.push(format!(
                        "{}:{}: banned macro-smuggled `use` keyword detected",
                        file.display(),
                        tok_line
                    ));
                } else {
                    let mut end = next;
                    while end < bytes.len() && bytes[end] != b';' {
                        end += 1;
                    }
                    let stmt = sanitized[next..end].replace("r#", "");
                    if stmt.contains('$') {
                        violations.push(format!(
                            "{}:{}: banned dynamic macro `use` import detected (`use {}`)",
                            file.display(),
                            tok_line,
                            stmt.lines().next().unwrap_or("").trim()
                        ));
                    }
                    let tokens: Vec<&str> = stmt
                        .split(|c: char| !is_ident_continue(c))
                        .filter(|s| !s.is_empty())
                        .collect();
                    let has_banned_item = tokens.iter().any(|t| {
                        matches!(
                            *t,
                            "test" | "include" | "rstest" | "test_case" | "wasm_bindgen_test" | "proptest" | "quickcheck"
                        )
                    });
                    if has_banned_item && (stmt.contains("::") || tokens.contains(&"as")) {
                        violations.push(format!(
                            "{}:{}: banned test/include import detected (`use {}`)",
                            file.display(),
                            tok_line,
                            stmt.lines().next().unwrap_or("").trim()
                        ));
                    }
                }
            }
        } else {
            i += ch.len_utf8();
        }
    }

    let mut seg_start = 0usize;
    let mut seg_line = 1usize;
    for (idx, b) in bytes.iter().enumerate() {
        if *b == b';' || idx + 1 == bytes.len() {
            let end = if *b == b';' { idx } else { bytes.len() };
            let seg = sanitized[seg_start..end].replace("r#", "");
            if seg.contains("::") {
                let compact_seg: String = seg.chars().filter(|c| !is_rust_whitespace(*c)).collect();
                let tokens: Vec<&str> = seg
                    .split(|c: char| !is_ident_continue(c))
                    .filter(|s| !s.is_empty())
                    .collect();
                let has_banned_item = tokens.iter().any(|t| {
                    matches!(
                        *t,
                        "test" | "include" | "rstest" | "test_case" | "wasm_bindgen_test" | "proptest" | "quickcheck"
                    )
                });
                let has_as = tokens.contains(&"as");
                let has_dollar = seg.contains('$');
                let has_braced_dollar_import = compact_seg.contains("::{") && has_dollar;
                if (has_banned_item && has_as) || (has_dollar && (has_as || has_banned_item)) || has_braced_dollar_import {
                    violations.push(format!(
                        "{}:{}: banned aliased/macro test or include path detected",
                        file.display(),
                        seg_line
                    ));
                }
            }
            seg_line += sanitized[seg_start..=idx].bytes().filter(|&x| x == b'\n').count();
            seg_start = idx + 1;
        }
    }
}

fn has_banned_test_attribute(no_ws: &str) -> bool {
    let normalized = no_ws.replace("r#", "");
    let inner = normalized
        .strip_prefix("#![")
        .or_else(|| normalized.strip_prefix("#["))
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    if inner.is_empty() {
        return false;
    }
    let head = inner.split(['(', '[', '{', '=']).next().unwrap_or(inner);
    let head_leaf = head.rsplit("::").next().unwrap_or(head);
    if matches!(
        head_leaf,
        "test" | "rstest" | "test_case" | "wasm_bindgen_test" | "proptest" | "quickcheck"
    ) {
        return true;
    }
    if matches!(head_leaf, "cfg" | "cfg_attr") {
        let tokens: Vec<&str> = inner
            .split(|c: char| !is_ident_continue(c))
            .filter(|s| !s.is_empty())
            .collect();
        if tokens.iter().skip(1).any(|&t| {
            matches!(
                t,
                "test" | "rstest" | "test_case" | "wasm_bindgen_test" | "proptest" | "quickcheck"
            )
        }) {
            return true;
        }
    }
    false
}

fn has_banned_doc_attribute(no_ws: &str) -> bool {
    let normalized = no_ws.replace("r#", "");
    let inner = normalized
        .strip_prefix("#![")
        .or_else(|| normalized.strip_prefix("#["))
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    if inner.is_empty() {
        return false;
    }
    let head = inner.split(['(', '[', '{', '=']).next().unwrap_or(inner);
    let head_leaf = head.rsplit("::").next().unwrap_or(head);
    if head_leaf == "doc" {
        return true;
    }
    if matches!(head_leaf, "cfg" | "cfg_attr") {
        let tokens: Vec<&str> = inner
            .split(|c: char| !is_ident_continue(c))
            .filter(|s| !s.is_empty())
            .collect();
        if tokens.iter().skip(1).any(|&t| t == "doc") {
            return true;
        }
    }
    false
}

fn check_banned_include_macros(file: &Path, sanitized: &str, violations: &mut Vec<String>) {
    let bytes = sanitized.as_bytes();
    let mut i = 0usize;
    let mut line_no = 1usize;
    let mut delim_stack: Vec<bool> = Vec::new();
    let mut pending_macro_delim: Option<usize> = None;
    while i < bytes.len() {
        let ch = sanitized[i..].chars().next().unwrap();
        if ch == '\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        match ch {
            '(' | '[' | '{' => {
                delim_stack.push(pending_macro_delim == Some(i));
                if pending_macro_delim == Some(i) {
                    pending_macro_delim = None;
                }
                i += 1;
                continue;
            }
            ')' | ']' | '}' => {
                delim_stack.pop();
                i += 1;
                continue;
            }
            _ => {}
        }
        if is_ident_continue(ch) {
            let start = i;
            let tok_line = line_no;
            while i < bytes.len() {
                let c = sanitized[i..].chars().next().unwrap();
                if is_ident_continue(c) {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            let tok = &sanitized[start..i];
            let after_tok = skip_rust_ws(sanitized, i);
            if bytes.get(after_tok) == Some(&b'!') {
                let after_bang = skip_rust_ws(sanitized, after_tok + 1);
                if matches!(bytes.get(after_bang), Some(b'(' | b'[' | b'{')) {
                    pending_macro_delim = Some(after_bang);
                }
            }
            if tok == "include" {
                let next = after_tok;
                let in_macro_call = delim_stack.iter().any(|&m| m);
                if in_macro_call || matches!(bytes.get(next), Some(b'!' | b'$' | b',' | b')' | b']' | b'}')) {
                    violations.push(format!(
                        "{}:{}: banned `include!` macro detected",
                        file.display(),
                        tok_line
                    ));
                }
            }
        } else {
            i += ch.len_utf8();
        }
    }
}

fn check_banned_test_modules(file: &Path, sanitized: &str, violations: &mut Vec<String>) {
    let mut tokens: Vec<(&str, usize)> = Vec::new();
    let bytes = sanitized.as_bytes();
    let mut i = 0usize;
    let mut line_no = 1usize;
    let mut delim_stack: Vec<bool> = Vec::new();
    let mut pending_macro_delim: Option<usize> = None;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line_no += 1;
            i += 1;
            continue;
        }
        let ch = sanitized[i..].chars().next().unwrap();
        match ch {
            '(' | '[' | '{' => {
                delim_stack.push(pending_macro_delim == Some(i));
                if pending_macro_delim == Some(i) {
                    pending_macro_delim = None;
                }
                i += 1;
                continue;
            }
            ')' | ']' | '}' => {
                delim_stack.pop();
                i += 1;
                continue;
            }
            _ => {}
        }
        if is_ident_continue(ch) {
            let start = i;
            let tok_line = line_no;
            while i < bytes.len() {
                let c = sanitized[i..].chars().next().unwrap();
                if is_ident_continue(c) {
                    i += c.len_utf8();
                } else {
                    break;
                }
            }
            let tok = &sanitized[start..i];
            let after_tok = skip_rust_ws(sanitized, i);
            if bytes.get(after_tok) == Some(&b'!') {
                let after_bang = skip_rust_ws(sanitized, after_tok + 1);
                if matches!(bytes.get(after_bang), Some(b'(' | b'[' | b'{')) {
                    pending_macro_delim = Some(after_bang);
                }
            }
            if tok == "mod" && !(start >= 2 && &sanitized[start - 2..start] == "r#") {
                let next = after_tok;
                let in_macro_call = delim_stack.iter().any(|&m| m);
                if in_macro_call
                    || matches!(bytes.get(next), Some(b'$' | b',' | b';' | b')' | b']' | b'}' | b'*' | b'+' | b'?'))
                {
                    violations.push(format!(
                        "{}:{}: banned dynamic/smuggled macro `mod` declaration detected",
                        file.display(),
                        tok_line
                    ));
                }
            }
            if tok == "r" && bytes.get(i) == Some(&b'#') {
                let mut k = i + 1;
                let raw_start = k;
                while k < bytes.len() {
                    let c = sanitized[k..].chars().next().unwrap();
                    if is_ident_continue(c) {
                        k += c.len_utf8();
                    } else {
                        break;
                    }
                }
                if k > raw_start {
                    let after_raw = skip_rust_ws(sanitized, k);
                    if bytes.get(after_raw) == Some(&b'!') {
                        let after_bang = skip_rust_ws(sanitized, after_raw + 1);
                        if matches!(bytes.get(after_bang), Some(b'(' | b'[' | b'{')) {
                            pending_macro_delim = Some(after_bang);
                        }
                    }
                    tokens.push((&sanitized[raw_start..k], tok_line));
                    i = k;
                    continue;
                }
            }
            tokens.push((tok, tok_line));
        } else {
            i += ch.len_utf8();
        }
    }
    for pair in tokens.windows(2) {
        if pair[0].0 == "mod" && matches!(pair[1].0, "tests" | "test") {
            violations.push(format!(
                "{}:{}: banned Rust test module declaration detected (`mod {}`)",
                file.display(),
                pair[0].1,
                pair[1].0
            ));
        }
    }
}

fn push_masked(out: &mut String, byte: u8, line_no: &mut usize) {
    if byte == b'\n' {
        *line_no += 1;
        out.push('\n');
    } else {
        out.push(' ');
    }
}

fn push_spaces(out: &mut String, count: usize) {
    out.extend(std::iter::repeat(' ').take(count));
}

fn strip_literals_and_check_comments(
    file: &Path,
    input: &str,
    violations: &mut Vec<String>,
) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let (mut i, mut line_no) = (0, 1usize);

    while i < len {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            violations.push(format!(
                "{}:{}: banned code comment (`//`) detected",
                file.display(),
                line_no
            ));
            while i < len && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }

        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            violations.push(format!(
                "{}:{}: banned block code comment (`/* ... */`) detected",
                file.display(),
                line_no
            ));
            let mut depth = 1usize;
            push_spaces(&mut out, 2);
            i += 2;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    push_spaces(&mut out, 2);
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    push_spaces(&mut out, 2);
                    i += 2;
                } else {
                    push_masked(&mut out, bytes[i], &mut line_no);
                    i += 1;
                }
            }
            continue;
        }

        if bytes[i] == b'\'' {
            if let Some(next_i) = try_consume_char_literal(bytes, i) {
                let end_i = consume_literal_suffix(input, next_i);
                push_spaces(&mut out, end_i - i);
                i = end_i;
                continue;
            }
            if let Some(next_i) = try_consume_lifetime(input, i) {
                out.push_str(&input[i..next_i]);
                i = next_i;
                continue;
            }
        }

        if bytes[i] == b'r'
            && bytes.get(i + 1) == Some(&b'#')
            && !is_preceded_by_ident_char(input, i)
        {
            if let Some(next_i) = try_consume_raw_ident(input, i) {
                out.push_str(&input[i..next_i]);
                i = next_i;
                continue;
            }
        }

        if (bytes[i] == b'r' || ((bytes[i] == b'b' || bytes[i] == b'c') && bytes.get(i + 1) == Some(&b'r')))
            && !is_preceded_by_ident_char(input, i)
        {
            let start = i;
            let mut j = if bytes[i] == b'b' || bytes[i] == b'c' { i + 2 } else { i + 1 };
            let mut hashes = 0usize;
            while j < len && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                push_spaces(&mut out, j - start + 1);
                j += 1;
                while j < len {
                    if bytes[j] == b'"'
                        && j + hashes < len
                        && bytes[j + 1..=j + hashes].iter().all(|&b| b == b'#')
                    {
                        push_spaces(&mut out, hashes + 1);
                        j += hashes + 1;
                        break;
                    }
                    push_masked(&mut out, bytes[j], &mut line_no);
                    j += 1;
                }
                let end_j = consume_literal_suffix(input, j);
                push_spaces(&mut out, end_j - j);
                i = end_j;
                continue;
            }
        }

        if bytes[i] == b'"' {
            out.push(' ');
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    out.push(' ');
                    push_masked(&mut out, bytes[i + 1], &mut line_no);
                    i += 2;
                } else if bytes[i] == b'"' {
                    out.push(' ');
                    i += 1;
                    break;
                } else {
                    push_masked(&mut out, bytes[i], &mut line_no);
                    i += 1;
                }
            }
            let end_i = consume_literal_suffix(input, i);
            push_spaces(&mut out, end_i - i);
            i = end_i;
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        if ch == '\n' {
            line_no += 1;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn try_consume_char_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    if start + 2 >= len {
        return None;
    }
    if bytes[start + 1] == b'\\' {
        let esc = bytes[start + 2];
        if esc == b'u' && bytes.get(start + 3) == Some(&b'{') {
            let mut j = start + 4;
            while j < len && bytes[j] != b'}' {
                if bytes[j] == b'\n' || bytes[j] == b'\'' { return None; }
                j += 1;
            }
            return (bytes.get(j) == Some(&b'}') && bytes.get(j + 1) == Some(&b'\'')).then_some(j + 2);
        }
        if esc == b'x' {
            return (start + 5 < len && bytes[start + 5] == b'\'').then_some(start + 6);
        }
        return (start + 3 < len && esc != b'\n' && bytes[start + 3] == b'\'').then_some(start + 4);
    }
    let ch = std::str::from_utf8(&bytes[start + 1..]).ok()?.chars().next()?;
    if ch == '\n' || ch == '\'' {
        return None;
    }
    let end = start + 1 + ch.len_utf8();
    (bytes.get(end) == Some(&b'\'')).then_some(end + 1)
}

fn try_consume_raw_ident(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'r') || bytes.get(start + 1) != Some(&b'#') {
        return None;
    }
    let mut j = start + 2;
    let first = input[j..].chars().next()?;
    if !(first.is_alphabetic() || first == '_' || (!first.is_ascii() && !is_rust_whitespace(first))) {
        return None;
    }
    j += first.len_utf8();
    while j < bytes.len() {
        let ch = input[j..].chars().next()?;
        if is_ident_continue(ch) {
            j += ch.len_utf8();
        } else {
            break;
        }
    }
    Some(j)
}

fn try_consume_lifetime(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }
    let mut j = start + 1;
    if bytes.get(j) == Some(&b'r') && bytes.get(j + 1) == Some(&b'#') {
        if let Some(end) = try_consume_raw_ident(input, j) {
            return Some(end);
        }
    }
    let first = input[j..].chars().next()?;
    if !(first.is_alphabetic() || first == '_' || (!first.is_ascii() && !is_rust_whitespace(first))) {
        return None;
    }
    j += first.len_utf8();
    while j < bytes.len() {
        let ch = input[j..].chars().next()?;
        if is_ident_continue(ch) {
            j += ch.len_utf8();
        } else {
            break;
        }
    }
    Some(j)
}

fn consume_literal_suffix(input: &str, mut idx: usize) -> usize {
    while idx < input.len() {
        let ch = input[idx..].chars().next().unwrap();
        if is_ident_continue(ch) {
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    idx
}

fn is_preceded_by_ident_char(input: &str, idx: usize) -> bool {
    input[..idx]
        .chars()
        .next_back()
        .is_some_and(is_ident_continue)
}
