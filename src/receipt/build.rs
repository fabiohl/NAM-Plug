// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Typed build provenance receipt schema for NAM-Plug canonical artifacts (`target/dist/build-receipt.json`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BuildReceipt {
    pub schema_version: String,
    pub timestamp_utc: String,
    pub status: String,
    pub strict_mode: bool,
    #[serde(default)]
    pub gaps: Vec<String>,
    pub package: PackageInfo,
    pub provenance: BuildProvenance,
    pub engine_provenance: EngineProvenance,
    pub optimizations: BuildOptimizations,
    #[serde(default)]
    pub pgo_workload: Option<PgoWorkloadInfo>,
    pub artifacts: BuildArtifacts,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildProvenance {
    pub git_commit: String,
    pub git_branch: String,
    pub git_dirty: bool,
    pub cargo_lock_sha256: String,
    pub rustc_version: String,
    pub rustflags: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Full output of `rustc -Vv` captured at build time (normalized LF, trimmed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustc_vv: Option<String>,
    /// Output of `cargo -Vv` (or `cargo --version`) captured at build time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_version: Option<String>,
    /// Cargo target triple compiled for this artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Cargo profile used to compile this artifact (e.g. `dist`, `release`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Sorted, deduplicated list of explicit Cargo features enabled for this artifact.
    /// `Some([])` means an empty feature set was explicitly recorded; `None` means unrecorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<Vec<String>>,
    /// Canonical path of the `rustc` binary actually invoked by Cargo when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustc_path: Option<String>,
    /// `Some(true)` only when compiler, target, profile, features, and flags were
    /// directly observed from Cargo's `rustc` invocation under an audited build
    /// environment. Legacy or unverified receipts stay `None`/`Some(false)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rustc_invocation_observed: Option<bool>,
}

impl BuildProvenance {
    /// Parses a comma-separated feature list into a canonical sorted, deduplicated vector.
    /// Returns `None` when the raw marker explicitly says `unknown`.
    pub fn parse_features(raw: &str) -> Option<Vec<String>> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("unknown") {
            return None;
        }
        let mut features: Vec<String> = trimmed
            .split(',')
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(str::to_string)
            .collect();
        features.sort();
        features.dedup();
        Some(features)
    }

    /// Normalizes a captured provenance string (CRLF -> LF, trimmed).
    /// Empty strings and `"unknown"` return `None` so missing data never looks recorded.
    pub fn normalize_recorded(raw: &str) -> Option<String> {
        let normalized = raw.replace("\r\n", "\n");
        let trimmed = normalized.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EngineProvenance {
    pub dependency_type: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_dirty: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_commit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildOptimizations {
    pub pgo_applied: bool,
    pub bolt_applied: bool,
    pub bolt_proof: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bolt_profile_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bolt_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bolt_lbr_samples: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bolt_lbr_fdata_sha256: Option<String>,
    pub codegen_comparison: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_bolt_symbols: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_bolt_symbols: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PgoWorkloadInfo {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excitation_gain: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_scenarios: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_callbacks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipping_count_phase1: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipping_count_bolt: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BuildArtifacts {
    pub artifact_path: String,
    pub artifact_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_strip_artifact_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tarball_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tarball_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatpak_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatpak_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatpak_compat_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatpak_compat_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_sha256: Option<String>,
}

fn digest_to_hex(digest: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let bytes = digest.as_ref();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Compute hex SHA-256 digest of a file.
pub fn hash_file<P: AsRef<Path>>(path: P) -> Result<String, std::io::Error> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let bytes_read = file.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }
    Ok(digest_to_hex(hasher.finalize()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CeremonyProofRejection {
    MissingReceipt,
    InvalidJson(String),
    SchemaMismatch,
    ToolMismatch,
    CeremonyStaleCommit { expected: String, actual: String },
    CeremonyDirtyTree,
    CeremonyLockMismatch { expected: String, actual: String },
    VerdictNotOptimized(String),
    CeremonyBoltFailed(String),
}

impl CeremonyProofRejection {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::MissingReceipt => "ceremony_missing_receipt",
            Self::InvalidJson(_) => "ceremony_invalid_json",
            Self::SchemaMismatch => "ceremony_schema_mismatch",
            Self::ToolMismatch => "ceremony_tool_mismatch",
            Self::CeremonyStaleCommit { .. } => "ceremony_stale_commit",
            Self::CeremonyDirtyTree => "ceremony_dirty_tree",
            Self::CeremonyLockMismatch { .. } => "ceremony_lock_mismatch",
            Self::VerdictNotOptimized(_) => "verdict_not_optimized",
            Self::CeremonyBoltFailed(_) => "ceremony_bolt_failed",
        }
    }
}

impl std::fmt::Display for CeremonyProofRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingReceipt => write!(f, "ceremony_missing_receipt"),
            Self::InvalidJson(msg) => write!(f, "ceremony_invalid_json: {msg}"),
            Self::SchemaMismatch => write!(f, "ceremony_schema_mismatch"),
            Self::ToolMismatch => write!(f, "ceremony_tool_mismatch"),
            Self::CeremonyStaleCommit { expected, actual } => {
                write!(
                    f,
                    "ceremony_stale_commit: expected {expected}, got {actual}"
                )
            }
            Self::CeremonyDirtyTree => write!(f, "ceremony_dirty_tree"),
            Self::CeremonyLockMismatch { expected, actual } => {
                write!(
                    f,
                    "ceremony_lock_mismatch: expected {expected}, got {actual}"
                )
            }
            Self::VerdictNotOptimized(v) => write!(f, "ceremony_verdict_not_optimized: {v}"),
            Self::CeremonyBoltFailed(cause) => write!(f, "ceremony_bolt_failed: {cause}"),
        }
    }
}

/// Fail-closed validation of the A/B optimization ceremony receipt.
pub fn validate_ab_opt_ceremony_receipt<P: AsRef<Path>>(
    path: P,
    expected_git_sha: Option<&str>,
    expected_lock_sha: Option<&str>,
) -> Result<(String, Option<String>, Option<String>, String), CeremonyProofRejection> {
    let p = path.as_ref();
    if !p.exists() {
        return Err(CeremonyProofRejection::MissingReceipt);
    }
    let content =
        fs::read_to_string(p).map_err(|e| CeremonyProofRejection::InvalidJson(e.to_string()))?;
    let doc: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| CeremonyProofRejection::InvalidJson(e.to_string()))?;

    if doc.get("schema_version").and_then(|v| v.as_u64()) != Some(2) {
        return Err(CeremonyProofRejection::SchemaMismatch);
    }
    if doc.get("tool").and_then(|v| v.as_str()) != Some("ab-opt-ceremony") {
        return Err(CeremonyProofRejection::ToolMismatch);
    }

    let prov = doc
        .get("provenance")
        .ok_or_else(|| CeremonyProofRejection::InvalidJson("missing provenance object".into()))?;
    match prov.get("git_dirty").and_then(|v| v.as_bool()) {
        Some(false) => {}
        Some(true) => return Err(CeremonyProofRejection::CeremonyDirtyTree),
        None => {
            return Err(CeremonyProofRejection::InvalidJson(
                "provenance.git_dirty must be explicitly false".into(),
            ));
        }
    }
    if let Some(expected_sha) = expected_git_sha {
        let actual = prov.get("git_sha").and_then(|v| v.as_str()).unwrap_or("");
        if actual != expected_sha {
            return Err(CeremonyProofRejection::CeremonyStaleCommit {
                expected: expected_sha.to_string(),
                actual: actual.to_string(),
            });
        }
    }
    if let Some(expected_lock) = expected_lock_sha {
        let actual = prov
            .get("cargo_lock_sha256")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if actual != expected_lock {
            return Err(CeremonyProofRejection::CeremonyLockMismatch {
                expected: expected_lock.to_string(),
                actual: actual.to_string(),
            });
        }
    }

    let verdict = doc
        .get("verdict")
        .and_then(|v| v.as_str())
        .unwrap_or("UNOPTIMIZED");
    if verdict != "PGO+BOLT" && verdict != "PGO-ONLY" && verdict != "UNOPTIMIZED" {
        return Err(CeremonyProofRejection::VerdictNotOptimized(
            verdict.to_string(),
        ));
    }
    if verdict == "PGO-ONLY" && doc.get("bolt_applied").and_then(|v| v.as_bool()) != Some(true) {
        let cause = doc
            .get("bolt_cause")
            .and_then(|v| v.as_str())
            .unwrap_or("BOLT not applied");
        let is_skipped = cause.starts_with("BOLT_SKIPPED:")
            || cause == "BOLT not applied"
            || doc.get("verdict_reason").and_then(|v| v.as_str()) == Some("bolt_not_applied");
        if !is_skipped {
            return Err(CeremonyProofRejection::CeremonyBoltFailed(
                cause.to_string(),
            ));
        }
    }

    let lbr = doc.get("bolt_lbr");
    let samples = lbr.and_then(|l| l.get("samples")).and_then(|s| {
        s.as_str()
            .map(|v| v.to_string())
            .or_else(|| s.as_u64().map(|u| u.to_string()))
    });
    let fdata_sha = lbr
        .and_then(|l| l.get("fdata_sha256"))
        .and_then(|s| s.as_str())
        .map(|s| s.to_string());

    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let hex = digest_to_hex(hasher.finalize());
    let proof_id = format!("ab-opt-ceremony:{}", &hex[..16.min(hex.len())]);

    Ok((proof_id, samples, fdata_sha, verdict.to_string()))
}

/// Parse ab-opt-ceremony-receipt.json to extract `(proof_id, lbr_samples, lbr_fdata_sha256)`.
pub fn parse_ab_opt_ceremony_receipt<P: AsRef<Path>>(
    path: P,
) -> Option<(String, Option<String>, Option<String>)> {
    validate_ab_opt_ceremony_receipt(path, None, None)
        .ok()
        .map(|(proof_id, samples, fdata, _)| (proof_id, samples, fdata))
}

/// Fail-closed validation of PGO profiling workload receipt and log.
pub fn validate_pgo_workload<P: AsRef<Path>>(
    receipt_path: P,
    log_path: Option<&Path>,
) -> Result<String, String> {
    let path = receipt_path.as_ref();
    let content = fs::read_to_string(path)
        .map_err(|e| format!("cannot read PGO receipt {}: {e}", path.display()))?;
    let doc: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| format!("cannot parse PGO receipt {}: {e}", path.display()))?;
    if doc.get("status").and_then(|v| v.as_str()) != Some("SUCCESS") {
        return Err("PGO workload status must be SUCCESS".to_string());
    }
    let total_scenarios = doc
        .get("total_scenarios")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if total_scenarios < 12 {
        return Err(format!(
            "PGO workload total_scenarios = {total_scenarios} (required >= 12)"
        ));
    }
    let total_callbacks = doc
        .get("total_callbacks")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if total_callbacks == 0 {
        return Err("PGO workload executed 0 callbacks".to_string());
    }
    if content.contains(": NaN")
        || content.contains(": Infinity")
        || content.contains(": -Infinity")
    {
        return Err("PGO receipt contains NaN or Infinity".to_string());
    }
    if let Some(Ok(log_content)) = log_path.map(fs::read_to_string) {
        if log_content.contains("Output clipping detected") {
            return Err("PGO workload log detected audio clipping".to_string());
        }
        if log_content.contains("FATAL:") || log_content.contains("panicked at") {
            return Err("PGO workload log detected errors/panics".to_string());
        }
    }
    Ok(format!(
        "PGO workload valid: scenarios={total_scenarios} callbacks={total_callbacks}"
    ))
}

/// Parse `pgo-workload-receipt.json` if present.
pub fn parse_pgo_workload_receipt<P: AsRef<Path>>(
    path: P,
    log_path: Option<&Path>,
    clipping_phase1: Option<u64>,
    clipping_bolt: Option<u64>,
) -> Option<PgoWorkloadInfo> {
    let r_path = path.as_ref();
    let content = fs::read_to_string(r_path).ok()?;
    let doc: serde_json::Value = serde_json::from_str(&content).ok()?;
    let status = doc
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("UNKNOWN")
        .to_string();
    let gain = doc.get("excitation_gain").and_then(|g| g.as_f64());
    let scenarios = doc.get("total_scenarios").and_then(|s| s.as_u64());
    let callbacks = doc.get("total_callbacks").and_then(|c| c.as_u64());
    let receipt_sha256 = Some(hash_file(r_path).ok()?);
    let log_sha256 = match log_path {
        Some(p) => Some(hash_file(p).ok()?),
        None => None,
    };
    Some(PgoWorkloadInfo {
        status,
        excitation_gain: gain,
        total_scenarios: scenarios,
        total_callbacks: callbacks,
        clipping_count_phase1: clipping_phase1,
        clipping_count_bolt: clipping_bolt,
        log_sha256,
        receipt_sha256,
    })
}

/// Parse codegen metrics json file: returns `(symbols, targets_matched, targets_total)`.
pub fn parse_codegen_metrics<P: AsRef<Path>>(path: P) -> Option<(u64, u64, u64)> {
    let content = fs::read_to_string(path).ok()?;
    let doc: serde_json::Value = serde_json::from_str(&content).ok()?;
    let symbols = doc.get("symbols").and_then(|s| s.as_u64())?;
    let matched = doc.get("targets_matched").and_then(|m| m.as_u64())?;
    let total = doc.get("targets_total").and_then(|t| t.as_u64())?;
    Some((symbols, matched, total))
}

/// Compare pre and post codegen metrics. Returns `(verdict, pre_symbols, post_symbols)`.
pub fn compare_codegen(
    pre_path: Option<&Path>,
    post_path: Option<&Path>,
) -> (String, Option<u64>, Option<u64>) {
    let pre = pre_path.and_then(parse_codegen_metrics);
    let post = post_path.and_then(parse_codegen_metrics);
    let pre_syms = pre.map(|(s, _, _)| s);
    let post_syms = post.map(|(s, _, _)| s);

    let verdict = match (pre, post) {
        (None, None) => "absent".to_string(),
        (None, Some(_)) => "post_only".to_string(),
        (Some(_), None) => "pre_only".to_string(),
        (Some((pre_s, pre_m, _)), Some((post_s, post_m, _))) => {
            let fewer_targets = post_m < pre_m;
            let fewer_symbols = post_s < pre_s;
            if fewer_targets && fewer_symbols {
                "post_has_fewer_symbols_and_targets".to_string()
            } else if fewer_targets {
                "post_has_fewer_targets".to_string()
            } else if fewer_symbols {
                "post_has_fewer_symbols".to_string()
            } else {
                "match".to_string()
            }
        }
    };

    (verdict, pre_syms, post_syms)
}

/// Extract the `NeuralAmpModeler-rs` provenance from `Cargo.lock`.
///
/// The lockfile is the single source of truth: a crates.io dependency declares
/// `source = "registry+..."` plus a checksum; a path dependency has neither.
pub fn extract_engine_provenance(cargo_lock_path: &Path) -> EngineProvenance {
    let Ok(content) = fs::read_to_string(cargo_lock_path) else {
        return EngineProvenance {
            dependency_type: "missing_lockfile".to_string(),
            version: "unknown".to_string(),
            checksum: None,
            resolved_commit: None,
            resolved_dirty: None,
            pinned_commit: None,
        };
    };
    let mut in_pkg = false;
    let mut version = "unknown".to_string();
    let mut checksum = None;
    let mut dep_type = "workspace_or_path".to_string();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            in_pkg = false;
        } else if trimmed == "name = \"NeuralAmpModeler-rs\"" {
            in_pkg = true;
        } else if in_pkg {
            if let Some(v) = trimmed.strip_prefix("version = \"") {
                version = v.trim_end_matches('"').to_string();
            } else if let Some(s) = trimmed.strip_prefix("source = \"") {
                let src = s.trim_end_matches('"');
                if src.starts_with("registry+") {
                    dep_type = "crates.io".to_string();
                } else if src.starts_with("git+") {
                    dep_type = "git".to_string();
                } else {
                    dep_type = src.to_string();
                }
            } else if let Some(c) = trimmed.strip_prefix("checksum = \"") {
                checksum = Some(c.trim_end_matches('"').to_string());
            } else if trimmed.starts_with("[[") {
                break;
            }
        }
    }
    EngineProvenance {
        dependency_type: dep_type,
        version,
        checksum,
        resolved_commit: None,
        resolved_dirty: None,
        pinned_commit: None,
    }
}

/// Identity of the engine source actually consumed by a path dependency.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EngineSourceIdentity {
    pub resolved_commit: Option<String>,
    pub resolved_dirty: Option<bool>,
    pub pinned_commit: Option<String>,
}

/// Path declared for `NeuralAmpModeler-rs` under `[patch.crates-io]`, if any.
pub fn engine_patch_path(cargo_toml: &str) -> Option<String> {
    let mut in_patch = false;
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_patch = trimmed == "[patch.crates-io]";
            continue;
        }
        if in_patch && trimmed.starts_with("NeuralAmpModeler-rs") {
            let rest = trimmed.split_once("path")?.1;
            let start = rest.find('"')? + 1;
            let end = start + rest[start..].find('"')?;
            return Some(rest[start..end].to_string());
        }
    }
    None
}

/// `ENGINE_COMMIT` declared in a `variables.env` file.
pub fn pinned_engine_commit(variables_env: &str) -> Option<String> {
    variables_env.lines().find_map(|line| {
        let value = line.trim().strip_prefix("ENGINE_COMMIT=")?;
        Some(value.trim().trim_matches('"').to_string())
    })
}

fn git_in_repo_root(dir: &Path, args: &[&str]) -> Option<String> {
    let canonical = fs::canonicalize(dir).ok()?;
    let top = git_stdout(&canonical, &["rev-parse", "--show-toplevel"])?;
    if fs::canonicalize(top).ok()? != canonical {
        return None;
    }
    git_stdout(&canonical, args)
}

fn git_stdout(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Resolve the engine source actually used by the project's `[patch.crates-io]`
/// path, comparing its HEAD and worktree state with `variables.env` `ENGINE_COMMIT`.
/// Only the path declared by the project is followed; no sibling layout is assumed.
pub fn resolve_engine_identity(project_root: &Path) -> EngineSourceIdentity {
    let pinned_commit = fs::read_to_string(project_root.join("variables.env"))
        .ok()
        .and_then(|s| pinned_engine_commit(&s));
    let Some(patch) = fs::read_to_string(project_root.join("Cargo.toml"))
        .ok()
        .and_then(|s| engine_patch_path(&s))
    else {
        return EngineSourceIdentity {
            pinned_commit,
            ..EngineSourceIdentity::default()
        };
    };
    let engine_dir = project_root.join(patch);
    let resolved_commit = git_in_repo_root(&engine_dir, &["rev-parse", "HEAD"]);
    let resolved_dirty =
        git_in_repo_root(&engine_dir, &["status", "--porcelain"]).map(|status| !status.is_empty());
    EngineSourceIdentity {
        resolved_commit,
        resolved_dirty,
        pinned_commit,
    }
}

impl EngineProvenance {
    /// Attaches resolved local/git repository identity metadata when not sourced from `crates.io`.
    pub fn with_identity(mut self, identity: EngineSourceIdentity) -> Self {
        if self.dependency_type != "crates.io" {
            self.resolved_commit = identity.resolved_commit;
            self.resolved_dirty = identity.resolved_dirty;
            self.pinned_commit = identity.pinned_commit;
        }
        self
    }

    /// Crates.io sources are pinned only when a valid 64-char hex SHA-256
    /// lockfile checksum is recorded. Path or git sources are pinned only when
    /// the resolved HEAD equals `ENGINE_COMMIT` and the tree is clean.
    pub fn is_pinned(&self) -> bool {
        if self.dependency_type == "crates.io" {
            return self
                .checksum
                .as_deref()
                .is_some_and(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        match (
            &self.resolved_commit,
            &self.pinned_commit,
            self.resolved_dirty,
        ) {
            (Some(resolved), Some(pinned), Some(false)) => resolved == pinned,
            _ => false,
        }
    }
}
