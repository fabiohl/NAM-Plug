// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Unit tests for the non-timed probe oracle of `nam_perf_guard`.
//!
//! The certification gate is fail-closed: these tests pin the probe decision
//! so a passthrough tolerance change, a NaN leak, or a silent stereo collapse
//! is caught before the artifact certification stage.

use super::*;

const SR: f64 = 48_000.0;

fn stereo_probe_input(n: usize) -> (Vec<f32>, Vec<f32>) {
    let mut in_l = vec![0.0; n];
    let mut in_r = vec![0.0; n];
    fill_probe_signal(&mut in_l, &mut in_r, SR, true);
    (in_l, in_r)
}

#[test]
fn passthrough_probe_accepts_ac_dual_mono_within_tolerance() {
    let (in_l, in_r) = stereo_probe_input(64);
    let out_l = in_l.clone();
    let out_r = in_r.clone();
    let eval = evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, false, true)
        .expect("passthrough AC probe must pass within tolerance");
    assert!(eval.max_abs_diff <= PASSTHROUGH_PROBE_MAX_DIFF);
    assert!(eval.stereo_max_diff > STEREO_PROBE_MIN_DIFF);
}

#[test]
fn passthrough_probe_rejects_deviation_above_tolerance() {
    let (in_l, in_r) = stereo_probe_input(64);
    let mut out_l = in_l.clone();
    let out_r = in_r.clone();
    out_l[0] += (PASSTHROUGH_PROBE_MAX_DIFF * 2.0) as f32;
    let err = evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, false, true)
        .expect_err("passthrough deviation above tolerance must fail closed");
    assert!(err.starts_with("probe_passthrough_mismatch:"), "{err}");
}

#[test]
fn stereo_model_probe_rejects_collapsed_channels() {
    let (in_l, in_r) = stereo_probe_input(64);
    let out_l: Vec<f32> = in_l.iter().map(|s| s * 2.0).collect();
    let out_r = out_l.clone();
    let err = evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, true, true)
        .expect_err("stereo model probe must reject L == R output");
    assert!(err.starts_with("probe_stereo_collapse:"), "{err}");
}

#[test]
fn stereo_model_probe_accepts_distinct_channels() {
    let (in_l, in_r) = stereo_probe_input(64);
    let out_l: Vec<f32> = in_l.iter().map(|s| s * 2.0).collect();
    let out_r: Vec<f32> = in_r.iter().map(|s| -s * 0.5).collect();
    evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, true, true)
        .expect("distinct stereo model output must pass");
}

#[test]
fn probe_rejects_non_finite_output() {
    let (in_l, in_r) = stereo_probe_input(64);
    let mut out_l = in_l.clone();
    let out_r = in_r.clone();
    out_l[7] = f32::NAN;
    let err = evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, false, true)
        .expect_err("NaN output must fail closed");
    assert!(err.starts_with("probe_non_finite_output:"), "{err}");
}

#[test]
fn mono_probe_accepts_identical_channels() {
    let mut in_l = vec![0.0; 64];
    let mut in_r = vec![0.0; 64];
    fill_probe_signal(&mut in_l, &mut in_r, SR, false);
    let out_l = in_l.clone();
    let out_r = in_l.clone();
    evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, false, false)
        .expect("mono passthrough probe with L == R must pass");
}
