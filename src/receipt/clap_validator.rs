// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Typed, fail-closed verdict over the `clap-validator validate --json` report.
//!
//! `utils/tests-long.sh` (phase `artifact`) and `utils/tests-quick.sh` (phase
//! `clap-validator`) store the validator version output, the full test catalog
//! from `clap-validator list tests --json`, and the JSON report from
//! `clap-validator validate --json`, then hand them to
//! `plug_long_receipt validate-clap-validator`.
//!
//! Policy:
//! - `--version` output must match the pinned `CLAP_VALIDATOR_VERSION` exactly;
//! - every `(category, test_id)` listed by `list tests --json` of the same
//!   binary must appear exactly once in the executed report (no missing, no
//!   duplicate, no unknown cases — never a hardcoded count);
//! - every executed case must reference the exact absolute artifact path under test;
//! - every case must be `success`, or `skipped` with `(category, test_id)` in
//!   [`CLAP_VALIDATOR_SKIP_ALLOWLIST`]. Any failure, crash, warning, unexpected
//!   skip, malformed entry, or empty list/report rejects the run.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Deserialize;

const KNOWN_CATEGORIES: [&str; 2] = ["plugin-library", "plugin-instance"];

/// `(category, test_id)` pairs `clap-validator 0.4.1` may skip for NAM-Plug:
/// the plugin processes `f32` audio only (64-bit float tests) and does not
/// implement `note-ports`. Observed on the reference artifact (5 skips).
pub const CLAP_VALIDATOR_SKIP_ALLOWLIST: [(&str, &str); 5] = [
    ("plugin-instance", "process-audio-double-out-of-place"),
    ("plugin-instance", "process-audio-double-in-place"),
    ("plugin-instance", "process-note-out-of-place-basic"),
    ("plugin-instance", "process-note-inconsistent"),
    ("plugin-instance", "process-note-wildcard"),
];

#[derive(Debug, Deserialize)]
struct ListedTest {
    #[serde(rename = "type")]
    category: String,
    name: String,
}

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
    path: String,
}

#[derive(Debug, Deserialize)]
struct Status {
    code: String,
    #[serde(default)]
    details: Option<String>,
}

/// Counts and identity of a validated `clap-validator` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClapValidatorSummary {
    pub version: String,
    pub expected_tests: usize,
    pub total: usize,
    pub passed: usize,
    pub allowed_skips: usize,
}

/// Reasons a `clap-validator` run or report is rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClapValidatorError {
    /// `--version` output does not follow `clap-validator <version>`.
    MalformedVersion(String),
    /// Validator version differs from the pinned `CLAP_VALIDATOR_VERSION`.
    VersionMismatch { expected: String, actual: String },
    /// `list tests --json` does not match the expected catalog schema.
    MalformedList(String),
    /// `list tests --json` returned no tests, so coverage cannot be proven.
    EmptyTestList,
    /// Expected artifact path is empty or not absolute.
    InvalidArtifactPath(String),
    /// The JSON does not match the `clap-validator` report schema.
    Malformed(String),
    /// The report carries no cases, so nothing was proven.
    NoResults,
    /// One diagnostic per failing, missing, duplicate, unknown, or mismatched case.
    Rejected(Vec<String>),
}

impl fmt::Display for ClapValidatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedVersion(raw) => {
                write!(f, "malformed clap-validator --version output: {raw:?}")
            }
            Self::VersionMismatch { expected, actual } => write!(
                f,
                "clap-validator version mismatch: expected {expected}, got {actual}"
            ),
            Self::MalformedList(reason) => {
                write!(f, "malformed clap-validator list tests JSON: {reason}")
            }
            Self::EmptyTestList => f.write_str("clap-validator list tests JSON is empty"),
            Self::InvalidArtifactPath(path) => {
                write!(
                    f,
                    "expected artifact path must be non-empty and absolute: {path:?}"
                )
            }
            Self::Malformed(reason) => write!(f, "malformed clap-validator report: {reason}"),
            Self::NoResults => f.write_str("report contains no test results"),
            Self::Rejected(problems) => {
                write!(f, "{} problem(s): {}", problems.len(), problems.join(" | "))
            }
        }
    }
}

impl std::error::Error for ClapValidatorError {}

/// Parses `clap-validator --version` output and enforces an exact match against
/// `expected_version`.
pub fn validate_clap_validator_version(
    version_output: &str,
    expected_version: &str,
) -> Result<String, ClapValidatorError> {
    let expected = expected_version.trim();
    if expected.is_empty() {
        return Err(ClapValidatorError::MalformedVersion(
            "expected version is empty".to_string(),
        ));
    }
    let trimmed = version_output.trim();
    let Some(rest) = trimmed.strip_prefix("clap-validator ") else {
        return Err(ClapValidatorError::MalformedVersion(trimmed.to_string()));
    };
    let actual = rest.trim();
    if actual.is_empty() || actual.chars().any(char::is_whitespace) {
        return Err(ClapValidatorError::MalformedVersion(trimmed.to_string()));
    }
    if actual != expected {
        return Err(ClapValidatorError::VersionMismatch {
            expected: expected.to_string(),
            actual: actual.to_string(),
        });
    }
    Ok(actual.to_string())
}

/// Parses `clap-validator list tests --json` into the unique set of
/// `(category, test_id)` entries advertised by the validator binary.
pub fn parse_expected_tests_json(
    list_json: &str,
) -> Result<BTreeSet<(String, String)>, ClapValidatorError> {
    let entries: Vec<ListedTest> = serde_json::from_str(list_json)
        .map_err(|e| ClapValidatorError::MalformedList(e.to_string()))?;
    if entries.is_empty() {
        return Err(ClapValidatorError::EmptyTestList);
    }
    let mut expected = BTreeSet::new();
    for entry in entries {
        if !KNOWN_CATEGORIES.contains(&entry.category.as_str()) {
            return Err(ClapValidatorError::MalformedList(format!(
                "unknown test category {:?}",
                entry.category
            )));
        }
        let name = entry.name.trim();
        if name.is_empty() {
            return Err(ClapValidatorError::MalformedList(format!(
                "empty test name in category {}",
                entry.category
            )));
        }
        if !expected.insert((entry.category.clone(), name.to_string())) {
            return Err(ClapValidatorError::MalformedList(format!(
                "duplicate listed test {}/{}",
                entry.category, name
            )));
        }
    }
    Ok(expected)
}

/// Validates a `clap-validator validate --json` report against the binary's
/// exact version, full test catalog, and exercised absolute artifact path.
pub fn validate_clap_validator_report(
    report_json: &str,
    list_json: &str,
    version_output: &str,
    expected_version: &str,
    expected_artifact_path: &str,
) -> Result<ClapValidatorSummary, ClapValidatorError> {
    let version = validate_clap_validator_version(version_output, expected_version)?;
    let expected_tests = parse_expected_tests_json(list_json)?;
    if expected_artifact_path.is_empty()
        || !std::path::Path::new(expected_artifact_path).is_absolute()
    {
        return Err(ClapValidatorError::InvalidArtifactPath(
            expected_artifact_path.to_string(),
        ));
    }

    let report: Report = serde_json::from_str(report_json)
        .map_err(|e| ClapValidatorError::Malformed(e.to_string()))?;
    if report.results.is_empty() {
        return Err(ClapValidatorError::NoResults);
    }

    let mut passed = 0usize;
    let mut allowed_skips = 0usize;
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();

    for case in &report.results {
        let Some((category, test_ref)) = single_test_ref(&case.test) else {
            problems.push("case without exactly one test reference".to_string());
            continue;
        };
        if !KNOWN_CATEGORIES.contains(&category) {
            problems.push(format!("unknown category {category} for {}", test_ref.test));
            continue;
        }
        let name = test_ref.test.as_str();
        if name.is_empty() {
            problems.push(format!("empty test name in category {category}"));
            continue;
        }
        if test_ref.path != expected_artifact_path {
            problems.push(format!(
                "artifact path mismatch for {category}/{name}: expected {expected_artifact_path}, got {}",
                test_ref.path
            ));
        }

        let key = (category.to_string(), name.to_string());
        if !expected_tests.contains(&key) {
            problems.push(format!("unknown test {category}/{name}"));
        }
        if !seen.insert(key) {
            problems.push(format!("duplicate test {category}/{name}"));
            continue;
        }

        let details = case.status.details.as_deref().unwrap_or("no details");
        match case.status.code.as_str() {
            "success" => passed += 1,
            "skipped" if CLAP_VALIDATOR_SKIP_ALLOWLIST.contains(&(category, name)) => {
                allowed_skips += 1;
            }
            "skipped" => problems.push(format!("unexpected skip {category}/{name}: {details}")),
            "warning" => problems.push(format!("warning {category}/{name}: {details}")),
            other => problems.push(format!("{other} {category}/{name}: {details}")),
        }
    }

    for (category, name) in &expected_tests {
        if !seen.contains(&(category.clone(), name.clone())) {
            problems.push(format!("missing test {category}/{name}"));
        }
    }

    if !problems.is_empty() {
        return Err(ClapValidatorError::Rejected(problems));
    }
    Ok(ClapValidatorSummary {
        version,
        expected_tests: expected_tests.len(),
        total: report.results.len(),
        passed,
        allowed_skips,
    })
}

fn single_test_ref(refs: &BTreeMap<String, TestRef>) -> Option<(&str, &TestRef)> {
    if refs.len() != 1 {
        return None;
    }
    refs.iter().next().map(|(k, v)| (k.as_str(), v))
}
