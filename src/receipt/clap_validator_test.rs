// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use serde_json::{Value, json};

fn case(scope: &str, test: &str, code: &str, details: Option<&str>) -> Value {
    json!({
        "test": { scope: { "test": test, "path": "/tmp/nam_plug.clap" } },
        "status": { "code": code, "details": details },
        "duration": { "secs": 0, "nanos": 1000 }
    })
}

fn report(cases: Vec<Value>) -> String {
    json!({ "results": cases }).to_string()
}

fn reference_cases() -> Vec<Value> {
    let mut cases = vec![
        case(
            "plugin-library",
            "query-nonexistent-factory",
            "success",
            None,
        ),
        case(
            "plugin-library",
            "scan-time",
            "success",
            Some("scanned in 3 ms"),
        ),
    ];
    for i in 0..37 {
        cases.push(case(
            "plugin-instance",
            &format!("process-case-{i}"),
            "success",
            None,
        ));
    }
    for allowed in CLAP_VALIDATOR_SKIP_ALLOWLIST {
        cases.push(case(
            "plugin-instance",
            allowed,
            "skipped",
            Some("The plugin does not implement the extension."),
        ));
    }
    cases
}

#[test]
fn reference_report_with_five_allowlisted_skips_is_accepted() {
    let summary = validate_clap_validator_json(&report(reference_cases()))
        .expect("reference artifact report must be accepted");
    assert_eq!(
        summary,
        ClapValidatorSummary {
            total: 44,
            passed: 39,
            allowed_skips: 5,
        }
    );
}

#[test]
fn allowlist_matches_the_observed_skip_composition() {
    assert_eq!(CLAP_VALIDATOR_SKIP_ALLOWLIST.len(), 5);
    let unique: std::collections::BTreeSet<_> = CLAP_VALIDATOR_SKIP_ALLOWLIST.iter().collect();
    assert_eq!(unique.len(), 5, "allowlist IDs must be unique");
}

#[test]
fn warning_case_rejects_the_report() {
    let mut cases = reference_cases();
    cases.push(case(
        "plugin-instance",
        "process-clipping",
        "warning",
        Some("output clipping detected"),
    ));
    let err = validate_clap_validator_json(&report(cases)).expect_err("warnings must reject");
    match err {
        ClapValidatorError::Rejected(problems) => {
            assert_eq!(problems.len(), 1);
            assert!(problems[0].starts_with("warning process-clipping"));
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[test]
fn skip_outside_allowlist_rejects_the_report() {
    let mut cases = reference_cases();
    cases.push(case(
        "plugin-instance",
        "process-audio-out-of-place-basic",
        "skipped",
        Some("unexpected"),
    ));
    let err = validate_clap_validator_json(&report(cases)).expect_err("unknown skip must reject");
    match err {
        ClapValidatorError::Rejected(problems) => {
            assert_eq!(problems.len(), 1);
            assert!(problems[0].contains("unexpected skip process-audio-out-of-place-basic"));
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[test]
fn failed_and_crashed_cases_reject_the_report() {
    for code in ["failed", "crashed"] {
        let mut cases = reference_cases();
        cases.push(case("plugin-instance", "process-audio", code, Some("boom")));
        let err = validate_clap_validator_json(&report(cases))
            .expect_err("failed or crashed cases must reject");
        match err {
            ClapValidatorError::Rejected(problems) => {
                assert_eq!(problems, vec![format!("{code} process-audio: boom")]);
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }
}

#[test]
fn malformed_json_is_rejected() {
    let err = validate_clap_validator_json("{ \"results\": [").expect_err("truncated JSON");
    assert!(matches!(err, ClapValidatorError::Malformed(_)));
}

#[test]
fn schema_mismatch_is_rejected() {
    let err = validate_clap_validator_json("{\"tests\": []}").expect_err("wrong top-level key");
    assert!(matches!(err, ClapValidatorError::Malformed(_)));
}

#[test]
fn case_without_single_test_reference_is_rejected() {
    let cases = vec![json!({
        "test": {},
        "status": { "code": "success", "details": null }
    })];
    let err =
        validate_clap_validator_json(&report(cases)).expect_err("unattributed case must not pass");
    match err {
        ClapValidatorError::Rejected(problems) => {
            assert_eq!(
                problems,
                vec!["case without exactly one test reference".to_string()]
            );
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[test]
fn empty_report_is_rejected_instead_of_passing_vacuously() {
    let err = validate_clap_validator_json(&report(Vec::new())).expect_err("empty report");
    assert_eq!(err, ClapValidatorError::NoResults);
}

#[test]
fn null_details_are_accepted_for_successful_cases() {
    let cases = vec![case(
        "plugin-library",
        "query-nonexistent-factory",
        "success",
        None,
    )];
    let summary = validate_clap_validator_json(&report(cases)).expect("null details are valid");
    assert_eq!(summary.passed, 1);
    assert_eq!(summary.allowed_skips, 0);
}
