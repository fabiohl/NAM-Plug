// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use std::path::PathBuf;

/// Generates `num_samples` of a deterministic 440 Hz sine wave at 48 kHz.
/// Used as the standard excitation signal across inference benches.
pub fn generate_sine_440hz(num_samples: usize) -> Vec<f32> {
    const F0: f64 = 440.0;
    const SR: f64 = 48_000.0;
    let omega = 2.0 * std::f64::consts::PI * F0 / SR;
    (0..num_samples)
        .map(|i| ((i as f64 * omega).sin()) as f32)
        .collect()
}

pub fn generate_stereo_sine_440hz(num_samples: usize) -> (Vec<f32>, Vec<f32>) {
    let left = generate_sine_440hz(num_samples);
    let right = left.iter().map(|sample| -0.7 * sample).collect();
    (left, right)
}

/// Resolves the path to a model fixture under NAM-Plug `tests/fixtures/models/`.
pub fn model_path(filename: &str) -> PathBuf {
    if let Ok(dir) = std::env::var("NAM_FIXTURES_DIR") {
        let p = PathBuf::from(dir).join(filename);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(filename)
}

/// Writes a synthetic 512-sample IR WAV file for CabSim benchmarking.
///
/// The response is a deterministic, densely populated decaying tail (not just
/// two non-zero taps), so the `RingOut_GateClosed_IR_64_samp` drain has
/// observable energy across the whole IR window.
pub fn create_bench_ir_wav(sample_rate: u32) -> PathBuf {
    let ir_path = std::env::temp_dir().join(format!("nam_plug_bench_ir_{sample_rate}.wav"));
    let mut state = 0x1234_5678u32;
    let mut ir = Vec::with_capacity(512);
    for n in 0..512 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = ((state >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0;
        let envelope = (-6.0 * n as f32 / 512.0).exp();
        ir.push(noise * envelope * 0.25);
    }
    ir[0] = 1.0;
    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_path, &ir, sample_rate)
        .expect("write synthetic bench IR wav");
    ir_path
}
