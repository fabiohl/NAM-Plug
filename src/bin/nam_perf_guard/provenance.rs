// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Binding, completeness validation, and pairwise comparison of build provenance
//! for `nam_perf_guard`. Reuses `nam_plug::receipt::build::BuildReceipt` directly
//! and never queries `rustc` or `cargo` from the runtime environment.

use nam_plug::receipt::build::{BuildProvenance, BuildReceipt, EngineProvenance, hash_file};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::types::ArtifactBuildProvenance;

/// Allowed difference tokens for `--allow-diff`. Cleanliness (`git_dirty`,
/// `engine_dirty`), unpinned engines, missing/unknown values, artifact hashes,
/// host conditions, and scenario definitions can never be waived here.
pub(crate) const ALLOWED_DIFF_TOKENS: &[&str] = &[
    "toolchain",
    "git_commit",
    "cargo_lock_sha256",
    "engine",
    "rustflags",
    "features",
    "profile",
    "target",
    "optimizations",
];

pub(crate) fn parse_allow_diff(raw: &str, out: &mut BTreeSet<String>) -> Result<(), String> {
    let mut saw_any = false;
    for part in raw.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if !ALLOWED_DIFF_TOKENS.contains(&token) {
            return Err(format!(
                "invalid --allow-diff token '{token}' (allowed: {})",
                ALLOWED_DIFF_TOKENS.join(", ")
            ));
        }
        out.insert(token.to_string());
        saw_any = true;
    }
    if !saw_any {
        return Err(format!(
            "empty --allow-diff value (allowed: {})",
            ALLOWED_DIFF_TOKENS.join(", ")
        ));
    }
    Ok(())
}

/// Discovers the canonical `BuildReceipt` sitting beside `clap_path`:
/// `<clap_path>.build-receipt.json`, or `<parent>/build-receipt.json` when the
/// artifact uses the canonical filename `nam_plug.clap`.
pub(crate) fn discover_sidecar_receipt(clap_path: &Path) -> Option<PathBuf> {
    let mut sidecar_name = clap_path.as_os_str().to_os_string();
    sidecar_name.push(".build-receipt.json");
    let sidecar = PathBuf::from(sidecar_name);
    if sidecar.is_file() {
        return Some(sidecar);
    }
    let is_canonical = clap_path.file_name().and_then(|n| n.to_str()) == Some("nam_plug.clap");
    if is_canonical {
        let canonical = clap_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("build-receipt.json");
        if canonical.is_file() {
            return Some(canonical);
        }
    }
    None
}

/// Parses a `BuildReceipt` strictly (`deny_unknown_fields`) and verifies that
/// its `artifacts.artifact_sha256` exactly matches `clap_sha256`.
pub(crate) fn load_verified_build_receipt(
    label: &str,
    receipt_path: &Path,
    clap_sha256: &str,
) -> Result<ArtifactBuildProvenance, String> {
    let raw = fs::read_to_string(receipt_path).map_err(|e| {
        format!(
            "build_receipt_read_failed:{label}: cannot read {}: {e}",
            receipt_path.display()
        )
    })?;
    let receipt: BuildReceipt = serde_json::from_str(&raw).map_err(|e| {
        format!(
            "build_receipt_invalid:{label}: invalid schema in {}: {e}",
            receipt_path.display()
        )
    })?;
    let recorded_sha = receipt.artifacts.artifact_sha256.trim();
    if recorded_sha.is_empty() || recorded_sha != clap_sha256 {
        return Err(format!(
            "build_receipt_artifact_mismatch:{label}: receipt sha256 ({recorded_sha}) != artifact ({clap_sha256})"
        ));
    }
    let receipt_sha256 = hash_file(receipt_path).map_err(|e| {
        format!(
            "build_receipt_hash_failed:{label}: cannot hash {}: {e}",
            receipt_path.display()
        )
    })?;
    Ok(ArtifactBuildProvenance {
        receipt_path: receipt_path.display().to_string(),
        receipt_sha256,
        artifact_sha256: recorded_sha.to_string(),
        provenance: receipt.provenance,
        engine_provenance: receipt.engine_provenance,
        pgo_applied: receipt.optimizations.pgo_applied,
        bolt_applied: receipt.optimizations.bolt_applied,
        receipt_gaps: receipt.gaps,
    })
}

/// Resolves build provenance for one comparison side.
/// Precedence: explicit `--build-receipt-{a|b}` (also cross-checked against any
/// embedded provenance), embedded `report.build_provenance`, then sidecar
/// discovery beside `clap_path`. Never fails open on hash mismatch or invalid JSON.
pub(crate) fn resolve_side_provenance(
    label: &str,
    clap_path: &Path,
    clap_sha256: &str,
    embedded: Option<&ArtifactBuildProvenance>,
    explicit_receipt: Option<&Path>,
) -> Result<Option<ArtifactBuildProvenance>, String> {
    if let Some(emb) = embedded
        && emb.artifact_sha256.trim() != clap_sha256
    {
        return Err(format!(
            "build_receipt_artifact_mismatch:{label}: embedded report provenance sha256 ({}) != artifact ({clap_sha256})",
            emb.artifact_sha256.trim()
        ));
    }

    if let Some(explicit) = explicit_receipt {
        let loaded = load_verified_build_receipt(label, explicit, clap_sha256)?;
        if let Some(emb) = embedded
            && emb.receipt_sha256 != loaded.receipt_sha256
        {
            return Err(format!(
                "build_receipt_conflict:{label}: embedded receipt sha256 ({}) != explicit ({})",
                emb.receipt_sha256, loaded.receipt_sha256
            ));
        }
        return Ok(Some(loaded));
    }

    if let Some(emb) = embedded {
        return Ok(Some(emb.clone()));
    }

    match discover_sidecar_receipt(clap_path) {
        Some(path) => Ok(Some(load_verified_build_receipt(
            label,
            &path,
            clap_sha256,
        )?)),
        None => Ok(None),
    }
}

fn is_recorded_value(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && !t.eq_ignore_ascii_case("unknown")
        && !t.eq_ignore_ascii_case("none")
        && !t.eq_ignore_ascii_case("absent")
}

fn is_sha256_hex(s: &str) -> bool {
    let t = s.trim();
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_git_commit_hex(s: &str) -> bool {
    let t = s.trim();
    (7..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_rustc_vv(s: &str) -> bool {
    let norm = s.replace("\r\n", "\n");
    let mut has_header = false;
    let mut has_release = false;
    let mut has_commit = false;
    let mut has_host = false;
    for line in norm.lines() {
        let t = line.trim();
        if t.starts_with("rustc ") {
            has_header = true;
        } else if let Some(v) = t.strip_prefix("release:") {
            has_release = is_recorded_value(v);
        } else if let Some(v) = t.strip_prefix("commit-hash:") {
            has_commit = is_git_commit_hex(v);
        } else if let Some(v) = t.strip_prefix("host:") {
            has_host = is_recorded_value(v);
        }
    }
    has_header && has_release && has_commit && has_host
}

fn is_cargo_version(s: &str) -> bool {
    let norm = s.replace("\r\n", "\n");
    let first = norm.lines().next().map(str::trim).unwrap_or("");
    first.starts_with("cargo ") && is_recorded_value(first)
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_opt_str(opt: Option<&String>) -> Option<String> {
    opt.and_then(|s| BuildProvenance::normalize_recorded(s))
}

fn engine_identity_key(ep: &EngineProvenance) -> (String, String, Option<String>, Option<String>) {
    (
        ep.dependency_type.trim().to_string(),
        ep.version.trim().to_string(),
        ep.checksum
            .as_deref()
            .map(|c| c.trim().to_ascii_lowercase()),
        ep.resolved_commit
            .as_deref()
            .map(|c| c.trim().to_ascii_lowercase()),
    )
}

fn validate_engine(label: &str, ep: &EngineProvenance, gaps: &mut Vec<String>) -> bool {
    let mut ok = true;
    match ep.dependency_type.as_str() {
        "crates.io" => {
            if !is_recorded_value(&ep.version) || !ep.checksum.as_deref().is_some_and(is_sha256_hex)
            {
                gaps.push(format!("engine_unverified:{label}"));
                ok = false;
            }
        }
        "workspace_or_path" | "git" => {
            match ep.resolved_dirty {
                Some(true) => {
                    gaps.push(format!("engine_dirty:{label}"));
                    ok = false;
                }
                None => {
                    gaps.push(format!("engine_dirty_unknown:{label}"));
                    ok = false;
                }
                Some(false) => {}
            }
            if !ep.resolved_commit.as_deref().is_some_and(is_git_commit_hex) {
                gaps.push(format!("engine_commit_missing:{label}"));
                ok = false;
            }
            if !ep.is_pinned() {
                gaps.push(format!("engine_unpinned:{label}"));
                ok = false;
            }
        }
        _ => {
            gaps.push(format!("engine_unverified:{label}"));
            ok = false;
        }
    }
    ok
}

/// Validates completeness and cleanliness of one side's provenance. Returns
/// flags indicating which fields are sufficiently recorded for pairwise comparison.
struct ValidatedSide {
    git_commit: Option<String>,
    cargo_lock_sha256: Option<String>,
    rustc_vv: Option<String>,
    rustc_version: Option<String>,
    cargo_version: Option<String>,
    target: Option<String>,
    profile: Option<String>,
    rustflags: Option<String>,
    features: Option<Vec<String>>,
    engine_ok: bool,
}

fn validate_side(
    label: &str,
    abp: &ArtifactBuildProvenance,
    gaps: &mut Vec<String>,
) -> ValidatedSide {
    let p = &abp.provenance;
    let git_commit = if is_git_commit_hex(&p.git_commit) {
        Some(p.git_commit.trim().to_ascii_lowercase())
    } else {
        gaps.push(format!("provenance_missing:{label}:git_commit"));
        None
    };
    if p.git_dirty {
        gaps.push(format!("build_dirty:{label}"));
    }
    let cargo_lock_sha256 = if is_sha256_hex(&p.cargo_lock_sha256) {
        Some(p.cargo_lock_sha256.trim().to_ascii_lowercase())
    } else {
        gaps.push(format!("provenance_missing:{label}:cargo_lock_sha256"));
        None
    };
    let rustc_vv = match normalize_opt_str(p.rustc_vv.as_ref()) {
        Some(v) if is_rustc_vv(&v) => Some(v),
        _ => {
            gaps.push(format!("provenance_incomplete:{label}:rustc_vv"));
            None
        }
    };
    let rustc_version = if is_recorded_value(&p.rustc_version) {
        Some(p.rustc_version.trim().to_string())
    } else {
        gaps.push(format!("provenance_missing:{label}:rustc_version"));
        None
    };
    let cargo_version = match normalize_opt_str(p.cargo_version.as_ref()) {
        Some(v) if is_cargo_version(&v) => Some(v),
        _ => {
            gaps.push(format!("provenance_incomplete:{label}:cargo_version"));
            None
        }
    };
    let target = match normalize_opt_str(p.target.as_ref()) {
        Some(v) if is_recorded_value(&v) => Some(v),
        _ => {
            gaps.push(format!("provenance_incomplete:{label}:target"));
            None
        }
    };
    let profile = match normalize_opt_str(p.profile.as_ref()) {
        Some(v) if is_recorded_value(&v) => Some(v),
        _ => {
            gaps.push(format!("provenance_incomplete:{label}:profile"));
            None
        }
    };
    let rustflags = if p.rustflags.trim().eq_ignore_ascii_case("unknown") {
        gaps.push(format!("provenance_missing:{label}:rustflags"));
        None
    } else {
        Some(normalize_ws(&p.rustflags))
    };
    let features = match &p.features {
        Some(list) => {
            let mut norm: Vec<String> = list
                .iter()
                .map(|f| f.trim().to_string())
                .filter(|f| !f.is_empty())
                .collect();
            norm.sort();
            norm.dedup();
            Some(norm)
        }
        None => {
            gaps.push(format!("provenance_incomplete:{label}:features"));
            None
        }
    };
    let engine_ok = validate_engine(label, &abp.engine_provenance, gaps);
    if p.rustc_invocation_observed != Some(true) {
        gaps.push(format!(
            "provenance_unverified:{label}:rustc_invocation_not_observed"
        ));
    }
    for g in &abp.receipt_gaps {
        if g == "provenance_unverified" || g.starts_with("provenance_unverified:") {
            gaps.push(format!("{g}:{label}"));
        }
    }

    ValidatedSide {
        git_commit,
        cargo_lock_sha256,
        rustc_vv,
        rustc_version,
        cargo_version,
        target,
        profile,
        rustflags,
        features,
        engine_ok,
    }
}

fn check_field<T: PartialEq>(
    field: &str,
    allow_token: &str,
    va: Option<&T>,
    vb: Option<&T>,
    allowed: &BTreeSet<String>,
    observed: &mut Vec<String>,
    gaps: &mut Vec<String>,
) {
    if let (Some(a), Some(b)) = (va, vb)
        && a != b
    {
        observed.push(field.to_string());
        if !allowed.contains(allow_token) {
            gaps.push(format!("build_mismatch:{field}"));
        }
    }
}

/// Validates both sides' build provenance and compares invariants. Missing,
/// incomplete, dirty, unpinned, or undeclared differing fields emit typed GAPs.
pub(crate) fn compare_build_provenance(
    a: Option<&ArtifactBuildProvenance>,
    b: Option<&ArtifactBuildProvenance>,
    allowed_diffs: &BTreeSet<String>,
    observed_diffs: &mut Vec<String>,
    gaps: &mut Vec<String>,
) {
    if a.is_none() {
        gaps.push("build_provenance_missing:a".to_string());
    }
    if b.is_none() {
        gaps.push("build_provenance_missing:b".to_string());
    }
    let (Some(pa), Some(pb)) = (a, b) else {
        if let Some(pa) = a {
            let _ = validate_side("a", pa, gaps);
        }
        if let Some(pb) = b {
            let _ = validate_side("b", pb, gaps);
        }
        return;
    };

    let va = validate_side("a", pa, gaps);
    let vb = validate_side("b", pb, gaps);

    check_field(
        "rustc_vv",
        "toolchain",
        va.rustc_vv.as_ref(),
        vb.rustc_vv.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "rustc_version",
        "toolchain",
        va.rustc_version.as_ref(),
        vb.rustc_version.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "cargo_version",
        "toolchain",
        va.cargo_version.as_ref(),
        vb.cargo_version.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "git_commit",
        "git_commit",
        va.git_commit.as_ref(),
        vb.git_commit.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "cargo_lock_sha256",
        "cargo_lock_sha256",
        va.cargo_lock_sha256.as_ref(),
        vb.cargo_lock_sha256.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "target",
        "target",
        va.target.as_ref(),
        vb.target.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "profile",
        "profile",
        va.profile.as_ref(),
        vb.profile.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "rustflags",
        "rustflags",
        va.rustflags.as_ref(),
        vb.rustflags.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    check_field(
        "features",
        "features",
        va.features.as_ref(),
        vb.features.as_ref(),
        allowed_diffs,
        observed_diffs,
        gaps,
    );
    if va.engine_ok && vb.engine_ok {
        let ea = engine_identity_key(&pa.engine_provenance);
        let eb = engine_identity_key(&pb.engine_provenance);
        if ea != eb {
            observed_diffs.push("engine".to_string());
            if !allowed_diffs.contains("engine") {
                gaps.push("build_mismatch:engine".to_string());
            }
        }
    }
    if (pa.pgo_applied, pa.bolt_applied) != (pb.pgo_applied, pb.bolt_applied) {
        observed_diffs.push("optimizations".to_string());
        if !allowed_diffs.contains("optimizations") {
            gaps.push("build_mismatch:optimizations".to_string());
        }
    }
}
