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

pub(crate) fn cmd_build_receipt(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("build-receipt", &e),
    };

    let out = flags
        .get("out")
        .cloned()
        .unwrap_or_else(|| "target/dist/build-receipt.json".to_string());
    let artifact_path_str = flags
        .get("artifact")
        .cloned()
        .unwrap_or_else(|| "target/dist/nam_plug.clap".to_string());
    let pkg_name = flags
        .get("package-name")
        .cloned()
        .unwrap_or_else(|| "nam-plug".to_string());
    let pkg_version = flags
        .get("package-version")
        .cloned()
        .unwrap_or_else(|| "1.0.0".to_string());
    let git_commit = flags
        .get("git-commit")
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());
    let git_branch = flags
        .get("git-branch")
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());
    let git_dirty = flags
        .get("git-dirty")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    let cargo_lock = flags
        .get("cargo-lock")
        .cloned()
        .unwrap_or_else(|| "Cargo.lock".to_string());
    let mut rustc_version = flags
        .get("rustc-version")
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());
    // Never invoke rustc/cargo from the receipt emitter environment: omitted
    // fields stay `None` so an unrecorded build cannot be attested retroactively.
    let mut rustc_vv = flags
        .get("rustc-vv")
        .and_then(|v| BuildProvenance::normalize_recorded(v));
    let mut cargo_version = flags
        .get("cargo-version")
        .and_then(|v| BuildProvenance::normalize_recorded(v));
    let mut target = flags
        .get("target")
        .and_then(|v| BuildProvenance::normalize_recorded(v));
    let mut profile = flags
        .get("profile")
        .and_then(|v| BuildProvenance::normalize_recorded(v));
    let mut features = flags
        .get("features")
        .and_then(|v| BuildProvenance::parse_features(v));
    let mut rustflags = flags.get("rustflags").cloned().unwrap_or_default();
    let compile_provenance_path = flags.get("compile-provenance").cloned();
    let compiled_so_path = flags.get("compiled-so").cloned();
    let mut rustc_path: Option<String> = None;
    let mut rustc_invocation_observed: Option<bool> = None;
    let pgo_status = flags
        .get("pgo-status")
        .cloned()
        .unwrap_or_else(|| "skipped".to_string());
    let bolt_status = flags
        .get("bolt-status")
        .cloned()
        .unwrap_or_else(|| "skipped".to_string());
    let bolt_version = flags.get("bolt-version").cloned();
    let bolt_profile = flags.get("bolt-profile").cloned();
    let ceremony_receipt = flags.get("ceremony-receipt").cloned();
    let pgo_workload_receipt = flags.get("pgo-workload-receipt").cloned();
    let pgo_workload_log = flags.get("pgo-workload-log").cloned();
    let clipping_phase1 = flags
        .get("clipping-count-phase1")
        .and_then(|c| c.parse::<u64>().ok());
    let clipping_bolt = flags
        .get("clipping-count-bolt")
        .and_then(|c| c.parse::<u64>().ok());
    let codegen_csv_pre = flags.get("codegen-csv-pre").cloned();
    let codegen_csv_post = flags.get("codegen-csv-post").cloned();
    let pre_strip_artifact_path = flags.get("pre-strip-artifact").cloned();
    let tarball_path = flags.get("tarball-path").cloned();
    let flatpak_path = flags.get("flatpak-path").cloned();
    let flatpak_compat_path = flags.get("flatpak-compat-path").cloned();
    let installed_path = flags.get("installed-path").cloned();
    let strict = flags.contains_key("strict");
    let run_id = flags
        .get("run-id")
        .cloned()
        .or_else(|| env::var("NAM_RUN_ID").ok());

    let mut gaps: Vec<String> = Vec::new();
    if let Some(g) = flags.get("gaps") {
        for item in g.split(',') {
            let item = item.trim();
            if !item.is_empty() {
                gaps.push(item.to_string());
            }
        }
    }

    if let Some(cp_path_str) = compile_provenance_path.as_deref() {
        let cp = match load_compile_provenance(Path::new(cp_path_str)) {
            Ok(cp) => cp,
            Err(e) => {
                eprintln!("build-receipt: {e}");
                exit(1);
            }
        };
        let compiled_path_str = compiled_so_path
            .as_deref()
            .or(cp.artifact_path.as_deref())
            .ok_or("missing --compiled-so path for compile provenance check");
        let compiled_path_str = match compiled_path_str {
            Ok(p) => p,
            Err(e) => {
                eprintln!("build-receipt: {e}");
                exit(1);
            }
        };
        let actual_compiled_sha = match hash_file(Path::new(compiled_path_str)) {
            Ok(h) => h,
            Err(e) => {
                eprintln!(
                    "build-receipt: failed to hash compiled library {compiled_path_str}: {e}"
                );
                exit(1);
            }
        };
        if cp.artifact_sha256.as_deref() != Some(actual_compiled_sha.as_str()) {
            eprintln!(
                "build-receipt: compile provenance sha256 ({:?}) != compiled library ({actual_compiled_sha})",
                cp.artifact_sha256
            );
            exit(1);
        }
        if cp.observed {
            if cp.observed_so_sha256.as_deref() != Some(actual_compiled_sha.as_str()) {
                eprintln!(
                    "build-receipt: observed rustc output sha256 ({:?}) != compiled library ({actual_compiled_sha})",
                    cp.observed_so_sha256
                );
                exit(1);
            }
            rustc_path = cp.rustc_path;
            rustc_version = cp.rustc_version.unwrap_or_else(|| "unknown".to_string());
            rustc_vv = cp.rustc_vv;
            cargo_version = cp.cargo_version;
            target = cp.target;
            profile = cp.profile;
            features = cp.features;
            rustflags = cp.rustflags.unwrap_or_default();
            rustc_invocation_observed = Some(true);
        } else {
            gaps.push(cp.gap.unwrap_or_else(|| {
                "provenance_unverified:rustc_invocation_not_observed".to_string()
            }));
            rustc_path = None;
            rustc_version = "unknown".to_string();
            rustc_vv = None;
            cargo_version = cp.cargo_version;
            target = None;
            profile = cp.profile;
            features = None;
            rustflags = "unknown".to_string();
            rustc_invocation_observed = Some(false);
        }
    }

    let art_path = Path::new(&artifact_path_str);
    if !art_path.exists() {
        eprintln!("build-receipt: artifact not found: {artifact_path_str}");
        exit(1);
    }

    let artifact_sha256 = match hash_file(art_path) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("build-receipt: failed to hash artifact {artifact_path_str}: {e}");
            exit(1);
        }
    };

    let cargo_lock_path = Path::new(&cargo_lock);
    let cargo_lock_sha256 = hash_file(cargo_lock_path).unwrap_or_else(|_| "absent".to_string());
    let project_root = cargo_lock_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let engine_provenance = extract_engine_provenance(cargo_lock_path)
        .with_identity(resolve_engine_identity(project_root));

    let pre_strip_artifact_sha256 = pre_strip_artifact_path
        .as_ref()
        .and_then(|p| hash_file(Path::new(p)).ok());
    let tarball_sha256 = tarball_path
        .as_ref()
        .and_then(|p| hash_file(Path::new(p)).ok());
    let flatpak_sha256 = flatpak_path
        .as_ref()
        .and_then(|p| hash_file(Path::new(p)).ok());
    let flatpak_compat_sha256 = flatpak_compat_path
        .as_ref()
        .and_then(|p| hash_file(Path::new(p)).ok());
    let installed_sha256 = installed_path
        .as_ref()
        .and_then(|p| hash_file(Path::new(p)).ok());

    let (bolt_proof, bolt_lbr_samples, bolt_lbr_fdata_sha256) = if let Some(cr) =
        ceremony_receipt.as_deref()
    {
        match validate_ab_opt_ceremony_receipt(cr, Some(&git_commit), Some(&cargo_lock_sha256)) {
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
    };

    let bolt_profile_sha256 = bolt_profile
        .as_ref()
        .and_then(|p| hash_file(Path::new(p)).ok());

    let (codegen_comparison, pre_bolt_symbols, post_bolt_symbols) = compare_codegen(
        codegen_csv_pre.as_deref().map(Path::new),
        codegen_csv_post.as_deref().map(Path::new),
    );

    let pgo_workload = pgo_workload_receipt.as_deref().and_then(|r| {
        parse_pgo_workload_receipt(
            r,
            pgo_workload_log.as_deref().map(Path::new),
            clipping_phase1,
            clipping_bolt,
        )
    });

    let pgo_applied = pgo_status == "applied";
    let bolt_applied = bolt_status == "applied";
    let (bolt_lbr_samples, bolt_lbr_fdata_sha256) = if bolt_applied {
        (bolt_lbr_samples, bolt_lbr_fdata_sha256)
    } else {
        (None, None)
    };
    push_optimization_gaps(
        &mut gaps,
        pgo_applied,
        bolt_applied,
        &bolt_status,
        &bolt_proof,
    );

    // Strict parity with the sibling consumer's release gate: a path-patched
    // engine must resolve to the pinned commit (clean tree) or the receipt
    // is not trustworthy for release.
    if !engine_provenance.is_pinned() {
        gaps.push("engine_unpinned".to_string());
    }

    gaps.sort();
    gaps.dedup();

    let (status, _fatal_strict_gaps) = compute_build_status(&gaps, &bolt_proof, strict);

    let receipt = BuildReceipt {
        schema_version: "1.0.0".to_string(),
        timestamp_utc: now_iso8601(),
        status: status.clone(),
        strict_mode: strict,
        gaps,
        package: PackageInfo {
            name: pkg_name,
            version: pkg_version,
        },
        provenance: BuildProvenance {
            git_commit,
            git_branch,
            git_dirty,
            cargo_lock_sha256,
            rustc_version,
            rustflags,
            run_id,
            rustc_vv,
            cargo_version,
            target,
            profile,
            features,
            rustc_path,
            rustc_invocation_observed,
        },
        engine_provenance,
        optimizations: BuildOptimizations {
            pgo_applied,
            bolt_applied,
            bolt_proof,
            bolt_profile_sha256,
            bolt_version,
            bolt_lbr_samples,
            bolt_lbr_fdata_sha256,
            codegen_comparison,
            pre_bolt_symbols,
            post_bolt_symbols,
        },
        pgo_workload,
        artifacts: BuildArtifacts {
            artifact_path: artifact_path_str,
            artifact_sha256: artifact_sha256.clone(),
            pre_strip_artifact_sha256,
            tarball_path,
            tarball_sha256,
            flatpak_path,
            flatpak_sha256,
            flatpak_compat_path,
            flatpak_compat_sha256,
            installed_path,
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

    if let Err(e) = write_file(&out, &json) {
        eprintln!("build-receipt: failed to write {out}: {e}");
        exit(1);
    }

    if status == "FAILED" {
        eprintln!("BUILD_RECEIPT: FAIL rc=1 log={out}");
        exit(1);
    } else {
        println!("BUILD_RECEIPT: {status} log={out} sha256={artifact_sha256}");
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
