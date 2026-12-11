// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;

const FS: u32 = 48_000;
const BLOCK: usize = 64;
const N: usize = 48_000;
const EVENT: usize = 9_600;
const RAMP_SAMPLES: usize = 480;
const WINDOW: usize = 2_400;

fn gate_scratch() -> [Box<[f32]>; 4] {
    std::array::from_fn(|_| vec![1.0f32; MAX_RESAMP_BUF].into_boxed_slice())
}

fn sine(freq: f64, amp: f32) -> Vec<f32> {
    (0..N)
        .map(|i| amp * (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(FS)).sin() as f32)
        .collect()
}

fn stage_gains(stage: &mut GateStage, x: &[f32], start: usize, end: usize, out: &mut [f32]) {
    let mut i = start;
    while i < end {
        let n = (end - i).min(BLOCK);
        stage.process_trigger(&x[i..i + n], &x[i..i + n], n, true);
        let mut l = vec![1.0f32; n];
        let mut r = vec![1.0f32; n];
        stage.apply_gain(&mut l, &mut r, n, true);
        out[i..i + n].copy_from_slice(&l);
        i += n;
    }
}

fn plain_gains(gate: &mut MusicalNoiseGate, x: &[f32], start: usize, end: usize, out: &mut [f32]) {
    let mut i = start;
    while i < end {
        let n = (end - i).min(BLOCK);
        gate.process_trigger(&x[i..i + n], &x[i..i + n], n, true);
        let mut l = vec![1.0f32; n];
        let mut r = vec![1.0f32; n];
        gate.apply_gain(&mut l, &mut r, n, true);
        out[i..i + n].copy_from_slice(&l);
        i += n;
    }
}

fn excess_ratio(x: &[f32], g: &[f32], g_ref: &[f32], event: usize) -> f64 {
    let lo = event.saturating_sub(WINDOW).max(1);
    let hi = (event + WINDOW).min(N);
    let e = |i: usize| f64::from(x[i]) * (f64::from(g[i]) - f64::from(g_ref[i]));
    let mut max_de = 0.0f64;
    let mut max_dx = 0.0f64;
    for i in lo..hi {
        max_de = max_de.max((e(i) - e(i - 1)).abs());
        max_dx = max_dx.max(f64::from(x[i] - x[i - 1]).abs());
    }
    max_de / max_dx.max(1e-12)
}

fn output_jump_ratio(x: &[f32], g: &[f32], event: usize) -> f64 {
    let lo = event.saturating_sub(WINDOW).max(1);
    let hi = (event + WINDOW).min(N);
    let y = |i: usize| f64::from(x[i]) * f64::from(g[i]);
    let mut max_dy = 0.0f64;
    let mut max_dx = 0.0f64;
    for i in lo..hi {
        max_dy = max_dy.max((y(i) - y(i - 1)).abs());
        max_dx = max_dx.max(f64::from(x[i] - x[i - 1]).abs());
    }
    max_dy / max_dx.max(1e-12)
}

#[test]
fn profile_off_matches_user_gate_bit_for_bit() {
    let x = sine(1000.0, 0.1);
    let mut stage = GateStage::new(FS, gate_scratch());
    stage.set_threshold(-70.0, true);
    let mut plain = MusicalNoiseGate::new(FS);
    plain.set_threshold(-70.0, true);
    let mut a = vec![0.0f32; N];
    let mut b = vec![0.0f32; N];
    stage_gains(&mut stage, &x, 0, N, &mut a);
    plain_gains(&mut plain, &x, 0, N, &mut b);
    assert!(a == b);
}

#[test]
fn profile_steady_state_matches_profile_gate() {
    let x = sine(100.0, 0.1);
    let mut stage = GateStage::new(FS, gate_scratch());
    stage.set_threshold(-70.0, true);
    stage.set_gate_profile(true);
    let mut plain = MusicalNoiseGate::new(FS);
    plain.set_threshold(GATE_PROFILE_THRESHOLD_DB, true);
    let mut a = vec![0.0f32; N];
    let mut b = vec![0.0f32; N];
    stage_gains(&mut stage, &x, 0, N, &mut a);
    plain_gains(&mut plain, &x, 0, N, &mut b);
    assert!(a[2 * RAMP_SAMPLES..] == b[2 * RAMP_SAMPLES..]);
}

#[test]
fn profile_ignores_user_threshold_while_active() {
    let x = sine(1000.0, 0.1);
    let mut a_stage = GateStage::new(FS, gate_scratch());
    a_stage.set_threshold(-70.0, true);
    a_stage.set_gate_profile(true);
    let mut b_stage = GateStage::new(FS, gate_scratch());
    b_stage.set_threshold(-40.0, true);
    b_stage.set_gate_profile(true);
    let mut a = vec![0.0f32; N];
    let mut b = vec![0.0f32; N];
    stage_gains(&mut a_stage, &x, 0, N, &mut a);
    stage_gains(&mut b_stage, &x, 0, N, &mut b);
    assert!(a[2 * RAMP_SAMPLES..] == b[2 * RAMP_SAMPLES..]);
}

#[test]
fn forward_transition_stays_within_gate_slope_and_dip_limit() {
    for &freq in &[100.0f64, 1000.0] {
        let x = sine(freq, 0.1);
        let mut reference_gate = MusicalNoiseGate::new(FS);
        reference_gate.set_threshold(GATE_PROFILE_THRESHOLD_DB, true);
        let mut g_ref = vec![0.0f32; N];
        plain_gains(&mut reference_gate, &x, 0, N, &mut g_ref);

        let mut stage = GateStage::new(FS, gate_scratch());
        let mut g = vec![0.0f32; N];
        stage_gains(&mut stage, &x, 0, EVENT, &mut g);
        stage.set_gate_profile(true);
        stage_gains(&mut stage, &x, EVENT, N, &mut g);

        assert!(
            excess_ratio(&x, &g, &g_ref, EVENT) <= 1.0 + 1e-3,
            "excess above M2' for {freq} Hz"
        );
        let min_gain = g[EVENT..EVENT + RAMP_SAMPLES]
            .iter()
            .fold(f32::INFINITY, |m, &v| m.min(v));
        assert!(
            min_gain >= 0.501,
            "dip below -6 dB for {freq} Hz: {min_gain}"
        );
    }
}

#[test]
fn reverse_transition_is_continuous() {
    for &freq in &[100.0f64, 1000.0] {
        let x = sine(freq, 0.1);
        let mut stage = GateStage::new(FS, gate_scratch());
        stage.set_gate_profile(true);
        let mut g = vec![0.0f32; N];
        stage_gains(&mut stage, &x, 0, EVENT, &mut g);
        stage.set_gate_profile(false);
        stage_gains(&mut stage, &x, EVENT, N, &mut g);
        assert!(
            output_jump_ratio(&x, &g, EVENT) <= 1.0 + 1e-3,
            "reverse jump above input slope for {freq} Hz"
        );
    }
}

#[test]
fn profile_toggle_round_trip_returns_to_user_path() {
    let x = sine(1000.0, 0.1);
    let mut stage = GateStage::new(FS, gate_scratch());
    stage.set_threshold(-70.0, true);
    let mut plain = MusicalNoiseGate::new(FS);
    plain.set_threshold(-70.0, true);
    let mut a = vec![0.0f32; N];
    let mut b = vec![0.0f32; N];
    stage_gains(&mut stage, &x, 0, EVENT, &mut a);
    stage.set_gate_profile(true);
    stage_gains(&mut stage, &x, EVENT, 2 * EVENT, &mut a);
    stage.set_gate_profile(false);
    stage_gains(&mut stage, &x, 2 * EVENT, N, &mut a);
    plain_gains(&mut plain, &x, 0, N, &mut b);
    assert!(a[3 * EVENT..] == b[3 * EVENT..]);
}
