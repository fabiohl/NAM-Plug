// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Typed, fail-closed verdict over the `clap-validator validate --json` report.
//!
//! `utils/tests-long.sh` (phase `artifact`) stores the validator JSON and hands it
//! to `plug_long_receipt validate-clap-validator`, so the pass/fail decision is
//! taken by this typed parser and never by text matching on the human output.
//!
//! Policy: every case must be `success`, or `skipped` with a test ID in
//! [`CLAP_VALIDATOR_SKIP_ALLOWLIST`]. Any failure, crash, warning, unexpected skip,
//! malformed case or empty report rejects the artifact.

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;

/// Test IDs `clap-validator 0.4.1` may skip for NAM-Plug: the plugin processes `f32`
/// audio only (64-bit float tests) and implements neither `note-ports` nor
/// `configurable-audio-ports`. Observed on the reference artifact (6 skips).
pub const CLAP_VALIDATOR_SKIP_ALLOWLIST: [&str; 6] = [
    "process-audio-double-out-of-place",
    "process-audio-double-in-place",
    "process-note-out-of-place-basic",
    "process-note-inconsistent",
    "process-note-wildcard",
    "layout-configurable-audio-ports",
];

#[derive(Debug, Deserialize)]
struct Report {
    results: Vec<Case>,
}

#[derive(Debug, Deserialize)]
struct Case {
    test: BTreeMap<String, TestRef>,
    status: Status,
}

#[derive(Debug, Deserialize)]
struct TestRef {
    test: String,
}

#[derive(Debug, Deserialize)]
struct Status {
    code: String,
    #[serde(default)]
    details: Option<String>,
}

/// Counts of a validated `clap-validator` report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClapValidatorSummary {
    pub total: usize,
    pub passed: usize,
    pub allowed_skips: usize,
}

/// Reasons a `clap-validator` report is rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClapValidatorError {
    /// The JSON does not match the `clap-validator` report schema.
    Malformed(String),
    /// The report carries no cases, so nothing was proven.
    NoResults,
    /// One diagnostic per failing case (failure, crash, warning or unexpected skip).
    Rejected(Vec<String>),
}

impl fmt::Display for ClapValidatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(reason) => write!(f, "malformed clap-validator report: {reason}"),
            Self::NoResults => f.write_str("report contains no test results"),
            Self::Rejected(problems) => {
                write!(f, "{} problem(s): {}", problems.len(), problems.join(" | "))
            }
        }
    }
}

impl std::error::Error for ClapValidatorError {}

/// Validates a `clap-validator validate --json` report under the fail-closed policy.
pub fn validate_clap_validator_json(
    json: &str,
) -> Result<ClapValidatorSummary, ClapValidatorError> {
    let report: Report =
        serde_json::from_str(json).map_err(|e| ClapValidatorError::Malformed(e.to_string()))?;
    if report.results.is_empty() {
        return Err(ClapValidatorError::NoResults);
    }

    let mut passed = 0usize;
    let mut allowed_skips = 0usize;
    let mut problems = Vec::new();
    for case in &report.results {
        let Some(name) = single_test_name(&case.test) else {
            problems.push("case without exactly one test reference".to_string());
            continue;
        };
        let details = case.status.details.as_deref().unwrap_or("no details");
        match case.status.code.as_str() {
            "success" => passed += 1,
            "skipped" if CLAP_VALIDATOR_SKIP_ALLOWLIST.contains(&name) => allowed_skips += 1,
            "skipped" => problems.push(format!("unexpected skip {name}: {details}")),
            "warning" => problems.push(format!("warning {name}: {details}")),
            other => problems.push(format!("{other} {name}: {details}")),
        }
    }

    if !problems.is_empty() {
        return Err(ClapValidatorError::Rejected(problems));
    }
    Ok(ClapValidatorSummary {
        total: report.results.len(),
        passed,
        allowed_skips,
    })
}

fn single_test_name(refs: &BTreeMap<String, TestRef>) -> Option<&str> {
    if refs.len() != 1 {
        return None;
    }
    refs.values().next().map(|r| r.test.as_str())
}

#[cfg(test)]
#[path = "clap_validator_test.rs"]
mod tests;
