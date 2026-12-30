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
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use nam_plug::receipt::build::BuildProvenance;
use serde::{Deserialize, Serialize};

mod capture;
mod env_audit;
mod toml_config;
mod wrapper;

pub(crate) use capture::{cmd_capture_compile, load_compile_provenance};
pub(crate) use env_audit::cmd_build_env_audit;
pub(crate) use wrapper::maybe_run_as_rustc_wrapper;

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
