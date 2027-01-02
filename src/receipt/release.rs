// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Release receipt generation and certification for NAM-Plug.
//!
//! Under the simplified pipeline, `build-release.sh` produces `target/dist/build-receipt.json`,
//! `tests-long.sh` produces `target/logs/long-audit-receipt.jsonl`, and `build-release.sh --certify`
//! (via `plug_long_receipt certify`) reconciles both receipts and writes the authoritative
//! `target/dist/release-receipt.json` with `status: CERTIFIED` or `status: REJECTED`.
//!
//! Certification enforces:
//! - Exact matching SHA-256 for the canonical artifact across disk, build receipt, and long audit.
//! - Strict mode in both receipts (zero unapproved deviations).
//! - Zero FAIL and zero GAP across all phases.
//! - Clean schema validation (`serde(deny_unknown_fields)`).
//! - Matching run identifier (`NAM_RUN_ID`) across receipts.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

mod validate;

use crate::receipt::LONG_ROSTER;
use crate::receipt::build::{
    BuildOptimizations, BuildProvenance, EngineProvenance, PackageInfo, PgoWorkloadInfo, hash_file,
};
use crate::receipt::long_artifact::{
    ARTIFACT_EXERCISED_KEY, ArtifactConsistency, verify_receipt_artifact,
};
use validate::{
    CertificationFindings, derive_verdict, hash_disk_artifact, resolve_release_sections,
    validate_build_receipt, validate_long_receipt,
};
fn now_iso8601() -> String {
    use std::time::SystemTime;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let days = secs / 86400;
    let time_of_day = secs % 86400;
    let hours = time_of_day / 3600;
    let minutes = (time_of_day % 3600) / 60;
    let seconds = time_of_day % 60;

    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hours:02}:{minutes:02}:{seconds:02}Z")
}

/// Authoritative release certification receipt (`target/dist/release-receipt.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseReceipt {
    pub schema_version: String,
    pub timestamp_utc: String,
    pub status: String,
    pub strict_mode: bool,
    #[serde(default)]
    pub fails: Vec<String>,
    #[serde(default)]
    pub gaps: Vec<String>,
    #[serde(default)]
    pub reasons: Vec<String>,
    pub package: PackageInfo,
    pub provenance: BuildProvenance,
    pub engine_provenance: EngineProvenance,
    pub optimizations: BuildOptimizations,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgo_workload: Option<PgoWorkloadInfo>,
    pub artifacts: ReleaseArtifacts,
    pub long_audit: ReleaseLongAudit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
}

/// Release artifact details and provenance status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseArtifacts {
    pub artifact_path: String,
    pub artifact_sha256: String,
    pub artifact_consistency: String,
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

/// Long-audit suite summary for release certification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseLongAudit {
    pub receipt_path: String,
    pub status: String,
    pub tests_executed: u64,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub phases: Vec<ReleaseLongPhaseSummary>,
}

/// Summary of a single long-audit phase.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseLongPhaseSummary {
    pub phase_id: String,
    pub name: String,
    pub status: String,
    pub duration_ms: u64,
    pub tests_executed: u64,
    #[serde(default)]
    pub gaps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_exercised: Option<bool>,
}

/// Re-checks a `CERTIFIED` release receipt against the bytes about to be installed.
/// Returns the verified artifact SHA-256, or every reconciliation problem found.
pub fn verify_release_receipt(
    release_path: &Path,
    artifact_path: &Path,
) -> Result<String, Vec<String>> {
    let receipt: ReleaseReceipt = fs::read_to_string(release_path)
        .map_err(|e| e.to_string())
        .and_then(|c| serde_json::from_str(&c).map_err(|e| e.to_string()))
        .map_err(|e| {
            vec![format!(
                "release receipt {} unreadable or invalid: {e}",
                release_path.display()
            )]
        })?;
    let actual = hash_file(artifact_path).map_err(|e| {
        vec![format!(
            "cannot hash artifact {}: {e}",
            artifact_path.display()
        )]
    })?;

    let mut problems = Vec::new();
    if receipt.status != "CERTIFIED" {
        problems.push(format!(
            "release receipt status is '{}', expected 'CERTIFIED'",
            receipt.status
        ));
    }
    if !receipt.fails.is_empty() || !receipt.gaps.is_empty() {
        problems.push("release receipt declares fails or gaps".to_string());
    }
    if receipt.artifacts.artifact_consistency != "match" {
        problems.push(format!(
            "release receipt artifact consistency is '{}', expected 'match'",
            receipt.artifacts.artifact_consistency
        ));
    }
    if actual != receipt.artifacts.artifact_sha256 {
        problems.push(format!(
            "artifact SHA-256 {actual} differs from release receipt {}",
            receipt.artifacts.artifact_sha256
        ));
    }
    match verify_receipt_artifact(Path::new(&receipt.long_audit.receipt_path), artifact_path) {
        ArtifactConsistency::Match { declared } if declared == actual => {}
        ArtifactConsistency::Mismatch { reason, .. }
        | ArtifactConsistency::Absent { reason }
        | ArtifactConsistency::Incomplete { reason, .. } => {
            problems.push(format!("long audit artifact provenance: {reason}"));
        }
        ArtifactConsistency::Match { .. } => {
            problems.push("long audit declares a different artifact SHA".to_string());
        }
    }
    match (
        receipt.provenance.run_id.as_deref(),
        receipt.long_audit.run_id.as_deref(),
    ) {
        (Some(build), Some(long)) if !build.is_empty() && build == long => {}
        _ => problems.push(
            "build and long audit run_id do not reconcile with the release receipt".to_string(),
        ),
    }
    if let Some(expected_run) = receipt
        .provenance
        .run_id
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        match fs::read_to_string(&receipt.long_audit.receipt_path) {
            Ok(content) => {
                let mut seen_phases = std::collections::HashSet::new();
                let mut row_count = 0usize;
                let mut phase3_exercised = false;
                for (idx, line) in content.lines().enumerate() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    row_count += 1;
                    let val = match serde_json::from_str::<serde_json::Value>(line) {
                        Ok(v) => v,
                        Err(e) => {
                            problems.push(format!(
                                "long audit line {} invalid JSON during install check: {e}",
                                idx + 1
                            ));
                            continue;
                        }
                    };
                    let pid = val.get("phase_id").and_then(|v| v.as_str()).unwrap_or("");
                    if pid.is_empty() || !seen_phases.insert(pid.to_string()) {
                        problems.push(format!(
                            "long audit line {} has empty or duplicate phase_id '{pid}'",
                            idx + 1
                        ));
                    }
                    if val.get("status").and_then(|v| v.as_str()) != Some("PASSED") {
                        problems.push(format!(
                            "long audit phase '{pid}' is not PASSED during install check"
                        ));
                    }
                    if val.get("run_id").and_then(|v| v.as_str()) != Some(expected_run) {
                        problems.push(format!(
                            "long audit line {} run_id does not match release receipt ({expected_run})",
                            idx + 1
                        ));
                    }
                    if let Some(gaps) = val.get("gaps").and_then(|v| v.as_array())
                        && gaps
                            .iter()
                            .any(|g| g.as_str().is_some_and(|s| !s.is_empty()))
                    {
                        problems.push(format!(
                            "long audit phase '{pid}' declares gaps during install check"
                        ));
                    }
                    if pid == "phase3"
                        && val.get(ARTIFACT_EXERCISED_KEY).and_then(|v| v.as_bool()) == Some(true)
                    {
                        phase3_exercised = true;
                    }
                }
                if row_count == 0 {
                    problems.push("long audit receipt is empty during install check".to_string());
                }
                for req in &LONG_ROSTER {
                    if !seen_phases.contains(*req) {
                        problems.push(format!(
                            "canonical phase '{req}' missing from long audit during install check"
                        ));
                    }
                }
                if !phase3_exercised {
                    problems.push(
                        "long audit phase3 does not declare artifact_exercised=true".to_string(),
                    );
                }
            }
            Err(e) => problems.push(format!(
                "cannot re-read long audit receipt {} during install check: {e}",
                receipt.long_audit.receipt_path
            )),
        }
    }
    for (label, path_opt, expected_opt) in [
        (
            "flatpak",
            receipt.artifacts.flatpak_path.as_deref(),
            receipt.artifacts.flatpak_sha256.as_deref(),
        ),
        (
            "flatpak compat",
            receipt.artifacts.flatpak_compat_path.as_deref(),
            receipt.artifacts.flatpak_compat_sha256.as_deref(),
        ),
    ] {
        match (path_opt, expected_opt) {
            (None, None) => {}
            (Some(path), Some(expected)) => match hash_file(path) {
                Ok(sha) if sha == expected => {}
                Ok(sha) => problems.push(format!(
                    "{label} SHA-256 mismatch at {path}: disk ({sha}) != release receipt ({expected})"
                )),
                Err(e) => problems.push(format!("cannot hash {label} at {path}: {e}")),
            },
            (Some(path), None) => {
                problems.push(format!("{label} at {path} has no SHA-256 in release receipt"));
            }
            (None, Some(_)) => {
                problems.push(format!("{label} SHA-256 is present without a path in release receipt"));
            }
        }
    }

    if problems.is_empty() {
        Ok(actual)
    } else {
        Err(problems)
    }
}

/// Flatpak bundle path declared by a release receipt; `None` when no bundle was packaged.
pub fn declared_flatpak_path(release_path: &Path) -> Result<Option<String>, String> {
    let content = fs::read_to_string(release_path).map_err(|e| e.to_string())?;
    let receipt: ReleaseReceipt = serde_json::from_str(&content).map_err(|e| e.to_string())?;
    Ok(receipt.artifacts.flatpak_path)
}

/// Compatibility-branch Flatpak bundle path declared by a release receipt; `None` when absent.
pub fn declared_flatpak_compat_path(release_path: &Path) -> Result<Option<String>, String> {
    let content = fs::read_to_string(release_path).map_err(|e| e.to_string())?;
    let receipt: ReleaseReceipt = serde_json::from_str(&content).map_err(|e| e.to_string())?;
    Ok(receipt.artifacts.flatpak_compat_path)
}

/// Evaluates release certification against canonical artifact, build receipt, and long audit receipt.
pub fn evaluate_certification(
    artifact_path: &Path,
    build_receipt_path: &Path,
    long_receipt_path: &Path,
    strict_requested: bool,
    expected_run_id: Option<&str>,
) -> ReleaseReceipt {
    let mut findings = CertificationFindings::default();

    let (actual_sha, art_exists) = hash_disk_artifact(artifact_path, &mut findings);
    let build_receipt_opt = validate_build_receipt(
        build_receipt_path,
        art_exists,
        &actual_sha,
        expected_run_id,
        &mut findings,
    );
    let (consistency_token, long_audit) = validate_long_receipt(
        long_receipt_path,
        artifact_path,
        art_exists,
        &actual_sha,
        expected_run_id,
        &mut findings,
    );

    if let (Some(br), Some(lr_rid)) = (&build_receipt_opt, &long_audit.run_id)
        && let Some(br_rid) = &br.provenance.run_id
        && !br_rid.is_empty()
        && !lr_rid.is_empty()
        && br_rid != lr_rid
    {
        findings
            .fails
            .push("run_id_mismatch_cross_receipts".to_string());
        findings.reasons.push(format!(
            "run_id mismatch between build receipt ({br_rid}) and long receipt ({lr_rid})"
        ));
    }

    let CertificationFindings {
        mut fails,
        mut gaps,
        mut reasons,
    } = findings;
    fails.sort();
    fails.dedup();
    gaps.sort();
    gaps.dedup();
    reasons.sort();
    reasons.dedup();

    let status = if fails.is_empty() && gaps.is_empty() {
        "CERTIFIED".to_string()
    } else {
        "REJECTED".to_string()
    };
    let sections = resolve_release_sections(
        build_receipt_opt,
        artifact_path,
        actual_sha,
        consistency_token,
    );
    let verdict = derive_verdict(&sections.optimizations);

    ReleaseReceipt {
        schema_version: "1.0.0".to_string(),
        timestamp_utc: now_iso8601(),
        status,
        strict_mode: strict_requested,
        fails,
        gaps,
        reasons,
        package: sections.package,
        provenance: sections.provenance,
        engine_provenance: sections.engine_provenance,
        optimizations: sections.optimizations,
        pgo_workload: sections.pgo_workload,
        artifacts: sections.artifacts,
        long_audit,
        verdict,
    }
}
