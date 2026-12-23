// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use super::types::{
    ReferenceCheck, ReferenceComparison, ReferenceReport, ReferenceScenario, ScenarioPerfMetrics,
};

pub(crate) fn evaluate_reference_series(
    measured: &[ScenarioPerfMetrics],
    reference: &ReferenceReport,
    p99_ratio_max: f64,
    p50_ratio_max: f64,
    p99_noise_floor_ns: f64,
    reference_path: &str,
    reference_sha256: &str,
) -> Result<ReferenceCheck, String> {
    if !p99_ratio_max.is_finite() || p99_ratio_max <= 0.0 {
        return Err(format!(
            "invalid --p99-ratio-max '{p99_ratio_max}': must be a positive finite number"
        ));
    }
    if !p50_ratio_max.is_finite() || p50_ratio_max <= 0.0 {
        return Err(format!(
            "invalid --p50-ratio-max '{p50_ratio_max}': must be a positive finite number"
        ));
    }
    if !p99_noise_floor_ns.is_finite() || p99_noise_floor_ns < 0.0 {
        return Err(format!(
            "invalid --p99-noise-floor-us '{p99_noise_floor_ns}': must be a non-negative finite number"
        ));
    }
    let reference_scenarios: BTreeMap<&str, &ReferenceScenario> = reference
        .scenarios
        .iter()
        .map(|scenario| (scenario.name.as_str(), scenario))
        .collect();

    let mut comparisons = Vec::with_capacity(measured.len());
    let mut worst_p99_ratio: Option<f64> = None;
    let mut worst_p50_ratio = 0.0_f64;
    let mut missing_p99_scenarios = Vec::new();
    let mut p99_failures = Vec::new();

    for m in measured {
        let Some(ref_sc) = reference_scenarios.get(m.name.as_str()) else {
            return Err(format!(
                "reference report '{reference_path}' has no scenario '{}'",
                m.name
            ));
        };

        // p50 comparison (informative)
        let ref_p50 = ref_sc.p50_ns.filter(|v| v.is_finite() && *v > 0.0);
        let p50_ratio = ref_p50.map(|rp| {
            let r = m.p50_ns / rp;
            worst_p50_ratio = worst_p50_ratio.max(r);
            r
        });

        // max comparison (informative)
        let ref_max = ref_sc.max_ns.filter(|v| v.is_finite() && *v > 0.0);
        let max_ratio = ref_max.map(|rm| m.max_ns / rm);

        // p99 comparison (tail certification gate)
        let ref_p99 = ref_sc.p99_ns.filter(|v| v.is_finite() && *v > 0.0);
        let (p99_ratio, p99_passed) = match ref_p99 {
            Some(rp) => {
                let r = m.p99_ns / rp;
                let delta_ns = m.p99_ns - rp;
                let passed = r <= p99_ratio_max || delta_ns <= p99_noise_floor_ns;
                if delta_ns > p99_noise_floor_ns {
                    worst_p99_ratio = Some(worst_p99_ratio.map_or(r, |w| w.max(r)));
                }
                if !passed {
                    p99_failures.push((m.name.clone(), r));
                }
                (Some(r), Some(passed))
            }
            None => {
                missing_p99_scenarios.push(m.name.clone());
                (None, None)
            }
        };

        comparisons.push(ReferenceComparison {
            name: m.name.clone(),
            reference_p50_ns: ref_p50,
            measured_p50_ns: m.p50_ns,
            p50_ratio,
            reference_p99_ns: ref_p99,
            measured_p99_ns: m.p99_ns,
            p99_ratio,
            reference_max_ns: ref_max,
            measured_max_ns: m.max_ns,
            max_ratio,
            p99_passed,
        });
    }

    if worst_p99_ratio.is_none() {
        worst_p99_ratio = comparisons
            .iter()
            .filter_map(|c| c.p99_ratio)
            .reduce(f64::max);
    }

    let (status, passed, inconclusive_reason) = if !missing_p99_scenarios.is_empty() {
        (
            "INCONCLUSIVE".to_string(),
            false,
            Some(format!(
                "reference report '{reference_path}' lacks p99 tail statistics for scenarios: {}",
                missing_p99_scenarios.join(", ")
            )),
        )
    } else if !p99_failures.is_empty() {
        ("FAIL".to_string(), false, None)
    } else {
        ("PASS".to_string(), true, None)
    };

    Ok(ReferenceCheck {
        reference_path: reference_path.to_string(),
        reference_sha256: reference_sha256.to_string(),
        status,
        p99_ratio_max,
        p50_ratio_max,
        p99_noise_floor_ns,
        worst_p99_ratio,
        worst_p50_ratio,
        passed,
        inconclusive_reason,
        comparisons,
    })
}

pub(crate) fn parse_and_validate_reference_identity(
    bytes: &[u8],
    artifact_sha256: &str,
    label: &str,
) -> Result<ReferenceReport, String> {
    let reference: ReferenceReport = serde_json::from_slice(bytes)
        .map_err(|e| format!("invalid reference report {label}: {e}"))?;
    let reference_sha = reference
        .clap_artifact_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "reference_identity_missing: reference report {label} has no clap_artifact_sha256"
            )
        })?;
    if reference_sha != artifact_sha256 {
        return Err(format!(
            "reference_identity_mismatch: reference artifact SHA-256 ({reference_sha}) != current artifact ({artifact_sha256})"
        ));
    }
    if reference.overall_status.as_deref() == Some("FAIL") {
        return Err(format!(
            "reference_status_failed: reference report {label} has overall_status=FAIL"
        ));
    }
    Ok(reference)
}

pub(crate) fn validate_selectable_reference(
    bytes: &[u8],
    artifact_sha256: &str,
    label: &str,
) -> Result<ReferenceReport, String> {
    let reference = parse_and_validate_reference_identity(bytes, artifact_sha256, label)?;
    if reference.scenarios.is_empty() {
        return Err(format!(
            "reference_scenarios_empty: reference report {label} has no scenarios"
        ));
    }
    for sc in &reference.scenarios {
        if !sc.p99_ns.is_some_and(|v| v.is_finite() && v > 0.0) {
            return Err(format!(
                "reference_p99_missing: reference report {label} lacks finite positive p99_ns for scenario '{}'",
                sc.name
            ));
        }
    }
    Ok(reference)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReferenceSelection {
    Existing,
    PromoteCandidate(Vec<u8>),
    Missing(String),
}

pub(crate) fn select_reference_bytes(
    existing_bytes: Option<&[u8]>,
    existing_label: &str,
    candidate_bytes: Option<&[u8]>,
    candidate_label: &str,
    artifact_sha256: &str,
) -> ReferenceSelection {
    let existing_err = match existing_bytes {
        Some(bytes) => {
            match validate_selectable_reference(bytes, artifact_sha256, existing_label) {
                Ok(_) => return ReferenceSelection::Existing,
                Err(err) => err,
            }
        }
        None => "reference_file_missing".to_string(),
    };

    if let Some(bytes) = candidate_bytes
        && validate_selectable_reference(bytes, artifact_sha256, candidate_label).is_ok()
    {
        return ReferenceSelection::PromoteCandidate(bytes.to_vec());
    }

    ReferenceSelection::Missing(existing_err)
}

pub(crate) fn load_reference_check(
    reference_path: &Path,
    measured: &[ScenarioPerfMetrics],
    p99_ratio_max: f64,
    p50_ratio_max: f64,
    p99_noise_floor_ns: f64,
    artifact_sha256: &str,
) -> Result<ReferenceCheck, String> {
    let bytes = fs::read(reference_path).map_err(|e| {
        format!(
            "cannot read reference report {}: {e}",
            reference_path.display()
        )
    })?;
    let label = reference_path.display().to_string();
    let reference = parse_and_validate_reference_identity(&bytes, artifact_sha256, &label)?;
    let reference_sha256: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    evaluate_reference_series(
        measured,
        &reference,
        p99_ratio_max,
        p50_ratio_max,
        p99_noise_floor_ns,
        &reference_path.to_string_lossy(),
        &reference_sha256,
    )
}
