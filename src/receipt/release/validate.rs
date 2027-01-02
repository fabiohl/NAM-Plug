// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Receipt reconciliation and validation helpers for [`super::evaluate_certification`].

use std::fs;
use std::path::Path;

use super::{ReleaseArtifacts, ReleaseLongAudit, ReleaseLongPhaseSummary};
use crate::receipt::LONG_ROSTER;
use crate::receipt::build::{
    BuildOptimizations, BuildProvenance, BuildReceipt, EngineProvenance, PackageInfo,
    PgoWorkloadInfo, hash_file,
};
use crate::receipt::long_artifact::{
    ARTIFACT_EXERCISED_KEY, ARTIFACT_SHA256_KEY, ArtifactConsistency, verify_receipt_artifact,
};

#[derive(Default)]
pub(super) struct CertificationFindings {
    pub(super) fails: Vec<String>,
    pub(super) gaps: Vec<String>,
    pub(super) reasons: Vec<String>,
}

/// Hashes the canonical artifact on disk, recording failure tokens if absent or unreadable.
pub(super) fn hash_disk_artifact(
    artifact_path: &Path,
    findings: &mut CertificationFindings,
) -> (String, bool) {
    if !artifact_path.exists() {
        findings.fails.push("artifact_missing".to_string());
        findings
            .reasons
            .push(format!("artifact not found: {}", artifact_path.display()));
        return ("absent".to_string(), false);
    }
    match hash_file(artifact_path) {
        Ok(h) => (h, true),
        Err(e) => {
            findings.fails.push("artifact_hash_failed".to_string());
            findings
                .reasons
                .push(format!("failed to compute artifact SHA-256: {e}"));
            ("unknown".to_string(), true)
        }
    }
}

/// Reads and validates `build-receipt.json` against the disk artifact and expected run ID.
pub(super) fn validate_build_receipt(
    build_receipt_path: &Path,
    art_exists: bool,
    actual_sha: &str,
    expected_run_id: Option<&str>,
    findings: &mut CertificationFindings,
) -> Option<BuildReceipt> {
    if !build_receipt_path.exists() {
        findings.fails.push("build_receipt_missing".to_string());
        findings.reasons.push(format!(
            "build receipt not found: {}",
            build_receipt_path.display()
        ));
        return None;
    }
    let content = match fs::read_to_string(build_receipt_path) {
        Ok(c) => c,
        Err(e) => {
            findings.fails.push("build_receipt_read_failed".to_string());
            findings
                .reasons
                .push(format!("failed to read build receipt: {e}"));
            return None;
        }
    };
    let br = match serde_json::from_str::<BuildReceipt>(&content) {
        Ok(br) => br,
        Err(e) => {
            findings
                .fails
                .push("build_receipt_invalid_schema".to_string());
            findings.reasons.push(format!(
                "build receipt schema validation failed (serde deny_unknown_fields): {e}"
            ));
            return None;
        }
    };

    if art_exists && br.artifacts.artifact_sha256 != actual_sha {
        findings
            .fails
            .push("artifact_sha_mismatch_build".to_string());
        findings.reasons.push(format!(
            "artifact SHA-256 mismatch: actual disk ({actual_sha}) != build receipt ({})",
            br.artifacts.artifact_sha256
        ));
    }
    if !br.strict_mode {
        findings.fails.push("build_not_strict".to_string());
        findings
            .reasons
            .push("build receipt strict_mode is false; release requires strict build".to_string());
    }

    let is_proven_pgo_only = br.optimizations.pgo_applied
        && !br.optimizations.bolt_applied
        && br.optimizations.bolt_proof == "fallback_pgo_only";
    let is_proven_plain_only = !br.optimizations.pgo_applied
        && !br.optimizations.bolt_applied
        && br.optimizations.bolt_proof == "fallback_plain";
    let valid_status = br.status == "PASSED"
        || ((is_proven_pgo_only || is_proven_plain_only) && br.status == "PASS_WITH_GAPS");
    if !valid_status {
        findings.fails.push("build_status_not_passed".to_string());
        findings.reasons.push(format!(
            "build receipt status is '{}', expected 'PASSED'",
            br.status
        ));
    }
    if !br.engine_provenance.is_pinned() {
        findings.fails.push("build_engine_unpinned".to_string());
        findings.reasons.push(format!(
            "engine provenance is not pinned: dependency_type='{}' resolved_commit={:?} pinned_commit={:?} resolved_dirty={:?}",
            br.engine_provenance.dependency_type,
            br.engine_provenance.resolved_commit,
            br.engine_provenance.pinned_commit,
            br.engine_provenance.resolved_dirty
        ));
    }
    if br.provenance.git_dirty {
        findings.fails.push("build_worktree_dirty".to_string());
        findings.reasons.push(
            "build receipt provenance records git_dirty=true; a certified release must come from a clean worktree"
                .to_string(),
        );
    }
    for g in &br.gaps {
        if (g == "bolt_not_proven" || g == "bolt_not_applied")
            && (is_proven_pgo_only || is_proven_plain_only)
        {
            continue;
        }
        if g == "pgo_not_applied" && is_proven_plain_only {
            continue;
        }
        findings.gaps.push(format!("build:{g}"));
        findings
            .reasons
            .push(format!("build receipt declares gap: '{g}'"));
    }
    if br.optimizations.bolt_applied && br.optimizations.bolt_proof == "fallback_pgo_only" {
        findings.fails.push("build_verdict_mismatch".to_string());
        findings.reasons.push(
            "build receipt has bolt_applied=true but bolt_proof=fallback_pgo_only".to_string(),
        );
    }
    if (br.optimizations.pgo_applied || br.optimizations.bolt_applied)
        && br.optimizations.bolt_proof == "fallback_plain"
    {
        findings.fails.push("build_verdict_mismatch".to_string());
        findings.reasons.push(
            "build receipt has pgo_applied/bolt_applied=true but bolt_proof=fallback_plain"
                .to_string(),
        );
    }
    if br.provenance.run_id.as_deref().is_none_or(str::is_empty) {
        findings.fails.push("build_run_id_missing".to_string());
        findings.reasons.push(
            "build receipt provenance is missing run_id required for cross-receipt reconciliation"
                .to_string(),
        );
    }
    if !br.optimizations.pgo_applied && !is_proven_plain_only {
        findings.fails.push("unoptimized_verdict".to_string());
        findings.reasons.push(
            "build receipt optimizations reflect unoptimized verdict (pgo_applied=false)"
                .to_string(),
        );
    }
    if let Some(exp) = expected_run_id
        && !exp.is_empty()
        && let Some(br_run) = &br.provenance.run_id
        && br_run != exp
    {
        findings.fails.push("run_id_mismatch_build".to_string());
        findings.reasons.push(format!(
            "build receipt run_id ({br_run}) != expected ({exp})"
        ));
    }
    Some(br)
}

/// Validates artifact consistency against the long-audit receipt and records failure tokens.
fn record_long_artifact_consistency(
    long_receipt_path: &Path,
    artifact_path: &Path,
    art_exists: bool,
    actual_sha: &str,
    findings: &mut CertificationFindings,
) -> String {
    let consistency = verify_receipt_artifact(long_receipt_path, artifact_path);
    match &consistency {
        ArtifactConsistency::Match { declared } => {
            if art_exists && declared != actual_sha {
                findings
                    .fails
                    .push("artifact_sha_mismatch_long".to_string());
                findings.reasons.push(format!(
                    "long audit declared SHA ({declared}) != actual SHA ({actual_sha})"
                ));
            }
        }
        ArtifactConsistency::Mismatch {
            declared,
            actual,
            reason,
        } => {
            findings
                .fails
                .push("artifact_sha_mismatch_long".to_string());
            findings.reasons.push(format!(
                "long audit artifact mismatch (declared={declared:?}, actual={actual:?}): {reason}"
            ));
        }
        ArtifactConsistency::Absent { reason } => {
            findings.fails.push("long_artifact_absent".to_string());
            findings
                .reasons
                .push(format!("long audit artifact provenance absent: {reason}"));
        }
        ArtifactConsistency::Incomplete { reason, .. } => {
            findings.fails.push("long_artifact_incomplete".to_string());
            findings.reasons.push(format!(
                "long audit artifact provenance incomplete: {reason}"
            ));
        }
    }
    consistency.as_str().to_string()
}

/// Reads and validates every JSONL line of `long-audit-receipt.jsonl` and checks roster coverage.
pub(super) fn validate_long_receipt(
    long_receipt_path: &Path,
    artifact_path: &Path,
    art_exists: bool,
    actual_sha: &str,
    expected_run_id: Option<&str>,
    findings: &mut CertificationFindings,
) -> (String, ReleaseLongAudit) {
    let mut long_audit = ReleaseLongAudit {
        receipt_path: long_receipt_path.display().to_string(),
        status: "UNKNOWN".to_string(),
        tests_executed: 0,
        duration_ms: 0,
        run_id: None,
        phases: Vec::new(),
    };
    if !long_receipt_path.exists() {
        findings.fails.push("long_receipt_missing".to_string());
        findings.reasons.push(format!(
            "long audit receipt not found: {}",
            long_receipt_path.display()
        ));
        return ("absent".to_string(), long_audit);
    }

    let consistency_token = record_long_artifact_consistency(
        long_receipt_path,
        artifact_path,
        art_exists,
        actual_sha,
        findings,
    );
    let content = match fs::read_to_string(long_receipt_path) {
        Ok(c) => c,
        Err(e) => {
            findings.fails.push("long_receipt_read_failed".to_string());
            findings
                .reasons
                .push(format!("failed to read long audit receipt: {e}"));
            return (consistency_token, long_audit);
        }
    };

    let mut seen_phases = std::collections::HashSet::new();
    for (idx, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let val = match serde_json::from_str::<serde_json::Value>(line) {
            Ok(val) => val,
            Err(e) => {
                findings
                    .fails
                    .push(format!("long_receipt_line_{}_invalid", idx + 1));
                findings
                    .reasons
                    .push(format!("long audit line {} invalid JSON: {e}", idx + 1));
                continue;
            }
        };
        let pid = val
            .get("phase_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = val
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let status = val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let duration_ms = val.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
        let tests_executed = val
            .get("tests_executed")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let mut phase_gaps = Vec::new();
        if let Some(arr) = val.get("gaps").and_then(|v| v.as_array()) {
            for g in arr {
                if let Some(s) = g.as_str()
                    && !s.is_empty()
                {
                    phase_gaps.push(s.to_string());
                    findings.gaps.push(format!("{pid}:{s}"));
                    findings
                        .reasons
                        .push(format!("long audit phase '{pid}' declares gap: '{s}'"));
                }
            }
        }
        let art_sha = val
            .get(ARTIFACT_SHA256_KEY)
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let art_exercised = val.get(ARTIFACT_EXERCISED_KEY).and_then(|v| v.as_bool());

        match val.get("run_id").and_then(|v| v.as_str()) {
            Some(rid) if !rid.is_empty() => {
                if let Some(prev) = long_audit.run_id.as_deref()
                    && prev != rid
                {
                    findings.fails.push("run_id_mismatch_long".to_string());
                    findings.reasons.push(format!(
                        "long audit line {} run_id ({rid}) conflicts with previous line ({prev})",
                        idx + 1
                    ));
                }
                long_audit.run_id = Some(rid.to_string());
                if let Some(exp) = expected_run_id
                    && !exp.is_empty()
                    && rid != exp
                {
                    findings.fails.push("run_id_mismatch_long".to_string());
                    findings.reasons.push(format!(
                        "long audit line {} run_id ({rid}) != expected ({exp})",
                        idx + 1
                    ));
                }
            }
            _ => {
                findings.fails.push("run_id_missing_long".to_string());
                findings.reasons.push(format!(
                    "long audit line {} is missing non-empty run_id",
                    idx + 1
                ));
            }
        }
        if !pid.is_empty() && !seen_phases.insert(pid.clone()) {
            findings.fails.push(format!("long_phase_{pid}_duplicate"));
            findings.reasons.push(format!(
                "long audit line {} duplicates phase_id '{pid}'",
                idx + 1
            ));
        }
        if pid == "phase3" && art_exercised != Some(true) {
            findings
                .fails
                .push("long_phase3_artifact_not_exercised".to_string());
            findings
                .reasons
                .push("long audit phase3 must declare artifact_exercised=true".to_string());
        }
        if pid == "overall" {
            long_audit.status = status.clone();
            long_audit.tests_executed = tests_executed;
            long_audit.duration_ms = duration_ms;
        }
        if status != "PASSED" {
            findings
                .fails
                .push(format!("long_phase_{pid}_status_{status}"));
            findings.reasons.push(format!(
                "long audit phase '{pid}' status is '{status}', expected 'PASSED'"
            ));
        }
        long_audit.phases.push(ReleaseLongPhaseSummary {
            phase_id: pid,
            name,
            status,
            duration_ms,
            tests_executed,
            gaps: phase_gaps,
            artifact_sha256: art_sha,
            artifact_exercised: art_exercised,
        });
    }

    for req in &LONG_ROSTER {
        if !seen_phases.contains(*req) {
            findings.fails.push(format!("long_phase_{req}_missing"));
            findings.reasons.push(format!(
                "canonical phase '{req}' is missing from long audit receipt"
            ));
        }
    }
    (consistency_token, long_audit)
}

pub(super) struct ReleaseSections {
    pub(super) package: PackageInfo,
    pub(super) provenance: BuildProvenance,
    pub(super) engine_provenance: EngineProvenance,
    pub(super) optimizations: BuildOptimizations,
    pub(super) pgo_workload: Option<PgoWorkloadInfo>,
    pub(super) artifacts: ReleaseArtifacts,
}

/// Projects build receipt fields into the release receipt, falling back to placeholder metadata.
pub(super) fn resolve_release_sections(
    build_receipt_opt: Option<BuildReceipt>,
    artifact_path: &Path,
    actual_sha: String,
    consistency_token: String,
) -> ReleaseSections {
    if let Some(br) = build_receipt_opt {
        ReleaseSections {
            package: br.package,
            provenance: br.provenance,
            engine_provenance: br.engine_provenance,
            optimizations: br.optimizations,
            pgo_workload: br.pgo_workload,
            artifacts: ReleaseArtifacts {
                artifact_path: br.artifacts.artifact_path,
                artifact_sha256: br.artifacts.artifact_sha256,
                artifact_consistency: consistency_token,
                tarball_path: br.artifacts.tarball_path,
                tarball_sha256: br.artifacts.tarball_sha256,
                flatpak_path: br.artifacts.flatpak_path,
                flatpak_sha256: br.artifacts.flatpak_sha256,
                flatpak_compat_path: br.artifacts.flatpak_compat_path,
                flatpak_compat_sha256: br.artifacts.flatpak_compat_sha256,
                installed_path: br.artifacts.installed_path,
                installed_sha256: br.artifacts.installed_sha256,
            },
        }
    } else {
        ReleaseSections {
            package: PackageInfo {
                name: "nam-plug".to_string(),
                version: "unknown".to_string(),
            },
            provenance: BuildProvenance {
                git_commit: "unknown".to_string(),
                git_branch: "unknown".to_string(),
                git_dirty: true,
                cargo_lock_sha256: "unknown".to_string(),
                rustc_version: "unknown".to_string(),
                rustflags: String::new(),
                run_id: None,
                rustc_vv: None,
                cargo_version: None,
                target: None,
                profile: None,
                features: None,
                rustc_path: None,
                rustc_invocation_observed: None,
            },
            engine_provenance: EngineProvenance {
                dependency_type: "unknown".to_string(),
                version: "unknown".to_string(),
                checksum: None,
                resolved_commit: None,
                resolved_dirty: None,
                pinned_commit: None,
            },
            optimizations: BuildOptimizations {
                pgo_applied: false,
                bolt_applied: false,
                bolt_proof: "none".to_string(),
                bolt_profile_sha256: None,
                bolt_version: None,
                bolt_lbr_samples: None,
                bolt_lbr_fdata_sha256: None,
                codegen_comparison: "none".to_string(),
                pre_bolt_symbols: None,
                post_bolt_symbols: None,
            },
            pgo_workload: None,
            artifacts: ReleaseArtifacts {
                artifact_path: artifact_path.display().to_string(),
                artifact_sha256: actual_sha,
                artifact_consistency: consistency_token,
                tarball_path: None,
                tarball_sha256: None,
                flatpak_path: None,
                flatpak_sha256: None,
                flatpak_compat_path: None,
                flatpak_compat_sha256: None,
                installed_path: None,
                installed_sha256: None,
            },
        }
    }
}

pub(super) fn derive_verdict(optimizations: &BuildOptimizations) -> Option<String> {
    if optimizations.bolt_applied {
        Some("PGO+BOLT".to_string())
    } else if optimizations.pgo_applied && optimizations.bolt_proof == "fallback_pgo_only" {
        Some("PGO-ONLY".to_string())
    } else if !optimizations.pgo_applied
        && !optimizations.bolt_applied
        && optimizations.bolt_proof == "fallback_plain"
    {
        Some("PLAIN-ONLY".to_string())
    } else {
        None
    }
}
