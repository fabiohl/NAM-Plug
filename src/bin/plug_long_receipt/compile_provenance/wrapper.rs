// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! `RUSTC_WORKSPACE_WRAPPER` mode capturing `nam_plug` `cdylib` invocations.

use std::env;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};

use nam_plug::receipt::build::hash_file;

use super::{
    CapturedRustcInvocation, EXPECTED_CRATE_NAME, INTERNAL_CAPTURE_ENV, WRAPPER_BASENAME,
    parse_rustc_host, resolve_executable, run_capture,
};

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
