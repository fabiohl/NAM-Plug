// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Explicit Cabinet IR level policy and convolution kernel builder.
//!
//! Decouples raw WAV sample storage (`ir_raw_samples` at native `original_rate`)
//! from the level policy applied when building the UPOLS [`CabSimPair`].
//! All operations here are strictly off-RT.

use neural_amp_modeler_rs::common::diagnostics::{NamDiagnostic, NamErrorCode, SystemSnapshot};
use neural_amp_modeler_rs::dsp::cabsim::adapter::{CabSimAdapter, CabSimPair};
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
use std::borrow::Cow;

/// Level policy applied to a cabinet impulse response before convolution.
///
/// Re-exported from the engine so cabinet conditioning is identical in every
/// host: continuous K-weighted loudness normalization (default), flat RMS,
/// preserved amplitude, legacy peak normalization and legacy plugin scaling.
pub use neural_amp_modeler_rs::dsp::cabsim::IrLevelPolicy;

/// Applies `policy` in-place to `samples` at `target_rate` Hz using the engine
/// implementation, returning the scalar gain factor applied.
pub(crate) fn apply_ir_level_policy(
    samples: &mut [f32],
    policy: IrLevelPolicy,
    target_rate: u32,
) -> f32 {
    neural_amp_modeler_rs::dsp::cabsim::apply_ir_level_policy(samples, policy, target_rate)
}

/// Resamples the raw IR to `host_rate` (when `original_rate` differs) and applies
/// `policy` at `host_rate`, returning the leveled kernel and the policy gain.
pub(crate) fn resolve_leveled_kernel(
    raw_samples: &[f32],
    original_rate: u32,
    host_rate: u32,
    policy: IrLevelPolicy,
    sys: &SystemSnapshot,
) -> Result<(Vec<f32>, f32), Box<NamDiagnostic>> {
    let resolved: Cow<'_, [f32]> = if original_rate > 0 && original_rate != host_rate {
        let resampled = CabSimIr::resample(raw_samples, original_rate, host_rate).map_err(|e| {
            Box::new(
                NamDiagnostic::new(NamErrorCode::IrLoadFailed, sys)
                    .message(format!(
                        "Failed to resample cab-sim IR ({original_rate} Hz -> {host_rate} Hz)"
                    ))
                    .param("error", e.to_string()),
            )
        })?;
        Cow::Owned(resampled)
    } else {
        Cow::Borrowed(raw_samples)
    };

    let mut leveled = resolved.into_owned();
    let gain = apply_ir_level_policy(&mut leveled, policy, host_rate);
    Ok((leveled, gain))
}

/// Resamples (when `original_rate != host_rate`), applies `policy`, and builds
/// a stereo-decoupled [`CabSimPair`] off-RT.
pub(crate) fn build_cabsim_pair_from_raw(
    raw_samples: &[f32],
    original_rate: u32,
    host_rate: u32,
    partition_size: usize,
    policy: IrLevelPolicy,
    sys: &SystemSnapshot,
) -> Result<CabSimPair, Box<NamDiagnostic>> {
    let (leveled, _gain) =
        resolve_leveled_kernel(raw_samples, original_rate, host_rate, policy, sys)?;

    let build_adapter = || {
        ConvEngine::new(&leveled, partition_size)
            .map_err(|e| {
                Box::new(
                    NamDiagnostic::new(e, sys)
                        .message("Failed to build convolution engine for cab-sim IR")
                        .hint("The IR samples require more memory than available."),
                )
            })
            .and_then(|engine| {
                CabSimAdapter::new(Box::new(engine)).map_err(|e| {
                    Box::new(
                        NamDiagnostic::new(e, sys)
                            .message("Failed to build cab-sim convolution adapter")
                            .hint("The IR samples require more memory than available."),
                    )
                })
            })
    };

    let l = build_adapter()?;
    let r = build_adapter()?;
    Ok(CabSimPair {
        l: Box::new(l),
        r: Box::new(r),
        sample_rate: host_rate,
        ir_is_mono: true, // both adapters built from the same leveled kernel
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_normalized_scales_half_and_clipping_irs_and_leaves_silence() {
        let mut half = vec![0.5, -0.25, 0.0];
        let g_half = apply_ir_level_policy(&mut half, IrLevelPolicy::PeakNormalized, 48_000);
        assert!((g_half - 2.0).abs() < 1e-6);
        assert!((half[0] - 1.0).abs() < 1e-6);
        assert!((half[1] + 0.5).abs() < 1e-6);

        let mut hot = vec![2.0, -1.0, 0.0];
        let g_hot = apply_ir_level_policy(&mut hot, IrLevelPolicy::PeakNormalized, 48_000);
        assert!((g_hot - 0.5).abs() < 1e-6);
        assert!((hot[0] - 1.0).abs() < 1e-6);

        let mut silent = vec![0.0; 16];
        let g_silent = apply_ir_level_policy(&mut silent, IrLevelPolicy::PeakNormalized, 48_000);
        assert_eq!(g_silent, 1.0);
        assert!(silent.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn preserved_keeps_original_amplitude() {
        let mut ir = vec![0.25, -0.125, 2.0];
        let original = ir.clone();
        let g = apply_ir_level_policy(&mut ir, IrLevelPolicy::Preserved, 48_000);
        assert_eq!(g, 1.0);
        assert_eq!(ir, original);
    }

    #[test]
    fn legacy_nam_plugin_matches_cpp_formula_across_sample_rates() {
        for &(rate, expected_gain) in &[
            (
                44_100u32,
                10.0_f64.powf(-18.0 / 20.0) * (48_000.0 / 44_100.0),
            ),
            (48_000u32, 10.0_f64.powf(-18.0 / 20.0)),
            (96_000u32, 10.0_f64.powf(-18.0 / 20.0) * 0.5),
        ] {
            let mut ir = vec![1.0, -0.5, 0.0];
            let g = apply_ir_level_policy(&mut ir, IrLevelPolicy::LegacyNamPlugin, rate);
            assert!((g as f64 - expected_gain).abs() < 1e-6);
            assert!((ir[0] as f64 - expected_gain).abs() < 1e-6);
            assert!((ir[1] as f64 + 0.5 * expected_gain).abs() < 1e-6);
        }
    }

    #[test]
    fn serde_roundtrip_and_default_compatibility() {
        let json = serde_json::to_string(&IrLevelPolicy::LegacyNamPlugin).unwrap();
        assert_eq!(json, "\"legacy-nam-plugin\"");
        let parsed: IrLevelPolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, IrLevelPolicy::LegacyNamPlugin);
        assert_eq!(IrLevelPolicy::default(), IrLevelPolicy::LoudnessNormalized);
    }

    fn reference_cabinet_net_gain(ir_rate: u32, host_rate: u32) -> f64 {
        let cabinet_level_db = -18.0 + 20.0 * (48_000.0 / f64::from(ir_rate)).log10();
        let core_resample_compensation = f64::from(ir_rate) / f64::from(host_rate);
        10f64.powf(cabinet_level_db / 20.0) * core_resample_compensation
    }

    #[test]
    fn legacy_gain_resolves_at_host_rate_and_matches_reference_net_gain() {
        let sys = SystemSnapshot::capture();
        for &(ir_rate, host_rate) in &[
            (44_100u32, 48_000u32),
            (96_000, 48_000),
            (48_000, 96_000),
            (48_000, 48_000),
        ] {
            let raw = vec![1.0f32; 4096];
            let (kernel, policy_gain) = resolve_leveled_kernel(
                &raw,
                ir_rate,
                host_rate,
                IrLevelPolicy::LegacyNamPlugin,
                &sys,
            )
            .unwrap();
            let mid = kernel.len() / 2;
            let policy_expected = 10f64.powf(-18.0 / 20.0) * (48_000.0 / f64::from(host_rate));
            assert!(
                (f64::from(policy_gain) - policy_expected).abs() <= 1e-6 * policy_expected,
                "ir {ir_rate} host {host_rate}: policy gain {policy_gain} != {policy_expected}"
            );
            let resample_dc = f64::from(kernel[mid]) / f64::from(policy_gain);
            assert!(
                (resample_dc - 1.0).abs() < 2e-3,
                "ir {ir_rate} host {host_rate}: resampler DC factor {resample_dc} != 1"
            );
            let reference_net = reference_cabinet_net_gain(ir_rate, host_rate);
            assert!(
                (f64::from(kernel[mid]) - reference_net).abs() <= 2e-3 * reference_net,
                "ir {ir_rate} host {host_rate}: net {} != reference {reference_net}",
                kernel[mid]
            );
            if ir_rate != host_rate {
                let ir_rate_convention = 10f64.powf(-18.0 / 20.0) * (48_000.0 / f64::from(ir_rate));
                assert!(
                    (f64::from(policy_gain) - ir_rate_convention).abs() > 1e-3 * ir_rate_convention,
                    "ir {ir_rate} host {host_rate}: policy must not use the IR rate"
                );
            }
        }
    }
}
