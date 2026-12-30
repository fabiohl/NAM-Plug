// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Build-environment audit enforcing uncorrupted `rustc`, `target`, and `RUSTFLAGS`.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::exit;

use crate::common::{die_usage, parse_flags};

use super::toml_config::{TomlValue, parse_cargo_config, target_section_matches};
use super::{parse_rustc_host, resolve_executable, run_capture};

/// Resolved, audited build environment parameters.
pub(super) struct AuditedEnv {
    pub(super) rustc_bin: PathBuf,
    pub(super) rustc_version: String,
    pub(super) rustc_host: String,
    pub(super) target: String,
    pub(super) target_explicit: bool,
    pub(super) config_rustflags: Vec<String>,
    pub(super) user_rustflags: String,
}

#[derive(Default)]
struct ConfigAuditResult {
    cfg_rustc: Option<(String, PathBuf)>,
    cfg_target: Option<String>,
    project_target_rustflags: Vec<(String, Vec<String>)>,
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

fn check_env_overrides(violations: &mut Vec<String>) {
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
}

fn audit_cargo_configs(project_dir: &Path, violations: &mut Vec<String>) -> ConfigAuditResult {
    let mut result = ConfigAuditResult::default();
    for (path, is_project) in discover_cargo_configs(project_dir) {
        let content = match fs::read_to_string(&path) {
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
                        TomlValue::Str(s) if !s.trim().is_empty() && result.cfg_rustc.is_none() => {
                            result.cfg_rustc = Some((s, cfg_base.to_path_buf()));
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
                        TomlValue::Str(s)
                            if !s.trim().is_empty() && result.cfg_target.is_none() =>
                        {
                            result.cfg_target = Some(s);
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
                            result.project_target_rustflags.push((section, items));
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
    result
}

fn resolve_rustc_spec(
    project_dir: &Path,
    cfg_rustc: Option<(String, PathBuf)>,
    violations: &mut Vec<String>,
) -> (String, Option<PathBuf>) {
    // Cargo precedence: RUSTC > CARGO_BUILD_RUSTC > build.rustc > PATH.
    if let Some(v) = env::var_os("RUSTC") {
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
    }
}

pub(super) fn audit_build_env(project_dir: &Path) -> Result<AuditedEnv, Vec<String>> {
    let mut violations = Vec::new();
    check_env_overrides(&mut violations);
    let cfg = audit_cargo_configs(project_dir, &mut violations);
    let (rustc_spec, rustc_base) = resolve_rustc_spec(project_dir, cfg.cfg_rustc, &mut violations);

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

    // Target precedence: CARGO_BUILD_TARGET > build.target > rustc host.
    let (target, target_explicit) = if let Some(v) = env::var_os("CARGO_BUILD_TARGET") {
        let s = v.to_string_lossy().trim().to_string();
        if s.is_empty() {
            return Err(vec![
                "CARGO_BUILD_TARGET is set to an empty string".to_string(),
            ]);
        }
        (s, true)
    } else if let Some(t) = cfg.cfg_target {
        (t, true)
    } else {
        (rustc_host.clone(), false)
    };

    let mut config_rustflags = Vec::new();
    for (section, flags) in cfg.project_target_rustflags {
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
