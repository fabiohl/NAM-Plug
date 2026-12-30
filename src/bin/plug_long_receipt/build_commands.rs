// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use std::env;
use std::fs;
use std::path::Path;
use std::process::exit;

use nam_plug::receipt::build::{
    BuildArtifacts, BuildOptimizations, BuildProvenance, BuildReceipt, PackageInfo,
    compare_codegen, extract_engine_provenance, hash_file, parse_pgo_workload_receipt,
    resolve_engine_identity, validate_ab_opt_ceremony_receipt, validate_pgo_workload,
};
use neural_amp_modeler_rs::testing::receipt::now_iso8601;

use crate::common::{die_usage, parse_flags, required, write_file};
use crate::compile_provenance::load_compile_provenance;

pub(crate) fn cmd_pgo_check(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("pgo-check", &e),
    };
    let receipt = match required(&flags, "receipt") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("pgo-check", &e),
    };
    let log = flags.get("log").cloned();
    match validate_pgo_workload(&receipt, log.as_deref().map(Path::new)) {
        Ok(summary) => {
            println!("PGO_RECEIPT: PASS {summary}");
            exit(0);
        }
        Err(e) => {
            eprintln!("PGO_RECEIPT: FAIL {e}");
            exit(1);
        }
    }
}

pub(crate) fn cmd_ceremony_proof(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("ceremony-proof", &e),
    };
    let receipt = match required(&flags, "receipt") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("ceremony-proof", &e),
    };
    let git_sha = flags.get("git-sha").map(|s| s.as_str());
    let cargo_lock = flags.get("cargo-lock-sha256").map(|s| s.as_str());

    match validate_ab_opt_ceremony_receipt(&receipt, git_sha, cargo_lock) {
        Ok((_proof_id, _samples, _fdata_sha, verdict)) => {
            println!("{verdict}");
            exit(0);
        }
        Err(rejection) => {
            eprintln!("CEREMONY_PROOF_REJECTED: {}", rejection.reason_code());
            exit(1);
        }
    }
}

/// Appends optimization gaps only for non-canonical states (genuine missing
/// PGO/BOLT outside clean `fallback_pgo_only` / `fallback_plain` verdicts).
pub(crate) fn push_optimization_gaps(
    gaps: &mut Vec<String>,
    pgo_applied: bool,
    bolt_applied: bool,
    bolt_status: &str,
    bolt_proof: &str,
) {
    let clean_bolt_fallback = bolt_proof == "fallback_plain" || bolt_proof == "fallback_pgo_only";
    if !pgo_applied && bolt_proof != "fallback_plain" {
        gaps.push("pgo_not_applied".to_string());
    }
    if bolt_status == "not_proven" && !clean_bolt_fallback {
        gaps.push("bolt_not_proven".to_string());
    } else if !bolt_applied && !clean_bolt_fallback {
        gaps.push("bolt_not_applied".to_string());
    }
}

struct BuildReceiptInputs {
    out: String,
    artifact_path_str: String,
    pkg_name: String,
    pkg_version: String,
    git_commit: String,
    git_branch: String,
    git_dirty: bool,
    cargo_lock: String,
    rustc_version: String,
    rustc_vv: Option<String>,
    cargo_version: Option<String>,
    target: Option<String>,
    profile: Option<String>,
    features: Option<Vec<String>>,
    rustflags: String,
    compile_provenance_path: Option<String>,
    compiled_so_path: Option<String>,
    pgo_status: String,
    bolt_status: String,
    bolt_version: Option<String>,
    bolt_profile: Option<String>,
    ceremony_receipt: Option<String>,
    pgo_workload_receipt: Option<String>,
    pgo_workload_log: Option<String>,
    clipping_phase1: Option<u64>,
    clipping_bolt: Option<u64>,
    codegen_csv_pre: Option<String>,
    codegen_csv_post: Option<String>,
    pre_strip_artifact_path: Option<String>,
    tarball_path: Option<String>,
    flatpak_path: Option<String>,
    flatpak_compat_path: Option<String>,
    installed_path: Option<String>,
    strict: bool,
    run_id: Option<String>,
    gaps: Vec<String>,
}

impl BuildReceiptInputs {
    fn from_flags(flags: &std::collections::HashMap<String, String>) -> Self {
        let mut gaps = Vec::new();
        if let Some(g) = flags.get("gaps") {
            for item in g.split(',') {
                let item = item.trim();
                if !item.is_empty() {
                    gaps.push(item.to_string());
                }
            }
        }
        Self {
            out: flags
                .get("out")
                .cloned()
                .unwrap_or_else(|| "target/dist/build-receipt.json".to_string()),
            artifact_path_str: flags
                .get("artifact")
                .cloned()
                .unwrap_or_else(|| "target/dist/nam_plug.clap".to_string()),
            pkg_name: flags
                .get("package-name")
                .cloned()
                .unwrap_or_else(|| "nam-plug".to_string()),
            pkg_version: flags
                .get("package-version")
                .cloned()
                .unwrap_or_else(|| "1.0.0".to_string()),
            git_commit: flags
                .get("git-commit")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            git_branch: flags
                .get("git-branch")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            git_dirty: flags
                .get("git-dirty")
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false),
            cargo_lock: flags
                .get("cargo-lock")
                .cloned()
                .unwrap_or_else(|| "Cargo.lock".to_string()),
            rustc_version: flags
                .get("rustc-version")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            // Never invoke rustc/cargo from the receipt emitter environment: omitted
            // fields stay `None` so an unrecorded build cannot be attested retroactively.
            rustc_vv: flags
                .get("rustc-vv")
                .and_then(|v| BuildProvenance::normalize_recorded(v)),
            cargo_version: flags
                .get("cargo-version")
                .and_then(|v| BuildProvenance::normalize_recorded(v)),
            target: flags
                .get("target")
                .and_then(|v| BuildProvenance::normalize_recorded(v)),
            profile: flags
                .get("profile")
                .and_then(|v| BuildProvenance::normalize_recorded(v)),
            features: flags
                .get("features")
                .and_then(|v| BuildProvenance::parse_features(v)),
            rustflags: flags.get("rustflags").cloned().unwrap_or_default(),
            compile_provenance_path: flags.get("compile-provenance").cloned(),
            compiled_so_path: flags.get("compiled-so").cloned(),
            pgo_status: flags
                .get("pgo-status")
                .cloned()
                .unwrap_or_else(|| "skipped".to_string()),
            bolt_status: flags
                .get("bolt-status")
                .cloned()
                .unwrap_or_else(|| "skipped".to_string()),
            bolt_version: flags.get("bolt-version").cloned(),
            bolt_profile: flags.get("bolt-profile").cloned(),
            ceremony_receipt: flags.get("ceremony-receipt").cloned(),
            pgo_workload_receipt: flags.get("pgo-workload-receipt").cloned(),
            pgo_workload_log: flags.get("pgo-workload-log").cloned(),
            clipping_phase1: flags
                .get("clipping-count-phase1")
                .and_then(|c| c.parse::<u64>().ok()),
            clipping_bolt: flags
                .get("clipping-count-bolt")
                .and_then(|c| c.parse::<u64>().ok()),
            codegen_csv_pre: flags.get("codegen-csv-pre").cloned(),
            codegen_csv_post: flags.get("codegen-csv-post").cloned(),
            pre_strip_artifact_path: flags.get("pre-strip-artifact").cloned(),
            tarball_path: flags.get("tarball-path").cloned(),
            flatpak_path: flags.get("flatpak-path").cloned(),
            flatpak_compat_path: flags.get("flatpak-compat-path").cloned(),
            installed_path: flags.get("installed-path").cloned(),
            strict: flags.contains_key("strict"),
            run_id: flags
                .get("run-id")
                .cloned()
                .or_else(|| env::var("NAM_RUN_ID").ok()),
            gaps,
        }
    }
}

struct ToolchainFields {
    rustc_version: String,
    rustc_vv: Option<String>,
    cargo_version: Option<String>,
    target: Option<String>,
    profile: Option<String>,
    features: Option<Vec<String>>,
    rustflags: String,
    rustc_path: Option<String>,
    rustc_invocation_observed: Option<bool>,
}

fn apply_compile_provenance(
    cp_path_str: &str,
    compiled_so_path: Option<&str>,
    fields: &mut ToolchainFields,
    gaps: &mut Vec<String>,
) -> Result<(), String> {
    let cp = load_compile_provenance(Path::new(cp_path_str))?;
    let compiled_path_str = compiled_so_path
        .or(cp.artifact_path.as_deref())
        .ok_or_else(|| "missing --compiled-so path for compile provenance check".to_string())?;
    let actual_compiled_sha = hash_file(Path::new(compiled_path_str))
        .map_err(|e| format!("failed to hash compiled library {compiled_path_str}: {e}"))?;
    if cp.artifact_sha256.as_deref() != Some(actual_compiled_sha.as_str()) {
        return Err(format!(
            "compile provenance sha256 ({:?}) != compiled library ({actual_compiled_sha})",
            cp.artifact_sha256
        ));
    }
    if cp.observed {
        if cp.observed_so_sha256.as_deref() != Some(actual_compiled_sha.as_str()) {
            return Err(format!(
                "observed rustc output sha256 ({:?}) != compiled library ({actual_compiled_sha})",
                cp.observed_so_sha256
            ));
        }
        fields.rustc_path = cp.rustc_path;
        fields.rustc_version = cp.rustc_version.unwrap_or_else(|| "unknown".to_string());
        fields.rustc_vv = cp.rustc_vv;
        fields.cargo_version = cp.cargo_version;
        fields.target = cp.target;
        fields.profile = cp.profile;
        fields.features = cp.features;
        fields.rustflags = cp.rustflags.unwrap_or_default();
        fields.rustc_invocation_observed = Some(true);
    } else {
        gaps.push(
            cp.gap.unwrap_or_else(|| {
                "provenance_unverified:rustc_invocation_not_observed".to_string()
            }),
        );
        fields.rustc_path = None;
        fields.rustc_version = "unknown".to_string();
        fields.rustc_vv = None;
        fields.cargo_version = cp.cargo_version;
        fields.target = None;
        fields.profile = cp.profile;
        fields.features = None;
        fields.rustflags = "unknown".to_string();
        fields.rustc_invocation_observed = Some(false);
    }
    Ok(())
}

fn resolve_bolt_proof(
    ceremony_receipt: Option<&str>,
    git_commit: &str,
    cargo_lock_sha256: &str,
    bolt_status: &str,
    gaps: &mut Vec<String>,
) -> (String, Option<String>, Option<String>) {
    if let Some(cr) = ceremony_receipt {
        match validate_ab_opt_ceremony_receipt(cr, Some(git_commit), Some(cargo_lock_sha256)) {
            Ok((proof_id, samples, fdata, verdict)) => {
                if verdict == "UNOPTIMIZED" {
                    ("fallback_plain".to_string(), None, None)
                } else if verdict == "PGO-ONLY" || bolt_status == "not_proven" {
                    ("fallback_pgo_only".to_string(), None, None)
                } else {
                    (proof_id, samples, fdata)
                }
            }
            Err(e) => {
                if bolt_status == "applied" {
                    gaps.push("bolt_proof_unverified".to_string());
                    gaps.push("bolt_not_proven".to_string());
                }
                (format!("unverified:{}", e.reason_code()), None, None)
            }
        }
    } else if bolt_status == "not_proven" {
        ("fallback_pgo_only".to_string(), None, None)
    } else {
        if bolt_status == "applied" {
            gaps.push("bolt_proof_unverified".to_string());
            gaps.push("bolt_not_proven".to_string());
        }
        ("skipped".to_string(), None, None)
    }
}

fn hash_optional_path(path: Option<&String>) -> Option<String> {
    path.and_then(|p| hash_file(Path::new(p)).ok())
}

pub(crate) fn cmd_build_receipt(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("build-receipt", &e),
    };
    let mut input = BuildReceiptInputs::from_flags(&flags);
    let mut toolchain = ToolchainFields {
        rustc_version: input.rustc_version,
        rustc_vv: input.rustc_vv,
        cargo_version: input.cargo_version,
        target: input.target,
        profile: input.profile,
        features: input.features,
        rustflags: input.rustflags,
        rustc_path: None,
        rustc_invocation_observed: None,
    };

    if let Some(cp_path_str) = input.compile_provenance_path.as_deref()
        && let Err(e) = apply_compile_provenance(
            cp_path_str,
            input.compiled_so_path.as_deref(),
            &mut toolchain,
            &mut input.gaps,
        )
    {
        eprintln!("build-receipt: {e}");
        exit(1);
    }

    let art_path = Path::new(&input.artifact_path_str);
    if !art_path.exists() {
        eprintln!(
            "build-receipt: artifact not found: {}",
            input.artifact_path_str
        );
        exit(1);
    }

    let artifact_sha256 = match hash_file(art_path) {
        Ok(h) => h,
        Err(e) => {
            eprintln!(
                "build-receipt: failed to hash artifact {}: {e}",
                input.artifact_path_str
            );
            exit(1);
        }
    };

    let cargo_lock_path = Path::new(&input.cargo_lock);
    let cargo_lock_sha256 = hash_file(cargo_lock_path).unwrap_or_else(|_| "absent".to_string());
    let project_root = cargo_lock_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let engine_provenance = extract_engine_provenance(cargo_lock_path)
        .with_identity(resolve_engine_identity(project_root));

    let pre_strip_artifact_sha256 = hash_optional_path(input.pre_strip_artifact_path.as_ref());
    let tarball_sha256 = hash_optional_path(input.tarball_path.as_ref());
    let flatpak_sha256 = hash_optional_path(input.flatpak_path.as_ref());
    let flatpak_compat_sha256 = hash_optional_path(input.flatpak_compat_path.as_ref());
    let installed_sha256 = hash_optional_path(input.installed_path.as_ref());

    let (bolt_proof, bolt_lbr_samples, bolt_lbr_fdata_sha256) = resolve_bolt_proof(
        input.ceremony_receipt.as_deref(),
        &input.git_commit,
        &cargo_lock_sha256,
        &input.bolt_status,
        &mut input.gaps,
    );
    let bolt_profile_sha256 = hash_optional_path(input.bolt_profile.as_ref());

    let (codegen_comparison, pre_bolt_symbols, post_bolt_symbols) = compare_codegen(
        input.codegen_csv_pre.as_deref().map(Path::new),
        input.codegen_csv_post.as_deref().map(Path::new),
    );
    let pgo_workload = input.pgo_workload_receipt.as_deref().and_then(|r| {
        parse_pgo_workload_receipt(
            r,
            input.pgo_workload_log.as_deref().map(Path::new),
            input.clipping_phase1,
            input.clipping_bolt,
        )
    });

    let pgo_applied = input.pgo_status == "applied";
    let bolt_applied = input.bolt_status == "applied";
    let (bolt_lbr_samples, bolt_lbr_fdata_sha256) = if bolt_applied {
        (bolt_lbr_samples, bolt_lbr_fdata_sha256)
    } else {
        (None, None)
    };
    push_optimization_gaps(
        &mut input.gaps,
        pgo_applied,
        bolt_applied,
        &input.bolt_status,
        &bolt_proof,
    );

    // Strict parity with the sibling consumer's release gate: a path-patched
    // engine must resolve to the pinned commit (clean tree) or the receipt
    // is not trustworthy for release.
    if !engine_provenance.is_pinned() {
        input.gaps.push("engine_unpinned".to_string());
    }

    input.gaps.sort();
    input.gaps.dedup();

    let (status, _fatal_strict_gaps) = compute_build_status(&input.gaps, &bolt_proof, input.strict);

    let receipt = BuildReceipt {
        schema_version: "1.0.0".to_string(),
        timestamp_utc: now_iso8601(),
        status: status.clone(),
        strict_mode: input.strict,
        gaps: input.gaps,
        package: PackageInfo {
            name: input.pkg_name,
            version: input.pkg_version,
        },
        provenance: BuildProvenance {
            git_commit: input.git_commit,
            git_branch: input.git_branch,
            git_dirty: input.git_dirty,
            cargo_lock_sha256,
            rustc_version: toolchain.rustc_version,
            rustflags: toolchain.rustflags,
            run_id: input.run_id,
            rustc_vv: toolchain.rustc_vv,
            cargo_version: toolchain.cargo_version,
            target: toolchain.target,
            profile: toolchain.profile,
            features: toolchain.features,
            rustc_path: toolchain.rustc_path,
            rustc_invocation_observed: toolchain.rustc_invocation_observed,
        },
        engine_provenance,
        optimizations: BuildOptimizations {
            pgo_applied,
            bolt_applied,
            bolt_proof,
            bolt_profile_sha256,
            bolt_version: input.bolt_version,
            bolt_lbr_samples,
            bolt_lbr_fdata_sha256,
            codegen_comparison,
            pre_bolt_symbols,
            post_bolt_symbols,
        },
        pgo_workload,
        artifacts: BuildArtifacts {
            artifact_path: input.artifact_path_str,
            artifact_sha256: artifact_sha256.clone(),
            pre_strip_artifact_sha256,
            tarball_path: input.tarball_path,
            tarball_sha256,
            flatpak_path: input.flatpak_path,
            flatpak_sha256,
            flatpak_compat_path: input.flatpak_compat_path,
            flatpak_compat_sha256,
            installed_path: input.installed_path,
            installed_sha256,
        },
    };

    let json = match serde_json::to_string_pretty(&receipt) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("build-receipt: failed to serialize json: {e}");
            exit(1);
        }
    };

    if let Err(e) = write_file(&input.out, &json) {
        eprintln!("build-receipt: failed to write {}: {e}", input.out);
        exit(1);
    }

    if status == "FAILED" {
        eprintln!("BUILD_RECEIPT: FAIL rc=1 log={}", input.out);
        exit(1);
    } else {
        println!(
            "BUILD_RECEIPT: {status} log={} sha256={artifact_sha256}",
            input.out
        );
        exit(0);
    }
}

pub(crate) fn cmd_engine_check(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("engine-check", &e),
    };
    let cargo_lock = flags
        .get("cargo-lock")
        .cloned()
        .unwrap_or_else(|| "Cargo.lock".to_string());
    let strict = flags.contains_key("strict");
    let cargo_lock_path = Path::new(&cargo_lock);
    let project_root = cargo_lock_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ep = extract_engine_provenance(cargo_lock_path)
        .with_identity(resolve_engine_identity(project_root));
    if ep.is_pinned() {
        println!(
            "ENGINE_PINNED: dependency_type={} commit={}",
            ep.dependency_type,
            ep.resolved_commit.as_deref().unwrap_or(&ep.version)
        );
        exit(0);
    }
    eprintln!(
        "ENGINE_UNPINNED: dependency_type={} pinned={:?} resolved={:?} dirty={:?}",
        ep.dependency_type, ep.pinned_commit, ep.resolved_commit, ep.resolved_dirty
    );
    if strict {
        exit(1);
    }
    exit(0);
}

pub(crate) fn cmd_build_status(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("build-status", &e),
    };
    let receipt_path_str = match required(&flags, "receipt") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("build-status", &e),
    };
    let receipt_path = Path::new(&receipt_path_str);
    if !receipt_path.exists() {
        eprintln!("build-status: receipt file not found: {receipt_path_str}");
        exit(1);
    }
    let content = match fs::read_to_string(receipt_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("build-status: failed to read {receipt_path_str}: {e}");
            exit(1);
        }
    };
    let receipt: BuildReceipt = match serde_json::from_str(&content) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("build-status: invalid build receipt schema: {e}");
            exit(1);
        }
    };

    let expected_run_id = flags
        .get("run-id")
        .cloned()
        .or_else(|| env::var("NAM_RUN_ID").ok())
        .filter(|s| !s.is_empty());

    if let Some(expected) = expected_run_id {
        match &receipt.provenance.run_id {
            Some(rid) if rid == &expected => {}
            Some(rid) => {
                eprintln!("build-status: run_id mismatch: receipt={rid} != expected={expected}");
                exit(1);
            }
            None => {
                eprintln!("build-status: receipt missing run_id, expected={expected}");
                exit(1);
            }
        }
    }

    println!("BUILD_STATUS: {}", receipt.status);
    if let Some(rid) = &receipt.provenance.run_id {
        println!("BUILD_RUN_ID: {rid}");
    }
    let (_, non_fallback_gaps) = compute_build_status(
        &receipt.gaps,
        &receipt.optimizations.bolt_proof,
        receipt.strict_mode,
    );
    for gap in &receipt.gaps {
        if non_fallback_gaps.contains(gap) {
            println!("GAP: {gap}");
        } else {
            println!("FALLBACK_GAP: {gap}");
        }
    }
    exit(0);
}

pub(crate) fn compute_build_status(
    gaps: &[String],
    bolt_proof: &str,
    strict: bool,
) -> (String, Vec<String>) {
    let fatal_strict_gaps: Vec<String> = gaps
        .iter()
        .filter(|g| {
            if bolt_proof == "fallback_plain" {
                g.as_str() != "bolt_not_proven"
                    && g.as_str() != "pgo_not_applied"
                    && g.as_str() != "bolt_not_applied"
            } else if bolt_proof == "fallback_pgo_only" {
                g.as_str() != "bolt_not_proven" && g.as_str() != "bolt_not_applied"
            } else {
                true
            }
        })
        .cloned()
        .collect();

    let status = if !fatal_strict_gaps.is_empty() && strict {
        "FAILED".to_string()
    } else if !gaps.is_empty() {
        "PASS_WITH_GAPS".to_string()
    } else {
        "PASSED".to_string()
    };

    (status, fatal_strict_gaps)
}
