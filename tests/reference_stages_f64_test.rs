// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Double-precision transcription of the reference plugin's calibration gain stages,
//! checked against NAM-Plug's `compute_calibration_multipliers` over a configuration grid.
//!
//! Source: `NeuralAmpModeler.cpp` of `NeuralAmpModelerPlugin` v0.8.2 (commit
//! `698c4e2f`), `_SetInputGain` (lines 712-721) and `_SetOutputGain` (lines 723-758).
//! The transcription is literal: no term is simplified or corrected. See
//! docs/reference-parity.md section 1 for the reference provenance.
//!
//! Covered: input calibration, output modes `Raw` / `Normalized` / `Calibrated`, the
//! missing-metadata fallbacks, and a negative control proving the grid detects a
//! transcription defect. Not covered here: the noise gate, which is transcribed in
//! `musical_gate_parity_test.rs`, and the cabinet WAV scaling, which is measured by the
//! reference parity harness.

use nam_plug::clap::extensions::calibration::{
    CalibrationConfig, ModelCalibrationMeta, OutputMode, compute_calibration_multipliers,
};

// Measured: worst deviation over the 72-point grid is 9.686e-7 dB, from f32 storage of the multipliers.
const TOL_DB: f64 = 1e-4;

#[derive(Clone, Copy)]
enum CppOutputMode {
    Raw,
    Normalized,
    Calibrated,
}

#[derive(Clone, Copy)]
struct CppModel {
    has_input_level: bool,
    input_level: f64,
    has_output_level: bool,
    output_level: f64,
    has_loudness: bool,
    loudness: f64,
}

/// `_SetInputGain`: the calibration term is added only when the model has an input level
/// and `CalibrateInput` is enabled. The user input level parameter is passed as zero.
fn cpp_input_gain_db(calibrate_input: bool, calibration_level_db: f64, model: CppModel) -> f64 {
    let mut gain_db = 0.0;
    if model.has_input_level && calibrate_input {
        gain_db += calibration_level_db - model.input_level;
    }
    gain_db
}

/// `_SetOutputGain`, calibration terms only. The user output level parameter is zero.
/// `Raw` adds nothing. `Normalized` targets -18 dB from the model loudness.
/// `Calibrated` matches the model output level to the calibration level.
fn cpp_output_gain_db(mode: CppOutputMode, calibration_level_db: f64, model: CppModel) -> f64 {
    let mut gain_db = 0.0;
    match mode {
        CppOutputMode::Raw => {}
        CppOutputMode::Normalized => {
            if model.has_loudness {
                gain_db += -18.0 - model.loudness;
            }
        }
        CppOutputMode::Calibrated => {
            if model.has_output_level {
                gain_db += model.output_level - calibration_level_db;
            }
        }
    }
    gain_db
}

fn mult_to_db(mult: f32) -> f64 {
    20.0 * f64::from(mult).log10()
}

fn model_pairs() -> Vec<(ModelCalibrationMeta, CppModel)> {
    vec![
        (
            ModelCalibrationMeta {
                has_model: true,
                input_level_dbu: Some(18.3),
                output_level_dbu: Some(12.3),
                loudness: Some(-37.840_687),
            },
            CppModel {
                has_input_level: true,
                input_level: 18.3,
                has_output_level: true,
                output_level: 12.3,
                has_loudness: true,
                loudness: -37.840_687,
            },
        ),
        (
            ModelCalibrationMeta {
                has_model: true,
                input_level_dbu: Some(6.0),
                output_level_dbu: Some(0.0),
                loudness: Some(-24.0),
            },
            CppModel {
                has_input_level: true,
                input_level: 6.0,
                has_output_level: true,
                output_level: 0.0,
                has_loudness: true,
                loudness: -24.0,
            },
        ),
        (
            ModelCalibrationMeta {
                has_model: true,
                input_level_dbu: None,
                output_level_dbu: None,
                loudness: None,
            },
            CppModel {
                has_input_level: false,
                input_level: 0.0,
                has_output_level: false,
                output_level: 0.0,
                has_loudness: false,
                loudness: 0.0,
            },
        ),
    ]
}

const CAL_LEVELS_DBU: [f32; 4] = [-20.0, 0.0, 12.0, 24.0];
const MODES: [(OutputMode, CppOutputMode); 3] = [
    (OutputMode::Raw, CppOutputMode::Raw),
    (OutputMode::Normalized, CppOutputMode::Normalized),
    (OutputMode::Calibrated, CppOutputMode::Calibrated),
];

struct GridPoint {
    label: String,
    rust_in_db: f64,
    rust_out_db: f64,
    cpp_in_db: f64,
    cpp_out_db: f64,
}

fn grid_points(
    input_term: impl Fn(bool, f64, CppModel) -> f64,
    output_term: impl Fn(CppOutputMode, f64, CppModel) -> f64,
) -> Vec<GridPoint> {
    let mut points = Vec::new();
    for (model_idx, (meta, cpp_model)) in model_pairs().into_iter().enumerate() {
        for calibrate in [false, true] {
            for &level in &CAL_LEVELS_DBU {
                for (rust_mode, cpp_mode) in MODES {
                    let cfg = CalibrationConfig {
                        calibrate_input: calibrate,
                        input_calibration_level_dbu: level,
                        output_mode: rust_mode,
                    };
                    let (in_mult, out_mult) = compute_calibration_multipliers(meta, cfg);
                    points.push(GridPoint {
                        label: format!(
                            "model={model_idx} calibrate={calibrate} level={level} mode={rust_mode:?}"
                        ),
                        rust_in_db: mult_to_db(in_mult),
                        rust_out_db: mult_to_db(out_mult),
                        cpp_in_db: input_term(calibrate, f64::from(level), cpp_model),
                        cpp_out_db: output_term(cpp_mode, f64::from(level), cpp_model),
                    });
                }
            }
        }
    }
    points
}

#[test]
fn t01_calibration_multipliers_match_reference_transcription_over_grid() {
    let points = grid_points(cpp_input_gain_db, cpp_output_gain_db);
    assert_eq!(points.len(), 3 * 2 * 4 * 3, "grid size changed");

    let mut max_dev = 0.0_f64;
    let mut worst = String::new();
    for p in &points {
        for (rust_db, cpp_db, side) in [
            (p.rust_in_db, p.cpp_in_db, "input"),
            (p.rust_out_db, p.cpp_out_db, "output"),
        ] {
            let dev = (rust_db - cpp_db).abs();
            if dev > max_dev {
                max_dev = dev;
                worst = format!("{} side={side} rust={rust_db:.6} cpp={cpp_db:.6}", p.label);
            }
        }
    }
    assert!(
        max_dev < TOL_DB,
        "calibration divergence {max_dev:.3e} dB at {worst}"
    );
}

#[test]
fn t02_negative_control_detects_flipped_input_term_and_wrong_loudness_target() {
    let flipped_input = |calibrate: bool, level: f64, model: CppModel| {
        let mut gain_db = 0.0;
        if model.has_input_level && calibrate {
            gain_db += model.input_level - level;
        }
        gain_db
    };
    let points = grid_points(flipped_input, cpp_output_gain_db);
    let input_defects = points
        .iter()
        .filter(|p| (p.rust_in_db - p.cpp_in_db).abs() > 1.0)
        .count();
    assert!(
        input_defects > 0,
        "a sign-flipped input calibration term must be detected by the grid"
    );

    let target_minus_20 = |mode: CppOutputMode, level: f64, model: CppModel| {
        let mut gain_db = 0.0;
        match mode {
            CppOutputMode::Raw => {}
            CppOutputMode::Normalized => {
                if model.has_loudness {
                    gain_db += -20.0 - model.loudness;
                }
            }
            CppOutputMode::Calibrated => {
                if model.has_output_level {
                    gain_db += model.output_level - level;
                }
            }
        }
        gain_db
    };
    let points = grid_points(cpp_input_gain_db, target_minus_20);
    let output_defects = points
        .iter()
        .filter(|p| (p.rust_out_db - p.cpp_out_db).abs() > 1.0)
        .count();
    assert!(
        output_defects > 0,
        "a wrong Normalized target must be detected by the grid"
    );
}

#[test]
fn t03_reference_literals_pinned_for_known_fixture() {
    let meta = ModelCalibrationMeta {
        has_model: true,
        input_level_dbu: Some(6.0),
        output_level_dbu: Some(0.0),
        loudness: Some(-24.0),
    };

    let (in_mult, out_mult) = compute_calibration_multipliers(
        meta,
        CalibrationConfig {
            calibrate_input: true,
            input_calibration_level_dbu: 12.0,
            output_mode: OutputMode::Normalized,
        },
    );
    assert!((mult_to_db(in_mult) - 6.0).abs() < TOL_DB);
    assert!((mult_to_db(out_mult) - 6.0).abs() < TOL_DB);

    let (in_raw, out_raw) = compute_calibration_multipliers(
        meta,
        CalibrationConfig {
            calibrate_input: false,
            input_calibration_level_dbu: 12.0,
            output_mode: OutputMode::Raw,
        },
    );
    assert_eq!(in_raw, 1.0);
    assert_eq!(out_raw, 1.0);
}
