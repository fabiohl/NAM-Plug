// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use super::host::sha256_of;
use super::measure::measure_scenario_with;
use super::provenance::{compare_build_provenance, parse_allow_diff, resolve_side_provenance};
use super::reference::{ReferenceSelection, select_reference_bytes};
use super::scenarios::scenario_configs;
use super::types::{
    ArtifactBuildProvenance, PerfCertificationReport, SMOKE_MEASUREMENT_CYCLES,
    SMOKE_WARMUP_CYCLES, ScenarioPerfMetrics,
};

pub(crate) fn usage() -> ! {
    eprintln!(
        "Usage:\n  \
         nam_perf_guard certify --clap <path-to-.clap> [--out <output.json>] \
         [--reference <previous-report.json>] [--p99-ratio-max <ratio>] [--p50-ratio-max <ratio>] \
         [--p99-noise-floor-us <microseconds>]\n  \
         nam_perf_guard smoke --clap <path-to-.clap>\n  \
         nam_perf_guard select-reference --clap <path-to-.clap> --reference <reference.json> \
         [--candidate <previous-report.json>]\n  \
         nam_perf_guard compare --clap-a <a.clap> --report-a <a.json> --clap-b <b.clap> --report-b <b.json> \
         [--build-receipt-a <a-build-receipt.json>] [--build-receipt-b <b-build-receipt.json>] \
         [--allow-diff <field[,field...]>] [--out <comparison.json>]\n  \
         nam_perf_guard contract (--check|--save) [<contract.json>]"
    );
    std::process::exit(1);
}

/// Runs every canonical scenario for a short, non-RT functional pass.
///
/// `smoke` reuses the certification load, activation, probe, and process paths
/// but deliberately ignores deadline/CV statistics: a hosted CI runner has no
/// deterministic jitter profile. It fails closed (`exit 1`) on any artifact load
/// error, `process_errors`, `status_rejected`, non-finite output, model/cabinet
/// probe failure, collapsed stereo chain, or a model swap not confirmed as applied.
pub(crate) fn run_smoke(args: &[String]) -> ExitCode {
    let mut clap_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--clap" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                clap_path = Some(PathBuf::from(&args[i]));
            }
            _ => usage(),
        }
        i += 1;
    }

    let clap_target = clap_path.unwrap_or_else(|| usage());
    if !clap_target.exists() {
        eprintln!(
            "❌ FATAL: Distributed CLAP artifact not found: {}",
            clap_target.display()
        );
        return ExitCode::from(1);
    }

    println!("========================================================================");
    println!("   NAM-Plug Distributed Artifact Functional Smoke (non-RT)              ");
    println!("========================================================================");
    println!("CLAP Artifact: {}", clap_target.display());
    println!(
        "Blocks: warmup={SMOKE_WARMUP_CYCLES} measured={SMOKE_MEASUREMENT_CYCLES} per scenario"
    );
    println!("------------------------------------------------------------------------");

    let scenarios = scenario_configs();
    let mut failed = 0usize;
    for sc in &scenarios {
        match measure_scenario_with(
            &clap_target,
            sc,
            SMOKE_WARMUP_CYCLES,
            SMOKE_MEASUREMENT_CYCLES,
        ) {
            Ok(metrics) => {
                let passed = metrics.process_errors == 0
                    && metrics.status_rejected == 0
                    && metrics.probe_passed
                    && metrics.cab_probe_passed
                    && metrics.swap_applied == metrics.swap_requests
                    && metrics.swap_probe_failures == 0;
                println!(
                    "{} [{}] probe={} (max_diff={:.3e}, lr_diff={:.3e}) cab_probe={} (cab_diff={:.3e}) process_errors={} status_rejected={} swaps_applied={}/{}",
                    if passed { "✓" } else { "✗" },
                    metrics.name,
                    if metrics.probe_passed { "PASS" } else { "FAIL" },
                    metrics.probe_max_abs_diff,
                    metrics.probe_stereo_max_diff,
                    if metrics.cab_probe_passed {
                        "PASS"
                    } else {
                        "FAIL"
                    },
                    metrics.cab_probe_max_abs_diff,
                    metrics.process_errors,
                    metrics.status_rejected,
                    metrics.swap_applied,
                    metrics.swap_requests,
                );
                if !passed {
                    failed += 1;
                }
            }
            Err(err) => {
                eprintln!("❌ FATAL: Scenario '{}' failed: {err}", sc.name);
                failed += 1;
            }
        }
    }

    println!("------------------------------------------------------------------------");
    if failed == 0 {
        println!(
            "Functional Smoke Result: PASS ({} scenarios, no deadline assertion)",
            scenarios.len()
        );
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "Functional Smoke Result: FAIL ({failed}/{} scenarios failed)",
            scenarios.len()
        );
        ExitCode::from(1)
    }
}

pub(crate) fn run_select_reference(args: &[String]) -> ExitCode {
    let mut clap_path: Option<PathBuf> = None;
    let mut reference_path: Option<PathBuf> = None;
    let mut candidate_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--clap" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                clap_path = Some(PathBuf::from(&args[i]));
            }
            "--reference" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                reference_path = Some(PathBuf::from(&args[i]));
            }
            "--candidate" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                candidate_path = Some(PathBuf::from(&args[i]));
            }
            _ => usage(),
        }
        i += 1;
    }

    let clap_target = clap_path.unwrap_or_else(|| usage());
    let ref_target = reference_path.unwrap_or_else(|| usage());
    if !clap_target.exists() {
        eprintln!(
            "❌ FATAL: Distributed CLAP artifact not found: {}",
            clap_target.display()
        );
        return ExitCode::from(1);
    }

    let clap_sha = match sha256_of(&clap_target) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("❌ FATAL: Failed to hash CLAP artifact: {err}");
            return ExitCode::from(1);
        }
    };

    let existing_bytes = fs::read(&ref_target).ok();
    let candidate_bytes = candidate_path.as_deref().and_then(|p| fs::read(p).ok());
    let existing_label = ref_target.display().to_string();
    let candidate_label = candidate_path
        .as_deref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();

    match select_reference_bytes(
        existing_bytes.as_deref(),
        &existing_label,
        candidate_bytes.as_deref(),
        &candidate_label,
        &clap_sha,
    ) {
        ReferenceSelection::Existing => {
            println!(
                "REFERENCE: existing path={} sha256={clap_sha}",
                ref_target.display()
            );
            ExitCode::SUCCESS
        }
        ReferenceSelection::PromoteCandidate(bytes) => {
            if let Some(parent) = ref_target.parent()
                && let Err(err) = fs::create_dir_all(parent)
            {
                eprintln!(
                    "❌ FATAL: cannot create reference directory {}: {err}",
                    parent.display()
                );
                return ExitCode::from(1);
            }
            if let Err(err) = fs::write(&ref_target, &bytes) {
                eprintln!(
                    "❌ FATAL: cannot write promoted reference {}: {err}",
                    ref_target.display()
                );
                return ExitCode::from(1);
            }
            println!(
                "REFERENCE: previous_report path={} sha256={clap_sha}",
                ref_target.display()
            );
            ExitCode::SUCCESS
        }
        ReferenceSelection::Missing(reason) => {
            println!("REFERENCE: missing reason={reason} sha256={clap_sha}");
            ExitCode::from(3)
        }
    }
}

#[derive(Serialize)]
pub(crate) struct CompareSide {
    clap_path: String,
    clap_sha256: String,
    report_path: String,
    report_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_provenance: Option<ArtifactBuildProvenance>,
}

#[derive(Serialize)]
pub(crate) struct ComparedScenario {
    name: String,
    a_p50_ns: f64,
    b_p50_ns: f64,
    p50_ratio: f64,
    a_p99_ns: f64,
    b_p99_ns: f64,
    p99_ratio: f64,
    a_max_ns: f64,
    b_max_ns: f64,
    max_ratio: f64,
}

#[derive(Serialize)]
pub(crate) struct CompareReport {
    schema_version: &'static str,
    scope: &'static str,
    status: &'static str,
    failures: Vec<String>,
    gaps: Vec<String>,
    declared_diffs: Vec<String>,
    observed_build_diffs: Vec<String>,
    a: CompareSide,
    b: CompareSide,
    scenarios: Vec<ComparedScenario>,
}

pub(crate) fn load_compare_side(
    label: &str,
    clap: &Path,
    report: &Path,
    explicit_build_receipt: Option<&Path>,
) -> Result<(CompareSide, PerfCertificationReport), String> {
    let clap_sha256 = sha256_of(clap).map_err(|e| format!("{label}: cannot hash artifact: {e}"))?;
    let bytes = fs::read(report)
        .map_err(|e| format!("{label}: cannot read report {}: {e}", report.display()))?;
    let report_sha256: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let parsed: PerfCertificationReport = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{label}: invalid report {}: {e}", report.display()))?;
    if parsed.clap_artifact_sha256.trim() != clap_sha256 {
        return Err(format!(
            "artifact_identity_mismatch:{label}: report sha256 ({}) != artifact ({clap_sha256})",
            parsed.clap_artifact_sha256.trim()
        ));
    }
    if parsed.overall_status == "FAIL" {
        return Err(format!("report_status_failed:{label}"));
    }
    let build_provenance = resolve_side_provenance(
        label,
        clap,
        &clap_sha256,
        parsed.build_provenance.as_ref(),
        explicit_build_receipt,
    )?;
    let side = CompareSide {
        clap_path: clap.display().to_string(),
        clap_sha256,
        report_path: report.display().to_string(),
        report_sha256,
        build_provenance,
    };
    Ok((side, parsed))
}

pub(crate) fn compare_scenarios(
    a: &PerfCertificationReport,
    b: &PerfCertificationReport,
    gaps: &mut Vec<String>,
) -> Vec<ComparedScenario> {
    let by_name: BTreeMap<&str, &ScenarioPerfMetrics> =
        b.scenarios.iter().map(|s| (s.name.as_str(), s)).collect();
    let names_a: std::collections::BTreeSet<&str> =
        a.scenarios.iter().map(|s| s.name.as_str()).collect();
    if names_a.len() != a.scenarios.len()
        || names_a.len() != by_name.len()
        || names_a.iter().any(|n| !by_name.contains_key(n))
    {
        gaps.push("scenario_set_mismatch".to_string());
    }
    let mut out = Vec::new();
    for sa in &a.scenarios {
        let Some(sb) = by_name.get(sa.name.as_str()) else {
            continue;
        };
        let checks: [(&str, String, String); 8] = [
            ("topology", sa.topology.clone(), sb.topology.clone()),
            ("channels", sa.channels.clone(), sb.channels.clone()),
            (
                "sample_rate",
                format!("{}", sa.sample_rate),
                format!("{}", sb.sample_rate),
            ),
            (
                "block_size",
                format!("{}", sa.block_size),
                format!("{}", sb.block_size),
            ),
            ("oversample", sa.oversample.clone(), sb.oversample.clone()),
            ("cabinet", sa.cabinet.clone(), sb.cabinet.clone()),
            ("events", sa.events.clone(), sb.events.clone()),
            (
                "iterations",
                format!("{}", sa.iterations),
                format!("{}", sb.iterations),
            ),
        ];
        for (field, va, vb) in checks {
            if va != vb {
                gaps.push(format!("scenario_config_mismatch:{}:{field}", sa.name));
            }
        }
        let finite = |v: f64| v.is_finite() && v > 0.0;
        if !(finite(sa.p99_ns) && finite(sb.p99_ns)) {
            gaps.push(format!("p99_missing:{}", sa.name));
            continue;
        }
        out.push(ComparedScenario {
            name: sa.name.clone(),
            a_p50_ns: sa.p50_ns,
            b_p50_ns: sb.p50_ns,
            p50_ratio: sb.p50_ns / sa.p50_ns,
            a_p99_ns: sa.p99_ns,
            b_p99_ns: sb.p99_ns,
            p99_ratio: sb.p99_ns / sa.p99_ns,
            a_max_ns: sa.max_ns,
            b_max_ns: sb.max_ns,
            max_ratio: sb.max_ns / sa.max_ns,
        });
    }
    out
}

pub(crate) fn compare_hosts(
    a: &PerfCertificationReport,
    b: &PerfCertificationReport,
    gaps: &mut Vec<String>,
) {
    let (ha, hb) = (&a.host, &b.host);
    let fields: [(&str, String, String); 7] = [
        (
            "bench_core",
            format!("{:?}", ha.bench_core),
            format!("{:?}", hb.bench_core),
        ),
        (
            "governor",
            format!("{:?}", ha.governor),
            format!("{:?}", hb.governor),
        ),
        (
            "cpu_isolated",
            ha.cpu_isolated.clone(),
            hb.cpu_isolated.clone(),
        ),
        (
            "irq_isolation",
            ha.irq_isolation.clone(),
            hb.irq_isolation.clone(),
        ),
        (
            "sched_policy",
            ha.sched_policy.clone(),
            hb.sched_policy.clone(),
        ),
        (
            "affinity_applied",
            ha.affinity_applied.to_string(),
            hb.affinity_applied.to_string(),
        ),
        (
            "environment_degraded",
            a.environment_degraded.to_string(),
            b.environment_degraded.to_string(),
        ),
    ];
    for (field, va, vb) in fields {
        if va != vb {
            gaps.push(format!("host_mismatch:{field}"));
        }
    }
    if a.environment_degraded || b.environment_degraded {
        gaps.push("environment_degraded".to_string());
    }
}

/// Paired A/B comparison of two shipped `.clap` artifacts. Each artifact is
/// checked against its own report (exact SHA-256) and, when present, its
/// build provenance receipt (`build-receipt.json` embedded in the report,
/// passed via `--build-receipt-{a,b}`, or discovered beside the artifact).
/// The output is a comparison, never a certification or a reference promotion:
/// `certify` and `select-reference` keep their same-artifact identity rule.
///
/// Exit codes: 0 `COMPARABLE` (complete provenance and matching invariants
/// except declared `--allow-diff` entries), 3 `GAP` (missing/incomplete/dirty
/// provenance, undeclared build mismatch, incomparable host/scenarios or same
/// artifact; ratios are informative only), 1 `FAIL` (artifact/receipt identity
/// mismatch, invalid schema, failed report or I/O failure).
pub(crate) fn run_compare(args: &[String]) -> ExitCode {
    let mut paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut out_path: Option<PathBuf> = None;
    let mut allowed_diffs: BTreeSet<String> = BTreeSet::new();
    let mut i = 1;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "--clap-a" | "--report-a" | "--clap-b" | "--report-b" | "--build-receipt-a"
            | "--build-receipt-b" | "--out" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                let value = PathBuf::from(&args[i]);
                if flag == "--out" {
                    out_path = Some(value);
                } else {
                    paths.insert(flag.trim_start_matches("--").to_string(), value);
                }
            }
            "--allow-diff" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                if let Err(err) = parse_allow_diff(&args[i], &mut allowed_diffs) {
                    eprintln!("❌ FATAL: {err}");
                    return ExitCode::from(1);
                }
            }
            _ => usage(),
        }
        i += 1;
    }
    let get = |k: &str| paths.get(k).cloned().unwrap_or_else(|| usage());
    let (clap_a, report_a, clap_b, report_b) = (
        get("clap-a"),
        get("report-a"),
        get("clap-b"),
        get("report-b"),
    );
    let receipt_a = paths.get("build-receipt-a").map(PathBuf::as_path);
    let receipt_b = paths.get("build-receipt-b").map(PathBuf::as_path);

    let mut failures = Vec::new();
    let side_a = load_compare_side("a", &clap_a, &report_a, receipt_a);
    let side_b = load_compare_side("b", &clap_b, &report_b, receipt_b);
    let (sa, ra, sb, rb) = match (side_a, side_b) {
        (Ok((sa, ra)), Ok((sb, rb))) => (sa, ra, sb, rb),
        (ea, eb) => {
            failures.extend([ea.err(), eb.err()].into_iter().flatten());
            eprintln!("COMPARE: status=FAIL failures={}", failures.join(";"));
            return ExitCode::from(1);
        }
    };

    let mut gaps = Vec::new();
    let mut observed_build_diffs = Vec::new();
    if sa.clap_sha256 == sb.clap_sha256 {
        gaps.push("same_artifact".to_string());
    }
    let scenarios = compare_scenarios(&ra, &rb, &mut gaps);
    compare_hosts(&ra, &rb, &mut gaps);
    compare_build_provenance(
        sa.build_provenance.as_ref(),
        sb.build_provenance.as_ref(),
        &allowed_diffs,
        &mut observed_build_diffs,
        &mut gaps,
    );

    let status = if !failures.is_empty() {
        "FAIL"
    } else if !gaps.is_empty() {
        "GAP"
    } else {
        "COMPARABLE"
    };
    let declared_diffs: Vec<String> = allowed_diffs.into_iter().collect();
    let report = CompareReport {
        schema_version: "1.1",
        scope: "comparison_only_not_certification",
        status,
        failures,
        gaps,
        declared_diffs,
        observed_build_diffs,
        a: sa,
        b: sb,
        scenarios,
    };
    for s in &report.scenarios {
        println!(
            "COMPARE {} p50 {:.1}->{:.1}ns ratio={:.4} | p99 {:.1}->{:.1}ns ratio={:.4} | max ratio={:.4}",
            s.name,
            s.a_p50_ns,
            s.b_p50_ns,
            s.p50_ratio,
            s.a_p99_ns,
            s.b_p99_ns,
            s.p99_ratio,
            s.max_ratio
        );
    }
    if let Some(out) = out_path {
        let text = match serde_json::to_string_pretty(&report) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("❌ FATAL: cannot serialize comparison: {e}");
                return ExitCode::from(1);
            }
        };
        if let Err(e) = fs::write(&out, format!("{text}\n")) {
            eprintln!("❌ FATAL: cannot write comparison {}: {e}", out.display());
            return ExitCode::from(1);
        }
    }
    println!(
        "COMPARE: status={status} gaps={} declared_diffs={} observed_build_diffs={} scope={}",
        if report.gaps.is_empty() {
            "none".to_string()
        } else {
            report.gaps.join(",")
        },
        if report.declared_diffs.is_empty() {
            "none".to_string()
        } else {
            report.declared_diffs.join(",")
        },
        if report.observed_build_diffs.is_empty() {
            "none".to_string()
        } else {
            report.observed_build_diffs.join(",")
        },
        report.scope
    );
    match status {
        "COMPARABLE" => ExitCode::SUCCESS,
        "GAP" => ExitCode::from(3),
        _ => ExitCode::from(1),
    }
}
