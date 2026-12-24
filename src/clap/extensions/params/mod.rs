// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Implementation of the CLAP parameters extension for NAM-Plug.

pub mod audio;
mod descriptors;
pub mod main;

#[cfg(test)]
#[path = "params_test.rs"]
mod params_test;

/// Input gain parameter ID.
pub const PARAM_INPUT_GAIN: u32 = 0;
/// Output gain parameter ID.
pub const PARAM_OUTPUT_GAIN: u32 = 1;
/// Noise gate threshold parameter ID.
pub const PARAM_GATE_THRESH: u32 = 2;
/// Plugin bypass parameter ID.
pub const PARAM_BYPASS: u32 = 3;
/// Loaded model name parameter ID (read-only).
pub const PARAM_ACTIVE_MODEL: u32 = 4;
/// Adaptive compute mode parameter ID.
pub const PARAM_ADAPTIVE_COMPUTE: u32 = 5;
/// Manual slim override parameter ID.
pub const PARAM_SLIM_OVERRIDE: u32 = 6;
/// Oversampling factor parameter ID (stepped: Off/2x/4x).
pub const PARAM_OVERSAMPLE: u32 = 7;
/// Activation precision parameter ID (stepped: Fast/Standard).
pub const PARAM_ACTIVATION: u32 = 8;
/// Opt-in input calibration toggle parameter ID (`0.0 = Off`, `1.0 = On`).
pub const PARAM_CALIBRATE_INPUT: u32 = 9;
/// Input calibration reference level parameter ID (`[-60.0, 60.0]` dBu).
pub const PARAM_INPUT_CALIBRATION_LEVEL: u32 = 10;
/// Model output gain mode parameter ID (`0 = Raw`, `1 = Normalized`, `2 = Calibrated`).
pub const PARAM_OUTPUT_MODE: u32 = 11;
/// Noise gate operating mode parameter ID (`0 = Silence` legacy, `1 = Musical` expander).
pub const PARAM_GATE_MODE: u32 = 12;
/// Independent cabinet slot bypass parameter ID (`0.0 = Active`, `1.0 = Bypassed`).
pub const PARAM_CAB_BYPASS: u32 = 13;
/// Cabinet IR level policy parameter ID (engine `IrLevelPolicy` index).
pub const PARAM_IR_LEVEL_POLICY: u32 = 14;
/// Post-IR DC blocker toggle parameter ID (`0.0 = Off`, `1.0 = On`).
pub const PARAM_DC_BLOCKER: u32 = 15;
/// Dedicated noise gate enable parameter ID (`0.0 = Inactive`, `1.0 = Active`).
pub const PARAM_GATE_ACTIVE: u32 = 16;
/// Output safety policy parameter ID (`0 = Off`, `1 = Clamp`, `2 = SoftClip`).
pub const PARAM_OUTPUT_LIMIT: u32 = 17;
/// Gate-profile parameter ID (`0.0 = Off`, `1.0 = On`): forces the musical gate to `-80 dB`.
pub const PARAM_GATE_PROFILE: u32 = 18;
/// Total number of exposed CLAP parameters.
pub const PARAM_COUNT: usize = 19;

/// Unified Input Gain range minimum in dB.
pub const INPUT_GAIN_MIN_DB: f32 = -24.0;
/// Unified Input Gain range maximum in dB.
pub const INPUT_GAIN_MAX_DB: f32 = 24.0;
/// Unified Output Gain range minimum in dB.
pub const OUTPUT_GAIN_MIN_DB: f32 = -48.0;
/// Unified Output Gain range maximum in dB.
pub const OUTPUT_GAIN_MAX_DB: f32 = 24.0;

/// Output-limit policies exposed by the plugin (zero-latency subset).
pub const OUTPUT_LIMIT_OFF: u8 = 0;
/// Hard clamp output policy index.
pub const OUTPUT_LIMIT_CLAMP: u8 = 1;
/// Residual ADAA soft-clip output policy index.
pub const OUTPUT_LIMIT_SOFT_CLIP: u8 = 2;

/// Decodes the output-limit parameter into the engine policy.
#[inline]
pub fn output_limit_from_u8(val: u8) -> neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy {
    use neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy;
    match val {
        OUTPUT_LIMIT_CLAMP => OutputLimitPolicy::Clamp,
        OUTPUT_LIMIT_SOFT_CLIP => OutputLimitPolicy::SoftClip,
        _ => OutputLimitPolicy::Off,
    }
}

/// Encodes an engine output-limit policy into the plugin's zero-latency index.
#[inline]
pub fn output_limit_to_u8(policy: neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy) -> u8 {
    use neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy;
    match policy {
        OutputLimitPolicy::Clamp => OUTPUT_LIMIT_CLAMP,
        OutputLimitPolicy::SoftClip => OUTPUT_LIMIT_SOFT_CLIP,
        // True-peak look-ahead is not exposed in the plugin (would require PDC
        // changes); it degrades to the transparent soft clip.
        OutputLimitPolicy::TruePeak => OUTPUT_LIMIT_SOFT_CLIP,
        OutputLimitPolicy::Off => OUTPUT_LIMIT_OFF,
        _ => OUTPUT_LIMIT_OFF,
    }
}

/// Display label for a plugin output-limit index.
#[inline]
pub fn output_limit_label(val: u8) -> &'static str {
    match val {
        OUTPUT_LIMIT_CLAMP => "Clamp",
        OUTPUT_LIMIT_SOFT_CLIP => "Soft Clip",
        _ => "Off",
    }
}

/// Bypass atomic value: off.
pub const BYPASS_OFF: u32 = 0;
/// Bypass atomic value: on.
pub const BYPASS_ON: u32 = 1;

/// Convert a `u32` atomic bypass value to a `bool`.
#[inline]
pub fn bypass_u32_to_bool(val: u32) -> bool {
    val != 0
}

/// Convert a `bool` bypass to its `u32` atomic representation.
#[inline]
pub fn bypass_bool_to_u32(b: bool) -> u32 {
    if b { BYPASS_ON } else { BYPASS_OFF }
}

/// Convert a `f32` CLAP parameter value to a `bool` bypass.
#[inline]
pub fn bypass_f32_to_bool(val: f32) -> bool {
    val > 0.5
}

/// Activation precision atomic value: Fast (Padé/minimax approximation).
pub const ACTIVATION_FAST: u32 = 0;
/// Activation precision atomic value: Standard (exact-grade, universal default).
pub const ACTIVATION_STANDARD: u32 = 1;

/// Convert a `u32` atomic activation value to `ActivationPrecision`.
///
/// Any value other than `ACTIVATION_FAST` (including unrecognized/garbage
/// values) resolves to `Standard`, matching the universal default.
#[inline]
pub fn activation_u32_to_enum(
    val: u32,
) -> neural_amp_modeler_rs::math::activations::ActivationPrecision {
    if val == ACTIVATION_FAST {
        neural_amp_modeler_rs::math::activations::ActivationPrecision::Fast
    } else {
        neural_amp_modeler_rs::math::activations::ActivationPrecision::Standard
    }
}

/// Convert an `ActivationPrecision` to its `u32` atomic representation.
#[inline]
pub fn activation_enum_to_u32(
    mode: neural_amp_modeler_rs::math::activations::ActivationPrecision,
) -> u32 {
    mode as u32
}

/// Returns the sanitized, clamped, and type-validated value for a CLAP parameter.
///
/// If `val` is non-finite (`NaN`, `+Inf`, `-Inf`), returns the parameter's default value.
/// Otherwise clamps `val` to `[min, max]` and applies step rounding where appropriate.
#[inline]
pub fn sanitize_param_value(id: u32, val: f32) -> f32 {
    match id {
        PARAM_INPUT_GAIN => {
            if !val.is_finite() {
                0.0
            } else {
                val.clamp(INPUT_GAIN_MIN_DB, INPUT_GAIN_MAX_DB)
            }
        }
        PARAM_OUTPUT_GAIN => {
            if !val.is_finite() {
                0.0
            } else {
                val.clamp(OUTPUT_GAIN_MIN_DB, OUTPUT_GAIN_MAX_DB)
            }
        }
        PARAM_GATE_THRESH => {
            if !val.is_finite() {
                // v3 new-instance threshold; `Gate Active = false` keeps the gate
                // open without destroying this musical calibration point.
                -70.0
            } else {
                val.clamp(-90.0, 0.0)
            }
        }
        PARAM_BYPASS => {
            if !val.is_finite() {
                0.0
            } else if val >= 0.5 {
                1.0
            } else {
                0.0
            }
        }
        PARAM_ACTIVE_MODEL => {
            if !val.is_finite() {
                0.0
            } else {
                val.clamp(0.0, 1000.0)
            }
        }
        PARAM_ADAPTIVE_COMPUTE => {
            if !val.is_finite() {
                1.0
            } else {
                val.round().clamp(0.0, 2.0)
            }
        }
        PARAM_SLIM_OVERRIDE => {
            if !val.is_finite() {
                0.0
            } else {
                val.round().clamp(0.0, 2.0)
            }
        }
        PARAM_OVERSAMPLE => {
            if !val.is_finite() {
                0.0
            } else {
                val.round().clamp(0.0, 2.0)
            }
        }
        PARAM_ACTIVATION => {
            if !val.is_finite() {
                1.0
            } else {
                val.round().clamp(0.0, 1.0)
            }
        }
        PARAM_CALIBRATE_INPUT => {
            if !val.is_finite() {
                0.0
            } else if val >= 0.5 {
                1.0
            } else {
                0.0
            }
        }
        PARAM_INPUT_CALIBRATION_LEVEL => {
            let db = crate::clap::extensions::calibration::sanitize_calibration_level_dbu(val);
            (db * 10.0).round() / 10.0
        }
        PARAM_OUTPUT_MODE => {
            if !val.is_finite() {
                1.0
            } else {
                val.round().clamp(0.0, 2.0)
            }
        }
        PARAM_GATE_MODE => {
            if !val.is_finite() {
                0.0
            } else {
                val.round().clamp(0.0, 1.0)
            }
        }
        PARAM_CAB_BYPASS => {
            if !val.is_finite() {
                0.0
            } else if val >= 0.5 {
                1.0
            } else {
                0.0
            }
        }
        PARAM_IR_LEVEL_POLICY => {
            if !val.is_finite() {
                0.0
            } else {
                val.round().clamp(0.0, 4.0)
            }
        }
        PARAM_DC_BLOCKER | PARAM_GATE_ACTIVE | PARAM_GATE_PROFILE => {
            if !val.is_finite() {
                0.0
            } else if val >= 0.5 {
                1.0
            } else {
                0.0
            }
        }
        PARAM_OUTPUT_LIMIT => {
            if !val.is_finite() {
                0.0
            } else {
                val.round().clamp(0.0, 2.0)
            }
        }
        _ => {
            if !val.is_finite() {
                0.0
            } else {
                val
            }
        }
    }
}

/// Double-precision variant of `sanitize_param_value`.
#[inline]
pub fn sanitize_param_value_f64(id: u32, val: f64) -> f64 {
    sanitize_param_value(id, narrow_param_f64(val)) as f64
}

/// Narrows a host `f64` to `f32` without overflow: finite values saturate to the
/// `f32` range, so extreme finite inputs clamp to the parameter range instead of
/// becoming infinite. Non-finite inputs map to NaN, which every sanitizer and
/// modulation path already replaces with its default.
#[inline]
pub fn narrow_param_f64(val: f64) -> f32 {
    if val.is_finite() {
        val.clamp(f32::MIN as f64, f32::MAX as f64) as f32
    } else {
        f32::NAN
    }
}

/// Effective gain in dB: base plus modulation, clamped to the announced range of
/// the gain parameter `id` so automation cannot exceed the unified contract.
#[inline]
pub fn modulated_gain_db(id: u32, base_db: f32, modulation_db: f32) -> f32 {
    let (min, max) = if id == PARAM_OUTPUT_GAIN {
        (OUTPUT_GAIN_MIN_DB, OUTPUT_GAIN_MAX_DB)
    } else {
        (INPUT_GAIN_MIN_DB, INPUT_GAIN_MAX_DB)
    };
    (base_db + modulation_db).clamp(min, max)
}
