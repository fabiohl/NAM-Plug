// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::str::FromStr;

use nam_plug::receipt::clap_validator::validate_clap_validator_report;
use nam_plug::receipt::long_artifact::{
    ARTIFACT_PATH_KEY, ARTIFACT_SHA256_KEY, ArtifactConsistency, declared_artifact, sha256_file,
    verify_receipt_artifact, verify_receipt_declared_sha,
};
use neural_amp_modeler_rs::testing::receipt::{
    LongAuditReceipt, LongPhaseReceipt, LongPhaseStatus, count_tests_executed_from_log,
    detect_gap_markers, now_iso8601,
};

use crate::PLUG_LONG_ROSTER;
use crate::common::{
    DEFAULT_OUT, append_line, die_usage, parse_flags, render_with_plug_fields, required, write_file,
};

pub(crate) fn cmd_append(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("append", &e),
    };
    let phase_id = match required(&flags, "phase-id") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("append", &e),
    };
    if !PLUG_LONG_ROSTER.contains(&phase_id.as_str()) {
        die_usage(
            "append",
            &format!(
                "unknown phase id '{phase_id}' (canonical: {})",
                PLUG_LONG_ROSTER.join(", ")
            ),
        );
    }
    let name = match required(&flags, "name") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("append", &e),
    };
    let status = match required(&flags, "status")
        .and_then(|s| LongPhaseStatus::from_str(s).map_err(|e| e.to_string()))
    {
        Ok(s) => s,
        Err(e) => die_usage("append", &e),
    };
    let duration_ms: u64 = match required(&flags, "duration-ms") {
        Ok(v) => match v.parse() {
            Ok(n) => n,
            Err(_) => die_usage("append", "--duration-ms must be a non-negative integer"),
        },
        Err(e) => die_usage("append", &e),
    };
    let out = flags
        .get("out")
        .cloned()
        .unwrap_or_else(|| DEFAULT_OUT.to_string());

    let log_path = flags.get("log").map(PathBuf::from);
    let tests_executed = match flags.get("tests-executed") {
        Some(v) => match v.parse::<u64>() {
            Ok(n) => n,
            Err(_) => die_usage("append", "--tests-executed must be a non-negative integer"),
        },
        None => log_path
            .as_deref()
            .map(count_tests_executed_from_log)
            .unwrap_or(0),
    };
    let cargo_tests = match flags.get("cargo-tests") {
        Some(v) => match v.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => die_usage("append", "--cargo-tests must be a non-negative integer"),
        },
        None => log_path.as_deref().and_then(|path| {
            let text = std::fs::read_to_string(path).ok()?;
            text.lines()
                .any(|line| line.trim_start().starts_with("test result:"))
                .then(|| count_tests_executed_from_log(path))
        }),
    };
    let matrix_cells = match flags.get("matrix-cells") {
        Some(v) => match v.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => die_usage("append", "--matrix-cells must be a non-negative integer"),
        },
        None => None,
    };

    let mut gaps: Vec<String> = Vec::new();
    if let Some(list) = flags.get("gaps") {
        for g in list.split(',') {
            let g = g.trim();
            if !g.is_empty() {
                gaps.push(g.to_string());
            }
        }
    }
    if let Some(id) = status.gap_id() {
        gaps.push(id.to_string());
    }
    if let Some(path) = log_path.as_deref() {
        for marker in detect_gap_markers(path) {
            if !gaps.contains(&marker) {
                gaps.push(marker);
            }
        }
    }

    let artifact_path = flags.get("artifact-path").cloned();
    let artifact_sha256 = flags.get("artifact-sha256").cloned();
    if artifact_path.is_some() != artifact_sha256.is_some() {
        die_usage(
            "append",
            "--artifact-path and --artifact-sha256 must be supplied together",
        );
    }
    let artifact_exercised = match flags.get("artifact-exercised") {
        None => false,
        Some(v) => match v.as_str() {
            "true" => true,
            "false" => false,
            _ => die_usage(
                "append",
                "--artifact-exercised must be exactly 'true' or 'false'",
            ),
        },
    };
    if artifact_exercised && artifact_sha256.is_none() {
        die_usage(
            "append",
            "--artifact-exercised true requires --artifact-path and --artifact-sha256",
        );
    }

    let run_id = flags
        .get("run-id")
        .cloned()
        .or_else(|| env::var("NAM_RUN_ID").ok());

    let mut receipt = LongPhaseReceipt {
        phase_id,
        name,
        status,
        duration_ms,
        tests_executed,
        cargo_tests,
        matrix_cells,
        gaps,
        timestamp: now_iso8601(),
        ..Default::default()
    };
    receipt.artifact_sha256 = artifact_sha256;
    let line = render_with_plug_fields(
        &receipt,
        artifact_path.as_deref(),
        artifact_exercised,
        run_id.as_deref(),
    );
    if let Err(e) = append_line(&out, &line) {
        eprintln!("append: failed to write receipt to {out}: {e}");
        exit(1);
    }
    eprintln!(
        "✓ plug long-audit receipt: {} {} ({} tests, {} ms)",
        receipt.phase_id, receipt.status, receipt.tests_executed, receipt.duration_ms
    );
    exit(0);
}

pub(crate) fn cmd_summary(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("summary", &e),
    };
    let out = flags
        .get("out")
        .cloned()
        .unwrap_or_else(|| DEFAULT_OUT.to_string());
    let audit = match LongAuditReceipt::parse_jsonl_file(Path::new(&out)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("summary: cannot build summary from {out}: {e}");
            exit(1);
        }
    };
    if audit.phases.is_empty() {
        eprintln!("summary: no phase entries in {out} — nothing to summarize");
        exit(1);
    }

    // Preserve the raw phase lines verbatim: the engine schema is the single
    // source of truth for the verdict, while `artifact_path` is a Plug-local
    // provenance key that the engine type does not model. Re-rendering the
    // parsed structs would silently drop it.
    let raw = match fs::read_to_string(&out) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("summary: cannot read {out}: {e}");
            exit(1);
        }
    };
    let mut kept_lines: Vec<String> = Vec::new();
    let mut raw_entries: Vec<serde_json::Value> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(e) => {
                eprintln!("summary: invalid JSON line in {out}: {e}");
                exit(1);
            }
        };
        if value.get("phase_id").and_then(|v| v.as_str()) == Some("overall") {
            continue;
        }
        kept_lines.push(trimmed.to_string());
        raw_entries.push(value);
    }

    let summary = audit.summary_receipt();
    let declared = match declared_artifact(&raw_entries) {
        Ok(declared) => Some(declared),
        Err(nam_plug::receipt::long_artifact::DeclaredArtifactError::Conflicting) => {
            eprintln!("summary: receipt declares conflicting artifacts — refusing to summarize");
            exit(1);
        }
        Err(_) => None,
    };
    let mut summary_value = match serde_json::to_value(&summary) {
        Ok(value) => value,
        Err(e) => {
            eprintln!("summary: cannot serialize overall line: {e}");
            exit(1);
        }
    };
    if let Some(declared) = declared {
        summary_value[ARTIFACT_SHA256_KEY] = serde_json::Value::String(declared.sha256);
        if let Some(path) = declared.path {
            summary_value[ARTIFACT_PATH_KEY] = serde_json::Value::String(path);
        }
    }
    let run_id = flags
        .get("run-id")
        .cloned()
        .or_else(|| env::var("NAM_RUN_ID").ok())
        .or_else(|| {
            raw_entries.iter().find_map(|e| {
                e.get("run_id")
                    .and_then(|r| r.as_str())
                    .map(|s| s.to_string())
            })
        });
    if let Some(rid) = run_id {
        summary_value["run_id"] = serde_json::Value::String(rid);
    }
    let summary_line = match serde_json::to_string(&summary_value) {
        Ok(line) => line,
        Err(e) => {
            eprintln!("summary: cannot render overall line: {e}");
            exit(1);
        }
    };
    kept_lines.push(summary_line);

    let mut content = kept_lines.join("\n");
    content.push('\n');
    if let Err(e) = write_file(&out, &content) {
        eprintln!("summary: failed to write overall line to {out}: {e}");
        exit(1);
    }
    eprintln!(
        "✓ plug long-audit receipt: overall {} ({} tests, {} ms, {} gaps)",
        summary.status,
        summary.tests_executed,
        summary.duration_ms,
        summary.gaps.len()
    );
    // Machine-readable verdict on stdout for the shell runner (single line).
    println!("OVERALL: {}", summary.status.as_str());
    exit(0);
}

pub(crate) fn cmd_verify_artifact(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("verify-artifact", &e),
    };
    let out = match required(&flags, "out") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("verify-artifact", &e),
    };
    let artifact = match required(&flags, "artifact") {
        Ok(v) => PathBuf::from(v),
        Err(e) => die_usage("verify-artifact", &e),
    };

    let verdict = verify_receipt_artifact(Path::new(&out), &artifact);
    println!("ARTIFACT_CONSISTENCY: {}", verdict.as_str());
    println!(
        "ARTIFACT_SHA256: {}",
        verdict.declared_sha256().unwrap_or("-")
    );
    if let Some(reason) = verdict.reason() {
        eprintln!("verify-artifact: {reason}");
    }
    match verdict {
        ArtifactConsistency::Match { .. } => exit(0),
        ArtifactConsistency::Mismatch { .. } => exit(1),
        ArtifactConsistency::Absent { .. } => exit(3),
        ArtifactConsistency::Incomplete { .. } => exit(4),
    }
}

pub(crate) fn cmd_artifact_status(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("artifact-status", &e),
    };
    let out = match required(&flags, "out") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("artifact-status", &e),
    };
    let expected = match required(&flags, "expected-sha256") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("artifact-status", &e),
    };

    let verdict = verify_receipt_declared_sha(Path::new(&out), &expected);
    println!("ARTIFACT_CONSISTENCY: {}", verdict.as_str());
    println!(
        "ARTIFACT_SHA256: {}",
        verdict.declared_sha256().unwrap_or("-")
    );
    if let Some(reason) = verdict.reason() {
        eprintln!("artifact-status: {reason}");
    }
    match verdict {
        ArtifactConsistency::Match { .. } => exit(0),
        ArtifactConsistency::Mismatch { .. } => exit(1),
        ArtifactConsistency::Absent { .. } => exit(3),
        ArtifactConsistency::Incomplete { .. } => exit(4),
    }
}

pub(crate) fn cmd_validate_clap_validator(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("validate-clap-validator", &e),
    };
    let path = match required(&flags, "path") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("validate-clap-validator", &e),
    };
    let list_tests_path = match required(&flags, "list-tests") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("validate-clap-validator", &e),
    };
    let version_file = match required(&flags, "version-file") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("validate-clap-validator", &e),
    };
    let expected_version = match required(&flags, "expected-version") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("validate-clap-validator", &e),
    };
    let artifact = match required(&flags, "artifact") {
        Ok(v) => v.clone(),
        Err(e) => die_usage("validate-clap-validator", &e),
    };
    let json = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("CLAP_VALIDATOR: FAIL cannot read {path}: {e}");
            exit(1);
        }
    };
    let list_json = match fs::read_to_string(&list_tests_path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("CLAP_VALIDATOR: FAIL cannot read {list_tests_path}: {e}");
            exit(1);
        }
    };
    let version_output = match fs::read_to_string(&version_file) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("CLAP_VALIDATOR: FAIL cannot read {version_file}: {e}");
            exit(1);
        }
    };
    let artifact_sha256 = match sha256_file(Path::new(&artifact)) {
        Ok(hex) => hex,
        Err(e) => {
            eprintln!("CLAP_VALIDATOR: FAIL cannot hash {artifact}: {e}");
            exit(1);
        }
    };
    match validate_clap_validator_report(
        &json,
        &list_json,
        &version_output,
        &expected_version,
        &artifact,
    ) {
        Ok(summary) => {
            println!(
                "CLAP_VALIDATOR: PASS version={} expected={} total={} passed={} allowed_skips={} failed=0 warnings=0 artifact={} sha256={} log={path}",
                summary.version,
                summary.expected_tests,
                summary.total,
                summary.passed,
                summary.allowed_skips,
                artifact,
                artifact_sha256
            );
            exit(0);
        }
        Err(e) => {
            eprintln!("CLAP_VALIDATOR: FAIL {e} log={path}");
            exit(1);
        }
    }
}

pub(crate) fn cmd_validate(args: &[String]) {
    let flags = match parse_flags(args) {
        Ok(f) => f,
        Err(e) => die_usage("validate", &e),
    };
    let out = flags
        .get("out")
        .cloned()
        .unwrap_or_else(|| DEFAULT_OUT.to_string());
    let strict = flags.contains_key("strict");

    if !Path::new(&out).exists() {
        eprintln!("validate: receipt file not found: {out}");
        exit(1);
    }
    let audit = match LongAuditReceipt::parse_jsonl_file(Path::new(&out)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("validate: invalid receipt at {out}: {e}");
            exit(1);
        }
    };
    if let Err(e) = audit.semantic_verdict_with_roster(&PLUG_LONG_ROSTER) {
        eprintln!("validate: {e}");
        exit(1);
    }
    let overall = audit.summary_receipt();
    if strict {
        match audit.campaign_strict_verdict_with_roster(&PLUG_LONG_ROSTER) {
            Ok(()) => {
                println!("STRICT: PASSED (no gaps, no failures)");
                exit(0);
            }
            Err(reason) => {
                eprintln!("STRICT: FAIL — {reason}");
                exit(1);
            }
        }
    }
    println!(
        "VALID: {} receipt line(s) in {out} ({} tests, {} ms) | OVERALL: {}",
        audit.phases.len(),
        audit.tests_executed_total(),
        audit.duration_ms_total(),
        overall.status.as_str()
    );
    exit(0);
}
