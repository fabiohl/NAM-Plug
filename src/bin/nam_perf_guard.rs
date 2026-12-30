// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! CLI entry point for the Distributed Artifact Performance Certification Gate.
//!
//! Dynamically loads the final distributed CLAP artifact (post-strip and post-BOLT),
//! executes authentic neural inference benchmarks across all canonical scenarios in
//! `scenarios.rs` (WaveNet A1/A2 Slimmable, LSTM, sample rates, block sizes, oversampling,
//! cabinets, and transition events), computes statistical latency distributions
//! (p50, p95, p99, max, mean, ns/sample), evaluates real-time deadline margins
//! against the 85%-of-budget certification gate (the same threshold the audio callback
//! telemetry uses to flag a DSP overload), and detects host environmental noise / thermal
//! anomalies.
//!
//! The report also records the host measurement context (pinned core, scheduling
//! policy, governor, boost, online/isolated CPUs and IRQ isolation) so a number is
//! always attributable to the environment that produced it, and can optionally be
//! compared against a previous certification report (`--reference`) with a relative
//! p99 tail ceiling and mandatory artifact identity.
//!
//! Exit codes:
//!   0 — Performance certification PASSED (or `select-reference` resolved a valid reference).
//!   1 — Performance certification FAILED (deadline overrun, reference ratio breach, or fatal error).
//!   2 — Performance certification INCONCLUSIVE (excessive host CPU jitter / noise).
//!   3 — `select-reference` found no valid paired reference for the artifact SHA-256.
//!
//! `smoke --clap <artifact>` is a non-RT functional pass: it loads the distributed
//! artifact, runs every scenario's probes with a short warmup/measurement window,
//! and exits `0` only when no scenario reports a load/process/probe failure. It
//! never asserts a latency statistic and is safe on shared CI runners.

#![cfg(feature = "testing")]

#[path = "nam_perf_guard/cli.rs"]
mod cli;
/// Versioned Criterion performance contract (`clap_bench`).
#[path = "nam_perf_guard_contract.rs"]
mod contract;
#[path = "nam_perf_guard/host.rs"]
mod host;
#[path = "nam_perf_guard/measure.rs"]
mod measure;
#[path = "nam_perf_guard/probe.rs"]
mod probe;
#[path = "nam_perf_guard/provenance.rs"]
mod provenance;
#[path = "nam_perf_guard/reference.rs"]
mod reference;
#[path = "nam_perf_guard/scenarios.rs"]
mod scenarios;
#[path = "nam_perf_guard/time.rs"]
mod time;
#[path = "nam_perf_guard/types.rs"]
mod types;

use neural_amp_modeler_rs::common::diagnostics::logger::{LoggerConfig, NamLogger};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use self::cli::*;
use self::host::*;
use self::measure::*;
#[cfg(test)]
use self::probe::{evaluate_probe_output, fill_probe_signal};
use self::provenance::{discover_sidecar_receipt, load_verified_build_receipt};
use self::reference::*;
use self::scenarios::*;
use self::time::*;
use self::types::*;

struct CertifyArgs {
    clap_target: PathBuf,
    out_path: Option<PathBuf>,
    reference_path: Option<PathBuf>,
    p99_ratio_max: f64,
    p50_ratio_max: f64,
    p99_noise_floor_ns: f64,
}

fn parse_certify_args(args: &[String]) -> Result<CertifyArgs, ExitCode> {
    let mut clap_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut reference_path: Option<PathBuf> = None;
    let mut p99_ratio_max = 1.25_f64;
    let mut p50_ratio_max = 1.5_f64;
    let mut p99_noise_floor_ns = DEFAULT_NOISE_FLOOR_NS;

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
            "--out" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                out_path = Some(PathBuf::from(&args[i]));
            }
            "--reference" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                reference_path = Some(PathBuf::from(&args[i]));
            }
            "--p99-ratio-max" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                p99_ratio_max = match args[i].parse::<f64>() {
                    Ok(value) => value,
                    Err(_) => {
                        eprintln!(
                            "❌ FATAL: invalid --p99-ratio-max '{}': expected a number",
                            args[i]
                        );
                        return Err(ExitCode::from(1));
                    }
                };
            }
            "--p50-ratio-max" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                p50_ratio_max = match args[i].parse::<f64>() {
                    Ok(value) => value,
                    Err(_) => {
                        eprintln!(
                            "❌ FATAL: invalid --p50-ratio-max '{}': expected a number",
                            args[i]
                        );
                        return Err(ExitCode::from(1));
                    }
                };
            }
            "--p99-noise-floor-us" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                let us = match args[i].parse::<f64>() {
                    Ok(value) if value.is_finite() && value >= 0.0 => value,
                    _ => {
                        eprintln!(
                            "❌ FATAL: invalid --p99-noise-floor-us '{}': expected a non-negative number",
                            args[i]
                        );
                        return Err(ExitCode::from(1));
                    }
                };
                p99_noise_floor_ns = us * 1000.0;
            }
            _ => usage(),
        }
        i += 1;
    }

    Ok(CertifyArgs {
        clap_target: clap_path.unwrap_or_else(|| usage()),
        out_path,
        reference_path,
        p99_ratio_max,
        p50_ratio_max,
        p99_noise_floor_ns,
    })
}

fn print_scenario_metrics(metrics: &ScenarioPerfMetrics) {
    println!(
        "{} [{}] ({}, {:.0}Hz, os={}, cab={}, ev={}) p50={:.1}µs, p95={:.1}µs, p99={:.1}µs, max={:.1}µs | {:.1} ns/samp | margin={:.1}% (budget={:.1}µs) | gate(85%): {} (p99={:.1}% of budget, headroom={:.1}%) | process_errors={} status_rejected={} probe={} (max_diff={:.3e}, rms_diff={:.3e}, lr_diff={:.3e}) cab_probe={} (cab_diff={:.3e})",
        if metrics.deadline_passed {
            "✓"
        } else {
            "✗"
        },
        metrics.name,
        metrics.channels,
        metrics.sample_rate,
        metrics.oversample,
        metrics.cabinet,
        metrics.events,
        metrics.p50_ns / 1000.0,
        metrics.p95_ns / 1000.0,
        metrics.p99_ns / 1000.0,
        metrics.max_ns / 1000.0,
        metrics.ns_per_sample,
        metrics.deadline_margin_percent,
        metrics.deadline_budget_ns / 1000.0,
        if metrics.deadline_passed {
            "PASS"
        } else {
            "FAIL"
        },
        (metrics.p99_ns / metrics.deadline_budget_ns) * 100.0,
        metrics.gate_headroom_percent,
        metrics.process_errors,
        metrics.status_rejected,
        if metrics.probe_passed { "PASS" } else { "FAIL" },
        metrics.probe_max_abs_diff,
        metrics.probe_rms_diff,
        metrics.probe_stereo_max_diff,
        if metrics.cab_probe_passed {
            "PASS"
        } else {
            "FAIL"
        },
        metrics.cab_probe_max_abs_diff,
    );
    if metrics.swap_requests > 0 {
        println!(
            "    swaps: status={} requested={} applied={} timeouts={} restart_pending={} retries={} probes={}/{} | host: callback_requests={} restart_requests={} | transition: blocks={} max={:.1}µs deadline_violations={} | steady: blocks={} p99={:.1}µs",
            metrics.swap_status,
            metrics.swap_requests,
            metrics.swap_applied,
            metrics.swap_timeouts,
            metrics.swap_restart_pending,
            metrics.swap_retries,
            metrics.swap_probes_passed,
            metrics.swap_probes_passed + metrics.swap_probe_failures,
            metrics.host_callback_requests,
            metrics.host_restart_requests,
            metrics.transition_blocks,
            metrics.transition_max_ns / 1000.0,
            metrics.transition_deadline_violations,
            metrics.steady_blocks,
            metrics.steady_p99_ns / 1000.0,
        );
    }
}

fn print_certification_summary(
    overall_status: &str,
    environment_stable: bool,
    environment_degraded: bool,
    degradation_reasons: &[String],
    all_deadlines_passed: bool,
    host: &HostEnvironment,
    reference_check: Option<&ReferenceCheck>,
) {
    println!("------------------------------------------------------------------------");
    println!("Performance Gate Result:    {overall_status}");
    println!(
        "Deadline Gate Threshold:    p99 < {:.0}% of block budget (RT overload threshold)",
        DEADLINE_GATE_FRACTION * 100.0
    );
    println!(
        "Swap Lifecycle Gate:        applied = published model identity matches request; timeout, probe failure or transition overrun = FAIL; retry or restart wait = INCONCLUSIVE"
    );
    println!("Host Measurement Stable:    {environment_stable}");
    println!(
        "Host Isolation:             {}",
        if environment_degraded {
            "degraded"
        } else {
            "dedicated"
        }
    );
    for reason in degradation_reasons {
        println!("  degraded: {reason}");
    }
    if reference_check.is_none() {
        println!("Reference Series Missing:   true (certification requires a paired --reference)");
    }
    println!("All Scenarios Passed Gate:  {all_deadlines_passed}");
    println!(
        "Host: core={:?} policy={} governor={:?} boost={:?} irq_isolation={}",
        host.bench_core, host.sched_policy, host.governor, host.boost, host.irq_isolation
    );
    if let Some(check) = reference_check {
        println!(
            "Reference Check Status:     {} (worst p99 ratio: {}, max allowed: {:.3}, noise floor: {:.1}µs, ref={})",
            check.status,
            check
                .worst_p99_ratio
                .map_or_else(|| "n/a".to_string(), |w| format!("{w:.3}")),
            check.p99_ratio_max,
            check.p99_noise_floor_ns / 1000.0,
            check.reference_path
        );
        if let Some(reason) = &check.inconclusive_reason {
            println!("  inconclusive reason:      {reason}");
        }
        println!("  worst p50 ratio (info):   {:.3}", check.worst_p50_ratio);
        for comp in &check.comparisons {
            let ref_p99_str = comp
                .reference_p99_ns
                .map_or_else(|| "n/a".to_string(), |v| format!("{:.1}µs", v / 1000.0));
            let r99_str = comp
                .p99_ratio
                .map_or_else(|| "n/a".to_string(), |v| format!("{v:.3}"));
            let status_str = match comp.p99_passed {
                Some(true) => "PASS",
                Some(false) => "FAIL",
                None => "INCONCLUSIVE",
            };
            println!(
                "  {} p99={:.1}µs ref_p99={} ratio={} [{}] | p50={:.1}µs (info)",
                comp.name,
                comp.measured_p99_ns / 1000.0,
                ref_p99_str,
                r99_str,
                status_str,
                comp.measured_p50_ns / 1000.0,
            );
        }
    }
    println!("========================================================================");
}

fn write_certification_report(
    report: &PerfCertificationReport,
    out_path: Option<PathBuf>,
) -> Result<(), ExitCode> {
    let target_out =
        out_path.unwrap_or_else(|| PathBuf::from("target/perf-certification-report.json"));
    if let Some(parent) = target_out.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        eprintln!(
            "❌ FATAL: cannot create report directory {}: {err}",
            parent.display()
        );
        return Err(ExitCode::from(1));
    }
    let json = match serde_json::to_string_pretty(report) {
        Ok(json) => json,
        Err(err) => {
            eprintln!("❌ FATAL: cannot serialize performance report: {err}");
            return Err(ExitCode::from(1));
        }
    };
    if let Err(err) = fs::write(&target_out, json) {
        eprintln!(
            "❌ FATAL: cannot write performance report {}: {err}",
            target_out.display()
        );
        return Err(ExitCode::from(1));
    }
    println!("Report saved to: {}", target_out.display());
    Ok(())
}

fn main() -> ExitCode {
    NamLogger::init(LoggerConfig::new(log::LevelFilter::Info)).ok();

    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("certify") => {}
        Some("smoke") => return run_smoke(&args),
        Some("select-reference") => return run_select_reference(&args),
        Some("compare") => return run_compare(&args),
        Some("contract") => return contract::run(&args[1..]),
        _ => usage(),
    }

    let parsed = match parse_certify_args(&args) {
        Ok(p) => p,
        Err(code) => return code,
    };
    if !parsed.clap_target.exists() {
        eprintln!(
            "❌ FATAL: Distributed CLAP artifact not found: {}",
            parsed.clap_target.display()
        );
        return ExitCode::from(1);
    }

    let clap_sha = match sha256_of(&parsed.clap_target) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("❌ FATAL: Failed to hash CLAP artifact: {err}");
            return ExitCode::from(1);
        }
    };
    let build_provenance = match discover_sidecar_receipt(&parsed.clap_target) {
        Some(receipt_path) => {
            match load_verified_build_receipt("certify", &receipt_path, &clap_sha) {
                Ok(prov) => Some(prov),
                Err(err) => {
                    eprintln!("❌ FATAL: {err}");
                    return ExitCode::from(1);
                }
            }
        }
        None => None,
    };

    println!("========================================================================");
    println!("   NAM-Plug Distributed Artifact Performance Certification Gate       ");
    println!("========================================================================");
    println!("CLAP Artifact: {}", parsed.clap_target.display());
    println!("SHA-256:       {}", clap_sha);
    println!("------------------------------------------------------------------------");

    let scenarios = scenario_configs();
    let mut results = Vec::new();
    let mut all_deadlines_passed = true;
    let mut swap_inconclusive = false;
    let mut environment_stable = true;

    // Real-time hardening and CPU affinity are applied before the first
    // measurement, not merely recorded: the report must distinguish the
    // requested from the observed core and reflect the active RT policy.
    apply_bench_rt_hardening();
    let mut host = probe_host();
    if let Some(core) = host.bench_core {
        match apply_bench_affinity(core) {
            Ok(observed) => {
                host.affinity_applied = true;
                host.affinity_observed_core = Some(observed);
                if let Some(allowed) = read_proc_status_field("Cpus_allowed_list") {
                    host.cpus_allowed_list = allowed;
                }
            }
            Err(error) => host.affinity_error = Some(error),
        }
    }
    host.sched_policy = read_sched_policy();

    for sc in &scenarios {
        match measure_scenario(&parsed.clap_target, sc) {
            Ok(metrics) => {
                let cv = metrics.stddev_ns / metrics.mean_ns;
                if cv > 1.2 {
                    environment_stable = false;
                }
                if !metrics.deadline_passed
                    || metrics.process_errors > 0
                    || metrics.status_rejected > 0
                    || !metrics.probe_passed
                    || !metrics.cab_probe_passed
                    || metrics.swap_status == "FAIL"
                {
                    all_deadlines_passed = false;
                }
                if metrics.swap_status == "INCONCLUSIVE" {
                    swap_inconclusive = true;
                }
                print_scenario_metrics(&metrics);
                results.push(metrics);
            }
            Err(err) => {
                eprintln!("❌ FATAL: Scenario '{}' failed: {err}", sc.name);
                return ExitCode::from(1);
            }
        }
    }

    let degradation_reasons = host_degradation_reasons(&host);
    let environment_degraded = !degradation_reasons.is_empty();
    let reference_check = match parsed.reference_path.as_deref() {
        Some(path) => {
            match load_reference_check(
                path,
                &results,
                parsed.p99_ratio_max,
                parsed.p50_ratio_max,
                parsed.p99_noise_floor_ns,
                &clap_sha,
            ) {
                Ok(check) => Some(check),
                Err(err) => {
                    eprintln!("❌ FATAL: {err}");
                    return ExitCode::from(1);
                }
            }
        }
        None => None,
    };
    let reference_failed = reference_check
        .as_ref()
        .is_some_and(|check| check.status == "FAIL");
    let reference_inconclusive = reference_check
        .as_ref()
        .is_some_and(|check| check.status == "INCONCLUSIVE");
    let reference_missing = reference_check.is_none();

    // A degraded host, an inconclusive reference comparison, or a missing paired series
    // cannot certify a release: the numbers may describe a valid run, but not the reference environment.
    let overall_status = if !all_deadlines_passed || reference_failed {
        "FAIL"
    } else if !environment_stable
        || environment_degraded
        || reference_missing
        || reference_inconclusive
        || swap_inconclusive
    {
        "INCONCLUSIVE"
    } else {
        "PASS"
    };

    print_certification_summary(
        overall_status,
        environment_stable,
        environment_degraded,
        &degradation_reasons,
        all_deadlines_passed,
        &host,
        reference_check.as_ref(),
    );

    let report = PerfCertificationReport {
        schema_version: "1.5".to_string(),
        timestamp_utc: now_iso8601(),
        run_id: env::var("NAM_RUN_ID").ok().filter(|v| !v.is_empty()),
        clap_artifact_path: parsed.clap_target.to_string_lossy().to_string(),
        clap_artifact_sha256: clap_sha,
        overall_status: overall_status.to_string(),
        environment_stable,
        environment_degraded,
        environment_degraded_reasons: degradation_reasons,
        total_scenarios: results.len(),
        scenarios: results,
        host,
        reference_check,
        build_provenance,
    };

    if let Err(code) = write_certification_report(&report, parsed.out_path) {
        return code;
    }

    match overall_status {
        "PASS" => ExitCode::SUCCESS,
        "INCONCLUSIVE" => ExitCode::from(2),
        _ => ExitCode::from(1),
    }
}

#[cfg(test)]
#[path = "nam_perf_guard_test.rs"]
mod tests;
