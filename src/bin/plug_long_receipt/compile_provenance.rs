// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Closed build-environment audit and direct `rustc` invocation capture for
//! `utils/build-release.sh`.
//!
//! Cargo can ignore `PATH` `rustc`, `RUSTFLAGS`, and host target triples due to
//! environment variables (`RUSTC`, `CARGO_BUILD_RUSTC`, `CARGO_ENCODED_RUSTFLAGS`,
//! `CARGO_TARGET_*_RUSTFLAGS`, `RUSTC_WRAPPER`, `CARGO_BUILD_TARGET`,
//! `CARGO_PROFILE_*`, `RUSTC_BOOTSTRAP`) or configuration files (`.cargo/config[.toml]`
//! in the project, any ancestor directory, or `$CARGO_HOME`).
//!
//! This module enforces a supported, auditable build environment before compilation,
//! wraps Cargo's workspace `rustc` invocations to observe the exact compiler binary,
//! target, features, flags, and output SHA-256 of `nam_plug` (`cdylib`), and cross-checks
//! Cargo's `--message-format=json` `compiler-artifact` event (including `fresh` cache reuse).

use std::env;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::time::{SystemTime, UNIX_EPOCH};

use nam_plug::receipt::build::{BuildProvenance, hash_file};
use serde::{Deserialize, Serialize};

use crate::common::{die_usage, parse_flags, required, write_file};

const WRAPPER_BASENAME: &str = "nam-plug-rustc-capture";
const INTERNAL_CAPTURE_ENV: &str = "__NAM_PLUG_RUSTC_CAPTURE_FILE";
const EXPECTED_LIB_PACKAGE: &str = "nam-plug";
const EXPECTED_CRATE_NAME: &str = "nam_plug";

/// Recorded observation of a single `nam_plug` `cdylib` compilation performed by Cargo.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CapturedRustcInvocation {
    pub(crate) rustc_path: String,
    pub(crate) rustc_version: String,
    pub(crate) rustc_vv: String,
    pub(crate) target: String,
    pub(crate) target_explicit: bool,
    pub(crate) features: Vec<String>,
    pub(crate) rustflags: String,
    pub(crate) output_path: Option<String>,
    pub(crate) output_sha256: Option<String>,
    pub(crate) response_file_seen: bool,
}

/// Verified compilation provenance written by `capture-compile` and consumed by
/// `build-receipt`. Never synthesizes toolchain fields when `observed == false`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompileProvenance {
    pub(crate) schema_version: String,
    pub(crate) observed: bool,
    pub(crate) fresh_cache_hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rustc_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rustc_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rustc_vv: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cargo_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) features: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rustflags: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) artifact_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) observed_so_sha256: Option<String>,
}

/// Resolved, audited build environment parameters.
struct AuditedEnv {
    rustc_bin: PathBuf,
    rustc_version: String,
    rustc_host: String,
    target: String,
    target_explicit: bool,
    config_rustflags: Vec<String>,
    user_rustflags: String,
}

#[derive(Debug, Default)]
struct ParsedCargoConfig {
    /// Flattened `(section, key) -> raw value` entries.
    entries: Vec<(String, String, TomlValue)>,
}

#[derive(Debug, Clone)]
enum TomlValue {
    Str(String),
    Array(Vec<String>),
    Other,
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> std::io::Result<Self> {
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = env::temp_dir().join(format!("{prefix}-{pid}-{nanos}"));
        fs::create_dir(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Entry point for wrapper mode when `plug_long_receipt` is invoked by Cargo as
/// `RUSTC_WORKSPACE_WRAPPER` through the `nam-plug-rustc-capture` symlink.
/// Returns immediately in normal CLI invocations.
pub(crate) fn maybe_run_as_rustc_wrapper() {
    let raw_args: Vec<String> = env::args().collect();
    let is_wrapper = raw_args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(OsStr::to_str)
        == Some(WRAPPER_BASENAME);
    if !is_wrapper {
        return;
    }
    if raw_args.len() < 2 {
        eprintln!("{WRAPPER_BASENAME}: missing rustc executable argument");
        exit(2);
    }

    let real_rustc = &raw_args[1];
    let rustc_args = &raw_args[2..];
    let capture_file = env::var_os(INTERNAL_CAPTURE_ENV).map(PathBuf::from);
    let is_target_cdylib = is_nam_plug_cdylib_invocation(rustc_args);

    let status = Command::new(real_rustc)
        .args(rustc_args)
        .env_remove(INTERNAL_CAPTURE_ENV)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();

    let exit_code = match status {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("{WRAPPER_BASENAME}: failed to execute '{real_rustc}': {e}");
            exit(1);
        }
    };

    if exit_code == 0
        && is_target_cdylib
        && let Some(path) = capture_file
        && let Err(e) = record_invocation(&path, real_rustc, rustc_args)
    {
        eprintln!("{WRAPPER_BASENAME}: failed to record rustc provenance: {e}");
        exit(1);
    }

    exit(exit_code);
}

fn is_nam_plug_cdylib_invocation(args: &[String]) -> bool {
    let mut crate_name = None;
    let mut has_cdylib = false;
    let mut has_print = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--crate-name" => {
                if let Some(v) = args.get(i + 1) {
                    crate_name = Some(v.as_str());
                }
                i += 2;
                continue;
            }
            "--crate-type" => {
                if let Some(v) = args.get(i + 1)
                    && v.split(',').any(|t| t == "cdylib")
                {
                    has_cdylib = true;
                }
                i += 2;
                continue;
            }
            "--print" => {
                has_print = true;
                i += 2;
                continue;
            }
            a if a.starts_with("--crate-name=") => {
                crate_name = Some(a.trim_start_matches("--crate-name="));
            }
            a if a.starts_with("--crate-type=") => {
                if a.trim_start_matches("--crate-type=")
                    .split(',')
                    .any(|t| t == "cdylib")
                {
                    has_cdylib = true;
                }
            }
            a if a.starts_with("--print=") => {
                has_print = true;
            }
            _ => {}
        }
        i += 1;
    }
    !has_print && crate_name == Some(EXPECTED_CRATE_NAME) && has_cdylib
}

fn record_invocation(capture_file: &Path, real_rustc: &str, args: &[String]) -> Result<(), String> {
    // Do NOT canonicalize here: rustup proxies are symlinks whose dispatch
    // depends on argv[0] being `rustc` (canonicalizing turns them into `rustup`).
    let resolved_path = resolve_executable(real_rustc, None)
        .ok_or_else(|| format!("cannot resolve invoked rustc '{real_rustc}'"))?;
    let rustc_version = run_capture(&resolved_path, &["--version"])?;
    let rustc_vv = run_capture(&resolved_path, &["-Vv"])?;
    let host = parse_rustc_host(&rustc_vv)
        .ok_or_else(|| "missing 'host:' line in invoked rustc -Vv".to_string())?;

    let mut target: Option<String> = None;
    let mut out_file: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut extra_filename = String::new();
    let mut features: Vec<String> = Vec::new();
    let mut rustflags: Vec<String> = Vec::new();
    let mut response_file_seen = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with('@') {
            response_file_seen = true;
            i += 1;
            continue;
        }
        match a {
            "--target" => {
                if let Some(v) = args.get(i + 1) {
                    target = Some(v.clone());
                }
                i += 2;
                continue;
            }
            "-o" => {
                if let Some(v) = args.get(i + 1) {
                    out_file = Some(v.clone());
                }
                i += 2;
                continue;
            }
            "--out-dir" => {
                if let Some(v) = args.get(i + 1) {
                    out_dir = Some(v.clone());
                }
                i += 2;
                continue;
            }
            "--cfg" => {
                if let Some(v) = args.get(i + 1)
                    && let Some(feat) = parse_cfg_feature(v)
                {
                    features.push(feat);
                }
                i += 2;
                continue;
            }
            "-C" | "--codegen" => {
                if let Some(v) = args.get(i + 1) {
                    if let Some(ef) = v.strip_prefix("extra-filename=") {
                        extra_filename = ef.to_string();
                    } else if !is_volatile_codegen_flag(v) {
                        rustflags.push(format!("-C{v}"));
                    }
                }
                i += 2;
                continue;
            }
            _ => {
                if let Some(v) = a.strip_prefix("--target=") {
                    target = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--out-dir=") {
                    out_dir = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--cfg=") {
                    if let Some(feat) = parse_cfg_feature(v) {
                        features.push(feat);
                    }
                } else if let Some(v) = a.strip_prefix("-C") {
                    if let Some(ef) = v.strip_prefix("extra-filename=") {
                        extra_filename = ef.to_string();
                    } else if !is_volatile_codegen_flag(v) {
                        rustflags.push(format!("-C{v}"));
                    }
                }
            }
        }
        i += 1;
    }

    features.sort();
    features.dedup();

    let target_explicit = target.is_some();
    let effective_target = target.unwrap_or(host);
    let output_path = out_file.or_else(|| {
        out_dir.map(|dir| {
            let ext = if effective_target.contains("apple") {
                "dylib"
            } else if effective_target.contains("windows") {
                "dll"
            } else {
                "so"
            };
            let prefix = if effective_target.contains("windows") {
                ""
            } else {
                "lib"
            };
            Path::new(&dir)
                .join(format!(
                    "{prefix}{EXPECTED_CRATE_NAME}{extra_filename}.{ext}"
                ))
                .display()
                .to_string()
        })
    });
    let output_sha256 = output_path
        .as_deref()
        .and_then(|p| hash_file(Path::new(p)).ok());

    let record = CapturedRustcInvocation {
        rustc_path: resolved_path.display().to_string(),
        rustc_version,
        rustc_vv,
        target: effective_target,
        target_explicit,
        features,
        rustflags: rustflags.join(" "),
        output_path,
        output_sha256,
        response_file_seen,
    };

    let line = serde_json::to_string(&record)
        .map_err(|e| format!("failed to serialize rustc invocation: {e}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(capture_file)
        .map_err(|e| format!("cannot open capture file {}: {e}", capture_file.display()))?;
    writeln!(file, "{line}")
        .map_err(|e| format!("cannot write capture file {}: {e}", capture_file.display()))?;
    Ok(())
}

fn parse_cfg_feature(cfg: &str) -> Option<String> {
    let rest = cfg.strip_prefix("feature=")?;
    let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
    let trimmed = inner.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn is_volatile_codegen_flag(flag: &str) -> bool {
    flag.starts_with("metadata=")
        || flag.starts_with("extra-filename=")
        || flag.starts_with("incremental=")
}

fn run_capture(program: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .env_remove(INTERNAL_CAPTURE_ENV)
        .output()
        .map_err(|e| format!("failed to run {}: {e}", program.display()))?;
    if !out.status.success() {
        return Err(format!(
            "{} {:?} failed with status {}",
            program.display(),
            args,
            out.status
        ));
    }
    BuildProvenance::normalize_recorded(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| format!("{} {:?} produced empty output", program.display(), args))
}

fn parse_rustc_host(rustc_vv: &str) -> Option<String> {
    rustc_vv
        .lines()
        .find_map(|line| line.trim().strip_prefix("host:").map(str::trim))
        .filter(|h| !h.is_empty())
        .map(ToString::to_string)
}

fn resolve_executable(spec: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let candidate = Path::new(spec);
    if candidate.components().count() > 1 {
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else if let Some(base) = base_dir {
            base.join(candidate)
        } else {
            candidate.to_path_buf()
        };
        return is_executable_file(&joined).then_some(joined);
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let full = dir.join(spec);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn discover_cargo_configs(project_dir: &Path) -> Vec<(PathBuf, bool)> {
    let project_canon = fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let mut found: Vec<(PathBuf, bool)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    let mut push_dir = |dir: &Path, is_project: bool| {
        for name in ["config.toml", "config"] {
            let p = dir.join(name);
            if p.exists() {
                let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                if seen.insert(canon) {
                    found.push((p, is_project));
                }
            }
        }
    };

    let mut cur: Option<&Path> = Some(project_canon.as_path());
    while let Some(dir) = cur {
        let is_project = dir == project_canon.as_path();
        push_dir(&dir.join(".cargo"), is_project);
        cur = dir.parent();
    }

    let cargo_home = env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
    if let Some(home) = cargo_home {
        push_dir(&home, false);
    }

    found
}

fn strip_toml_comment(line: &str) -> Result<&str, String> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return Ok(&line[..idx]),
                _ => {}
            }
        }
    }
    if in_double || in_single {
        return Err("unterminated string literal".to_string());
    }
    Ok(line)
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| "invalid array syntax".to_string())?;
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == ',' {
            chars.next();
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            chars.next();
            let mut val = String::new();
            let mut escaped = false;
            let mut closed = false;
            for ch in chars.by_ref() {
                if quote == '"' && escaped {
                    val.push(ch);
                    escaped = false;
                } else if quote == '"' && ch == '\\' {
                    escaped = true;
                } else if ch == quote {
                    closed = true;
                    break;
                } else {
                    val.push(ch);
                }
            }
            if !closed {
                return Err("unterminated string in array".to_string());
            }
            out.push(val);
        } else {
            return Err("non-string entry in array".to_string());
        }
    }
    Ok(out)
}

fn parse_toml_quoted_str(raw: &str) -> Option<String> {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::new();
        let mut escaped = false;
        for ch in rest.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    if let Some(rest) = t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(rest.to_string());
    }
    None
}

fn parse_cargo_config(content: &str) -> Result<ParsedCargoConfig, String> {
    let mut parsed = ParsedCargoConfig::default();
    let mut section = String::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0;

    while idx < lines.len() {
        let stripped = strip_toml_comment(lines[idx])?.trim();
        idx += 1;
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with('[') && stripped.ends_with(']') && !stripped.starts_with("[[") {
            section = stripped[1..stripped.len() - 1].trim().to_string();
            continue;
        }
        let Some((lhs, rhs_start)) = split_toml_kv(stripped) else {
            return Err(format!("unparseable line: {stripped}"));
        };
        let (eff_section, key) = normalize_section_key(&section, lhs.trim());
        let mut rhs = rhs_start.trim().to_string();
        if rhs.starts_with('[') && !rhs.ends_with(']') {
            while !rhs.trim_end().ends_with(']') {
                if idx >= lines.len() {
                    return Err(format!("unterminated array for key '{key}'"));
                }
                let next = strip_toml_comment(lines[idx])?.trim();
                idx += 1;
                if !next.is_empty() {
                    rhs.push(' ');
                    rhs.push_str(next);
                }
            }
        }
        let value = if rhs.starts_with('[') {
            TomlValue::Array(parse_toml_string_array(&rhs)?)
        } else if let Some(s) = parse_toml_quoted_str(&rhs) {
            TomlValue::Str(s)
        } else {
            TomlValue::Other
        };
        parsed.entries.push((eff_section, key, value));
    }
    Ok(parsed)
}

fn split_toml_kv(line: &str) -> Option<(&str, &str)> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '=' => return Some((&line[..idx], &line[idx + 1..])),
                _ => {}
            }
        }
    }
    None
}

fn normalize_section_key(section: &str, raw_key: &str) -> (String, String) {
    if !section.is_empty() {
        return (section.to_string(), raw_key.to_string());
    }
    if let Some(dot_idx) = last_unquoted_dot(raw_key) {
        (
            raw_key[..dot_idx].trim().to_string(),
            raw_key[dot_idx + 1..].trim().to_string(),
        )
    } else {
        (String::new(), raw_key.to_string())
    }
}

fn last_unquoted_dot(s: &str) -> Option<usize> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut last = None;
    for (idx, ch) in s.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '.' => last = Some(idx),
                _ => {}
            }
        }
    }
    last
}

fn target_section_matches(section: &str, target: &str) -> Result<bool, String> {
    let Some(selector) = section.strip_prefix("target.") else {
        return Ok(false);
    };
    let sel = selector.trim();
    if sel == target || sel == format!("'{target}'") || sel == format!("\"{target}\"") {
        return Ok(true);
    }
    let inner = sel
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| sel.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(sel);
    if inner == "cfg(target_arch = \"x86_64\")" {
        return Ok(target.starts_with("x86_64-"));
    }
    if inner == "cfg(target_arch = \"aarch64\")" {
        return Ok(target.starts_with("aarch64-"));
    }
    if inner == "cfg(target_os = \"linux\")" {
        return Ok(target.contains("-linux-"));
    }
    Err(format!(
        "unsupported target selector in config: [{section}]"
    ))
}

fn env_var_is_sensitive_override(key: &str) -> bool {
    matches!(
        key,
        "RUSTC"
            | "CARGO_BUILD_RUSTC"
            | "RUSTC_WRAPPER"
            | "RUSTC_WORKSPACE_WRAPPER"
            | "CARGO_BUILD_RUSTC_WRAPPER"
            | "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"
            | "RUSTFLAGS"
            | "CARGO_ENCODED_RUSTFLAGS"
            | "CARGO_BUILD_TARGET"
            | "RUSTC_BOOTSTRAP"
            | "CARGO_BUILD_RUSTFLAGS"
    ) || (key.starts_with("CARGO_TARGET_")
        && (key.ends_with("_RUSTFLAGS") || key.ends_with("_LINKER")))
        || key.starts_with("CARGO_PROFILE_DIST_")
        || key.starts_with("CARGO_PROFILE_RELEASE_")
}

fn audit_build_env(project_dir: &Path) -> Result<AuditedEnv, Vec<String>> {
    let mut violations = Vec::new();

    // 1. Check process environment overrides that break flag/compiler/profile proof.
    if env::var_os("CARGO_ENCODED_RUSTFLAGS").is_some() {
        violations.push(
            "CARGO_ENCODED_RUSTFLAGS is set (overrides RUSTFLAGS and config rustflags)".to_string(),
        );
    }
    for var in [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        if let Some(val) = env::var_os(var)
            && !val.is_empty()
        {
            violations.push(format!(
                "{var} is set (unprovable compiler/cache wrapper: {})",
                val.to_string_lossy()
            ));
        }
    }
    if let Some(val) = env::var_os("RUSTC_BOOTSTRAP")
        && !val.is_empty()
    {
        violations.push("RUSTC_BOOTSTRAP is set (enables unstable compiler behavior)".to_string());
    }
    for (key, val) in env::vars() {
        if key.starts_with("CARGO_TARGET_")
            && (key.ends_with("_RUSTFLAGS") || key.ends_with("_LINKER"))
        {
            violations.push(format!("{key} is set (overrides target flags/linker)"));
        } else if key.starts_with("CARGO_PROFILE_DIST_") {
            if !(key == "CARGO_PROFILE_DIST_STRIP" && val == "false") {
                violations.push(format!(
                    "{key}={val} is set (mutates [profile.dist] outside build-release policy)"
                ));
            }
        } else if key.starts_with("CARGO_PROFILE_RELEASE_") {
            violations.push(format!(
                "{key}={val} is set (mutates inherited [profile.release])"
            ));
        }
    }

    // 2. Discover and parse all Cargo config files (project, ancestors, $CARGO_HOME).
    let configs = discover_cargo_configs(project_dir);
    let mut cfg_rustc: Option<(String, PathBuf)> = None;
    let mut cfg_target: Option<String> = None;
    let mut project_target_rustflags: Vec<(String, Vec<String>)> = Vec::new();

    for (path, is_project) in &configs {
        let content = match fs::read_to_string(path) {
            Ok(c) => c,
            Err(e) => {
                violations.push(format!("unreadable Cargo config {}: {e}", path.display()));
                continue;
            }
        };
        let parsed = match parse_cargo_config(&content) {
            Ok(p) => p,
            Err(e) => {
                violations.push(format!("unparseable Cargo config {}: {e}", path.display()));
                continue;
            }
        };
        let cfg_base = path
            .parent()
            .and_then(|p| {
                if p.file_name() == Some(OsStr::new(".cargo")) {
                    p.parent()
                } else {
                    Some(p)
                }
            })
            .unwrap_or(project_dir);

        for (section, key, val) in parsed.entries {
            if section == "env" && env_var_is_sensitive_override(&key) {
                violations.push(format!(
                    "Cargo config {} sets [env] {key} (unprovable override)",
                    path.display()
                ));
                continue;
            }
            if section == "build" || section.starts_with("build.") {
                let effective_key = if let Some(rest) = section.strip_prefix("build.") {
                    format!("{rest}.{key}")
                } else {
                    key.clone()
                };
                match effective_key.as_str() {
                    "rustc" => match val {
                        TomlValue::Str(s) if !s.trim().is_empty() && cfg_rustc.is_none() => {
                            cfg_rustc = Some((s, cfg_base.to_path_buf()));
                        }
                        TomlValue::Str(_) => {}
                        _ => violations.push(format!(
                            "Cargo config {} has non-string build.rustc",
                            path.display()
                        )),
                    },
                    "rustc-wrapper" | "rustc-workspace-wrapper" => match val {
                        TomlValue::Str(s) if s.trim().is_empty() => {}
                        _ => violations.push(format!(
                            "Cargo config {} sets build.{effective_key} (unprovable wrapper)",
                            path.display()
                        )),
                    },
                    "rustflags" => violations.push(format!(
                        "Cargo config {} sets build.rustflags (unprovable global rustflags)",
                        path.display()
                    )),
                    "target" => match val {
                        TomlValue::Str(s) if !s.trim().is_empty() && cfg_target.is_none() => {
                            cfg_target = Some(s);
                        }
                        TomlValue::Array(_) => violations.push(format!(
                            "Cargo config {} sets multi-target build.target (unsupported)",
                            path.display()
                        )),
                        _ => violations.push(format!(
                            "Cargo config {} has invalid build.target",
                            path.display()
                        )),
                    },
                    _ => {}
                }
            } else if section.starts_with("target.") {
                if !is_project {
                    violations.push(format!(
                        "external Cargo config {} sets [{section}].{key}",
                        path.display()
                    ));
                } else if key == "rustflags" {
                    match val {
                        TomlValue::Array(items) => {
                            project_target_rustflags.push((section, items));
                        }
                        _ => violations.push(format!(
                            "project Cargo config {} has non-array [{section}].rustflags",
                            path.display()
                        )),
                    }
                } else {
                    violations.push(format!(
                        "project Cargo config {} sets [{section}].{key} (unsupported override)",
                        path.display()
                    ));
                }
            } else if section.starts_with("profile.dist") || section.starts_with("profile.release")
            {
                violations.push(format!(
                    "Cargo config {} sets [{section}].{key} (mutates build profile)",
                    path.display()
                ));
            }
        }
    }

    // 3. Resolve effective compiler (Cargo precedence: RUSTC > CARGO_BUILD_RUSTC > build.rustc > PATH).
    let (rustc_spec, rustc_base) = if let Some(v) = env::var_os("RUSTC") {
        let s = v.to_string_lossy().to_string();
        if s.trim().is_empty() {
            violations.push("RUSTC is set to an empty string".to_string());
            ("rustc".to_string(), None)
        } else {
            (s, Some(project_dir.to_path_buf()))
        }
    } else if let Some(v) = env::var_os("CARGO_BUILD_RUSTC") {
        let s = v.to_string_lossy().to_string();
        if s.trim().is_empty() {
            violations.push("CARGO_BUILD_RUSTC is set to an empty string".to_string());
            ("rustc".to_string(), None)
        } else {
            (s, Some(project_dir.to_path_buf()))
        }
    } else if let Some((s, base)) = cfg_rustc {
        (s, Some(base))
    } else {
        ("rustc".to_string(), None)
    };

    if !violations.is_empty() {
        return Err(violations);
    }

    let rustc_bin = resolve_executable(&rustc_spec, rustc_base.as_deref()).ok_or_else(|| {
        vec![format!(
            "effective rustc '{rustc_spec}' is not an executable file"
        )]
    })?;
    let rustc_version = run_capture(&rustc_bin, &["--version"]).map_err(|e| vec![e])?;
    let rustc_vv = run_capture(&rustc_bin, &["-Vv"]).map_err(|e| vec![e])?;
    let rustc_host = parse_rustc_host(&rustc_vv)
        .ok_or_else(|| vec!["missing 'host:' line in effective rustc -Vv".to_string()])?;

    // 4. Resolve effective target (CARGO_BUILD_TARGET > build.target > rustc host).
    let (target, target_explicit) = if let Some(v) = env::var_os("CARGO_BUILD_TARGET") {
        let s = v.to_string_lossy().trim().to_string();
        if s.is_empty() {
            return Err(vec![
                "CARGO_BUILD_TARGET is set to an empty string".to_string(),
            ]);
        }
        (s, true)
    } else if let Some(t) = cfg_target {
        (t, true)
    } else {
        (rustc_host.clone(), false)
    };

    // 5. Evaluate project target rustflags for the actual target triple.
    let mut config_rustflags = Vec::new();
    for (section, flags) in project_target_rustflags {
        match target_section_matches(&section, &target) {
            Ok(true) => config_rustflags.extend(flags),
            Ok(false) => {}
            Err(e) => violations.push(e),
        }
    }
    if config_rustflags.is_empty() {
        violations.push(format!(
            "no project .cargo/config.toml rustflags matched target '{target}'"
        ));
    }
    if !violations.is_empty() {
        return Err(violations);
    }

    let user_rustflags = env::var("RUSTFLAGS").unwrap_or_default();

    Ok(AuditedEnv {
        rustc_bin,
        rustc_version,
        rustc_host,
        target,
        target_explicit,
        config_rustflags,
        user_rustflags,
    })
}

pub(crate) fn cmd_build_env_audit(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("build-env-audit", &e),
    };
    let project_dir = flags
        .get("project-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    match audit_build_env(&project_dir) {
        Ok(audited) => {
            println!("RUSTC_BIN={}", audited.rustc_bin.display());
            println!("RUSTC_VERSION={}", audited.rustc_version);
            println!("RUSTC_HOST={}", audited.rustc_host);
            println!("TARGET={}", audited.target);
            println!(
                "TARGET_EXPLICIT={}",
                if audited.target_explicit { "1" } else { "0" }
            );
            println!("CONFIG_RUSTFLAGS={}", audited.config_rustflags.join(" "));
            exit(0);
        }
        Err(violations) => {
            for v in violations {
                eprintln!("BUILD_ENV_AUDIT_FAIL: {v}");
            }
            exit(1);
        }
    }
}

pub(crate) fn cmd_capture_compile(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("capture-compile", &e),
    };
    let project_dir = flags
        .get("project-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let target_dir = match required(&flags, "target-dir") {
        Ok(v) => PathBuf::from(v),
        Err(e) => die_usage("capture-compile", &e),
    };
    let out_path = match required(&flags, "out") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("capture-compile", &e),
    };
    let profile = flags
        .get("profile")
        .cloned()
        .unwrap_or_else(|| "dist".to_string());
    let soname = flags
        .get("soname")
        .cloned()
        .unwrap_or_else(|| "nam_plug.clap".to_string());
    let bolt_relocs = flags.contains_key("bolt-relocs");
    let pgo_profile = flags.get("pgo-profile").cloned();

    let audited = match audit_build_env(&project_dir) {
        Ok(a) => a,
        Err(violations) => {
            for v in violations {
                eprintln!("CAPTURE_COMPILE_FAIL: {v}");
            }
            exit(1);
        }
    };

    let cargo_bin = match resolve_executable("cargo", None) {
        Some(p) => p,
        None => {
            eprintln!("CAPTURE_COMPILE_FAIL: cargo executable not found");
            exit(1);
        }
    };
    let cargo_version = match run_capture(&cargo_bin, &["-Vv"]) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: {e}");
            exit(1);
        }
    };

    // Assemble effective RUSTFLAGS cleanly from audited project config + caller flags.
    let mut rustflags_parts: Vec<String> = audited.config_rustflags.clone();
    if !audited.user_rustflags.trim().is_empty() {
        rustflags_parts.extend(
            audited
                .user_rustflags
                .split_whitespace()
                .map(ToString::to_string),
        );
    }
    rustflags_parts.push(format!("-Clink-arg=-Wl,-soname,{soname}"));
    if bolt_relocs {
        rustflags_parts.push("-Clink-arg=-Wl,-q".to_string());
    }
    if let Some(pgo) = pgo_profile.filter(|s| !s.is_empty()) {
        rustflags_parts.push(format!("-Cprofile-use={pgo}"));
    }
    let effective_rustflags_env = rustflags_parts.join(" ");

    let temp_dir = match TempDirGuard::new("nam-plug-rustc-probe") {
        Ok(t) => t,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: cannot create temp probe dir: {e}");
            exit(1);
        }
    };
    let self_exe = match env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: cannot determine current_exe: {e}");
            exit(1);
        }
    };
    let wrapper_path = temp_dir.path.join(WRAPPER_BASENAME);
    if let Err(e) = symlink(&self_exe, &wrapper_path) {
        eprintln!("CAPTURE_COMPILE_FAIL: cannot create wrapper symlink: {e}");
        exit(1);
    }
    let capture_file = temp_dir.path.join("invocations.jsonl");

    let mut cmd = Command::new(&cargo_bin);
    cmd.current_dir(&project_dir)
        .arg("build")
        .arg("--locked")
        .arg("--profile")
        .arg(&profile)
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--lib")
        .arg("--message-format=json-render-diagnostics")
        .env("RUSTC", &audited.rustc_bin)
        .env("RUSTC_WORKSPACE_WRAPPER", &wrapper_path)
        .env("RUSTFLAGS", &effective_rustflags_env)
        .env(INTERNAL_CAPTURE_ENV, &capture_file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if audited.target_explicit {
        cmd.arg("--target").arg(&audited.target);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: failed to spawn cargo build: {e}");
            exit(1);
        }
    };

    let mut artifact_matches: Vec<(bool, Vec<String>, Vec<String>)> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line_res in reader.lines() {
            let line = match line_res {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("CAPTURE_COMPILE_FAIL: failed reading cargo json output: {e}");
                    let _ = child.kill();
                    let _ = child.wait();
                    exit(1);
                }
            };
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if doc.get("reason").and_then(|v| v.as_str()) != Some("compiler-artifact") {
                continue;
            }
            let pkg_name = doc
                .get("manifest_path")
                .and_then(|v| v.as_str())
                .and_then(|p| {
                    let canon_p = fs::canonicalize(p).ok()?;
                    let canon_proj = fs::canonicalize(&project_dir).ok()?;
                    (canon_p == canon_proj.join("Cargo.toml")).then_some(EXPECTED_LIB_PACKAGE)
                });
            if pkg_name != Some(EXPECTED_LIB_PACKAGE) {
                continue;
            }
            let is_cdylib = doc
                .get("target")
                .and_then(|t| t.get("kind"))
                .and_then(|k| k.as_array())
                .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("cdylib")));
            if !is_cdylib {
                continue;
            }
            let fresh = doc.get("fresh").and_then(|v| v.as_bool()).unwrap_or(false);
            let filenames = doc
                .get("filenames")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let features = doc
                .get("features")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            artifact_matches.push((fresh, filenames, features));
        }
    }

    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: failed waiting on cargo build: {e}");
            exit(1);
        }
    };
    if !status.success() {
        eprintln!("CAPTURE_COMPILE_FAIL: cargo build failed with {status}");
        exit(status.code().unwrap_or(1));
    }

    if artifact_matches.len() != 1 {
        eprintln!(
            "CAPTURE_COMPILE_FAIL: expected exactly 1 nam_plug cdylib artifact from cargo, got {}",
            artifact_matches.len()
        );
        exit(1);
    }
    let (fresh, filenames, mut cargo_features) = artifact_matches.remove(0);
    cargo_features.sort();
    cargo_features.dedup();

    let Some(so_path) = filenames
        .into_iter()
        .find(|f| f.ends_with(".so") || f.ends_with(".dylib") || f.ends_with(".dll"))
    else {
        eprintln!("CAPTURE_COMPILE_FAIL: cargo artifact event contained no shared library path");
        exit(1);
    };
    let artifact_sha256 = match hash_file(Path::new(&so_path)) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: cannot hash produced artifact {so_path}: {e}");
            exit(1);
        }
    };

    let captured: Vec<CapturedRustcInvocation> = if capture_file.exists() {
        let raw = fs::read_to_string(&capture_file).unwrap_or_default();
        let mut items = Vec::new();
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<CapturedRustcInvocation>(line) {
                Ok(rec) => items.push(rec),
                Err(e) => {
                    eprintln!("CAPTURE_COMPILE_FAIL: malformed captured invocation record: {e}");
                    exit(1);
                }
            }
        }
        items
    } else {
        Vec::new()
    };

    let provenance = build_compile_provenance(
        fresh,
        captured,
        cargo_version,
        profile,
        cargo_features,
        so_path.clone(),
        artifact_sha256,
    );

    let json = match serde_json::to_string_pretty(&provenance) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("CAPTURE_COMPILE_FAIL: cannot serialize compile provenance: {e}");
            exit(1);
        }
    };
    if let Err(e) = write_file(&out_path, &json) {
        eprintln!("CAPTURE_COMPILE_FAIL: cannot write {out_path}: {e}");
        exit(1);
    }

    println!("COMPILED_SO={so_path}");
    println!("PROVENANCE_OBSERVED={}", provenance.observed);
    if let Some(gap) = &provenance.gap {
        println!("PROVENANCE_GAP={gap}");
    }
    exit(0);
}

fn build_compile_provenance(
    fresh: bool,
    mut captured: Vec<CapturedRustcInvocation>,
    cargo_version: String,
    profile: String,
    cargo_features: Vec<String>,
    so_path: String,
    artifact_sha256: String,
) -> CompileProvenance {
    let unverified = |gap: &str, fresh_cache_hit: bool| CompileProvenance {
        schema_version: "1.0".to_string(),
        observed: false,
        fresh_cache_hit,
        gap: Some(gap.to_string()),
        rustc_path: None,
        rustc_version: None,
        rustc_vv: None,
        cargo_version: Some(cargo_version.clone()),
        target: None,
        profile: Some(profile.clone()),
        features: None,
        rustflags: None,
        artifact_path: Some(so_path.clone()),
        artifact_sha256: Some(artifact_sha256.clone()),
        observed_so_sha256: None,
    };

    if fresh {
        return unverified("provenance_unverified:cache_reused", true);
    }
    if captured.len() != 1 {
        return unverified("provenance_unverified:rustc_invocation_not_observed", false);
    }
    let rec = captured.remove(0);
    if rec.response_file_seen {
        return unverified("provenance_unverified:rustc_response_file", false);
    }
    let Some(obs_sha) = rec.output_sha256.clone() else {
        return unverified("provenance_unverified:output_hash_missing", false);
    };
    if obs_sha != artifact_sha256 {
        return unverified("provenance_unverified:artifact_sha_mismatch", false);
    }
    if rec.features != cargo_features {
        return unverified("provenance_unverified:features_mismatch", false);
    }

    CompileProvenance {
        schema_version: "1.0".to_string(),
        observed: true,
        fresh_cache_hit: false,
        gap: None,
        rustc_path: Some(rec.rustc_path),
        rustc_version: Some(rec.rustc_version),
        rustc_vv: Some(rec.rustc_vv),
        cargo_version: Some(cargo_version),
        target: Some(rec.target),
        profile: Some(profile),
        features: Some(cargo_features),
        rustflags: Some(rec.rustflags),
        artifact_path: Some(so_path),
        artifact_sha256: Some(artifact_sha256),
        observed_so_sha256: Some(obs_sha),
    }
}

/// Loads a `CompileProvenance` JSON written by `capture-compile`.
pub(crate) fn load_compile_provenance(path: &Path) -> Result<CompileProvenance, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("cannot read compile provenance {}: {e}", path.display()))?;
    serde_json::from_str(&raw)
        .map_err(|e| format!("invalid compile provenance {}: {e}", path.display()))
}
