// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Orchestration of `capture-compile` and loading of serialized compile provenance.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio, exit};
use std::time::{SystemTime, UNIX_EPOCH};

use nam_plug::receipt::build::hash_file;

use crate::common::{die_usage, parse_flags, required, write_file};

use super::env_audit::{AuditedEnv, audit_build_env};
use super::{
    CapturedRustcInvocation, CompileProvenance, EXPECTED_LIB_PACKAGE, INTERNAL_CAPTURE_ENV,
    WRAPPER_BASENAME, resolve_executable, run_capture,
};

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

fn assemble_effective_rustflags(
    audited: &AuditedEnv,
    soname: &str,
    bolt_relocs: bool,
    pgo_profile: Option<&str>,
) -> String {
    let mut parts: Vec<String> = audited.config_rustflags.clone();
    if !audited.user_rustflags.trim().is_empty() {
        parts.extend(
            audited
                .user_rustflags
                .split_whitespace()
                .map(ToString::to_string),
        );
    }
    parts.push(format!("-Clink-arg=-Wl,-soname,{soname}"));
    if bolt_relocs {
        parts.push("-Clink-arg=-Wl,-q".to_string());
    }
    if let Some(pgo) = pgo_profile.filter(|s| !s.is_empty()) {
        parts.push(format!("-Cprofile-use={pgo}"));
    }
    parts.join(" ")
}

fn collect_cargo_artifacts(
    child: &mut Child,
    project_dir: &Path,
) -> Vec<(bool, Vec<String>, Vec<String>)> {
    let mut artifact_matches = Vec::new();
    let Some(stdout) = child.stdout.take() else {
        return artifact_matches;
    };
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
                let canon_proj = fs::canonicalize(project_dir).ok()?;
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
    artifact_matches
}

fn read_captured_invocations(capture_file: &Path) -> Vec<CapturedRustcInvocation> {
    if !capture_file.exists() {
        return Vec::new();
    }
    let raw = fs::read_to_string(capture_file).unwrap_or_default();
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
    let pgo_profile = flags.get("pgo-profile").map(String::as_str);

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

    let effective_rustflags_env =
        assemble_effective_rustflags(&audited, &soname, bolt_relocs, pgo_profile);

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

    let mut artifact_matches = collect_cargo_artifacts(&mut child, &project_dir);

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

    let captured = read_captured_invocations(&capture_file);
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
