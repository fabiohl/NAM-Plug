// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Unit and equivalence tests for `audio_loop` gain ramp kernel.

use super::*;
use neural_amp_modeler_rs::dsp::smoother::ParamSmoother;

/// Reference implementation: advances an identical smoother one `tick()` per
/// sample and multiplies both channels by the same gain. The ramp kernel must be
/// bit-identical to this sequence (f64 accumulator, exact snap, linked stereo).
fn reference_ramp_apply(
    smoother: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    stereo: bool,
    detect_clip: bool,
) -> (bool, f32) {
    let mut input_clipped = false;
    for i in 0..buf_l.len() {
        let gain = smoother.tick();
        buf_l[i] *= gain;
        if stereo {
            buf_r[i] *= gain;
            if detect_clip && (buf_l[i].abs() > 1.0 || buf_r[i].abs() > 1.0) {
                input_clipped = true;
            }
        } else if detect_clip && buf_l[i].abs() > 1.0 {
            input_clipped = true;
        }
    }
    (input_clipped, smoother.current_value())
}

#[test]
fn test_apply_iir_gain_ramp_instant_jump_beta_zero() {
    // Invariant: ParamSmoother constructed with sample_rate <= 0 forces alpha = 1.0.
    // In this case, beta = 1 - alpha = 0.0.
    let mut smoother = ParamSmoother::new(1.0, 0.0, 20.0);
    assert_eq!(
        smoother.alpha(),
        1.0,
        "Smoother with sample_rate <= 0 must have alpha = 1.0"
    );

    let target = 0.42f32;
    smoother.set_target(target);

    const N: usize = 64;
    let mut buf_l = [0.8f32; N];
    let mut buf_r = [0.8f32; N];
    let mut clipped = false;

    // Execute ramp sub-block
    apply_iir_gain_ramp_sub_block(
        &mut smoother,
        &mut buf_l,
        &mut buf_r,
        0,
        N,
        true,
        &mut clipped,
        false,
    );

    // Verify smoother final value is finite and equals exact target (no NaN from 0/0 division)
    assert!(
        smoother.current_value().is_finite(),
        "Smoother final value must be finite, got {}",
        smoother.current_value()
    );
    assert_eq!(
        smoother.current_value(),
        target,
        "Smoother must snap to exact target on instant jump"
    );

    // Verify all buffer samples are finite and scaled by target
    for (i, &s) in buf_l.iter().enumerate() {
        assert!(s.is_finite(), "buf_l[{i}] must be finite");
        assert_eq!(s, 0.8 * target, "buf_l[{i}] must equal initial * target");
    }
    for (i, &s) in buf_r.iter().enumerate() {
        assert!(s.is_finite(), "buf_r[{i}] must be finite");
        assert_eq!(s, 0.8 * target, "buf_r[{i}] must equal initial * target");
    }

    // Verify subsequent sub-block: smoother is already at target, fast-path executes cleanly
    let mut buf_l2 = [1.0f32; N];
    let mut buf_r2 = [1.0f32; N];
    apply_iir_gain_ramp_sub_block(
        &mut smoother,
        &mut buf_l2,
        &mut buf_r2,
        0,
        N,
        false,
        &mut clipped,
        false,
    );
    assert!(smoother.current_value().is_finite());
    assert_eq!(smoother.current_value(), target);
    for (i, &s) in buf_l2.iter().enumerate() {
        assert_eq!(s, target, "buf_l2[{i}] must equal target");
    }
}

#[test]
fn test_apply_iir_gain_ramp_instant_jump_mono_path() {
    let mut smoother = ParamSmoother::new(2.0, -1.0, 20.0);
    smoother.set_target(0.1);

    const N: usize = 32;
    let mut buf_l = [0.5f32; N];
    let mut buf_r = [0.5f32; N];
    let mut clipped = false;

    apply_iir_gain_ramp_sub_block(
        &mut smoother,
        &mut buf_l,
        &mut buf_r,
        0,
        N,
        true,
        &mut clipped,
        true, // process_mono = true
    );

    assert!(smoother.current_value().is_finite());
    assert_eq!(smoother.current_value(), 0.1);
    for &s in buf_l.iter() {
        assert!(s.is_finite());
        assert_eq!(s, 0.5 * 0.1);
    }
}

#[test]
fn test_apply_iir_gain_ramp_bit_identity_equivalence() {
    // Invariant: bit-identity with reference algorithm over random gain trajectories
    // Fixed-seed LCG deterministic PRNG for 100% reproducible tests without external dependencies.
    let mut rng_state = 0x853c49e6748fea9b_u64;
    let mut next_f32 = |min: f32, max: f32| -> f32 {
        rng_state = rng_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let unit = ((rng_state >> 32) as u32 as f32) / (u32::MAX as f32);
        min + unit * (max - min)
    };

    let block_sizes = [1, 7, 8, 16, 31, 32, 64, 128, 256];
    let sample_rates = [44100.0, 48000.0, 96000.0, 192000.0];

    for &sr in &sample_rates {
        for &n in &block_sizes {
            for trajectory in 0..15 {
                let start_gain = next_f32(0.0, 2.5);
                let target_gain = next_f32(0.0, 2.5);
                let detect_clip = (trajectory % 2) == 0;
                let process_mono = (trajectory % 3) == 0;

                let mut smoother = ParamSmoother::new(start_gain, sr, 20.0);
                smoother.set_target(target_gain);
                let mut ref_smoother = smoother;

                // Allocate test buffers and copy them for reference comparison
                let mut test_l: Vec<f32> = (0..n).map(|_| next_f32(-1.5, 1.5)).collect();
                let mut test_r: Vec<f32> = (0..n).map(|_| next_f32(-1.5, 1.5)).collect();
                let mut ref_l = test_l.clone();
                let mut ref_r = test_r.clone();

                let mut test_clipped = false;

                // Run refactored kernel
                apply_iir_gain_ramp_sub_block(
                    &mut smoother,
                    &mut test_l,
                    &mut test_r,
                    0,
                    n,
                    detect_clip,
                    &mut test_clipped,
                    process_mono,
                );

                let stereo = !process_mono;

                // Run reference loop
                let (ref_clipped, ref_final) = reference_ramp_apply(
                    &mut ref_smoother,
                    &mut ref_l,
                    &mut ref_r,
                    stereo,
                    detect_clip,
                );

                // Assert 0 ULP bit-identity on all output samples
                for i in 0..n {
                    assert_eq!(
                        test_l[i].to_bits(),
                        ref_l[i].to_bits(),
                        "Bit-identity mismatch in Left channel at sample {i}, sr={sr}, n={n}: test={}, ref={}",
                        test_l[i],
                        ref_l[i]
                    );
                    if stereo {
                        assert_eq!(
                            test_r[i].to_bits(),
                            ref_r[i].to_bits(),
                            "Bit-identity mismatch in Right channel at sample {i}, sr={sr}, n={n}: test={}, ref={}",
                            test_r[i],
                            ref_r[i]
                        );
                    }
                }

                // Assert clipping detection equivalence
                assert_eq!(
                    test_clipped, ref_clipped,
                    "Clipping detection mismatch at sr={sr}, n={n}, detect_clip={detect_clip}, stereo={stereo}"
                );

                // Assert smoother final value 0 ULP bit-identity
                assert_eq!(
                    smoother.current_value().to_bits(),
                    ref_final.to_bits(),
                    "Smoother final value mismatch: test={}, ref={}",
                    smoother.current_value(),
                    ref_final
                );
            }
        }
    }
}

// ── piecewise fused ramp ≡ legacy per-event split ──────

use proptest::prelude::*;

/// Reference "legacy" path: the pre-S7 scheduler ended the sub-block at every
/// gain event and applied `apply_iir_gain_ramp_sub_block` once per piece with
/// the target updated at each event boundary. Reproduced here verbatim so the
/// fused helper can be proven numerically identical to it.
fn legacy_split_ramp(
    smoother: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    sorted_steps: &[(usize, f32)],
    process_mono: bool,
) {
    let n = buf_l.len();
    let mut pos = 0usize;
    for &(off, target) in sorted_steps {
        let off = off.min(n);
        if off > pos {
            apply_iir_gain_ramp_sub_block(
                smoother,
                buf_l,
                buf_r,
                pos,
                off - pos,
                false,
                &mut false,
                process_mono,
            );
            pos = off;
        }
        smoother.set_target(target);
    }
    if pos < n {
        apply_iir_gain_ramp_sub_block(
            smoother,
            buf_l,
            buf_r,
            pos,
            n - pos,
            false,
            &mut false,
            process_mono,
        );
    }
}

fn smoother_for_alpha(alpha: f32) -> ParamSmoother {
    // ParamSmoother derives alpha = 1 - exp(-2π fc / fs); invert to hit `alpha`.
    // (called offline in tests, so a libm-free f32 computation is fine)
    let fs = 48000.0f32;
    let fc = -(fs / (2.0 * std::f32::consts::PI)) * (1.0 - alpha).ln();
    ParamSmoother::new(1.0, fs, fc)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn prop_fused_ramp_bit_identical_to_legacy_split(
        n in 1usize..=512,
        alpha in 0.0002f32..0.4,
        initial in 0.01f32..4.0,
        mut steps in prop::collection::vec((0usize..1024, 0.001f32..8.0f32), 0..=8),
        process_mono in any::<bool>(),
    ) {
        steps.iter_mut().for_each(|s| s.0 = s.0.min(n.saturating_sub(1)));
        steps.sort_by_key(|s| s.0);

        let mut ref_l: Vec<f32> = (0..n).map(|i| ((i as f32) * 0.013).sin()).collect();
        let mut ref_r: Vec<f32> = (0..n).map(|i| ((i as f32) * 0.017).cos()).collect();
        let mut cand_l = ref_l.clone();
        let mut cand_r = ref_r.clone();

        let mut s_ref = smoother_for_alpha(alpha);
        s_ref.set(initial);
        s_ref.set_target(initial);

        let mut s_cand = smoother_for_alpha(alpha);
        s_cand.set(initial);
        s_cand.set_target(initial);

        legacy_split_ramp(&mut s_ref, &mut ref_l, &mut ref_r, &steps, process_mono);

        let gain_steps: Vec<GainStep> = steps
            .iter()
            .map(|&(off, target)| GainStep {
                offset: off as u32,
                target,
                is_input: true,
            })
            .collect();
        apply_gain_ramp_with_steps(
            &mut s_cand,
            &mut cand_l,
            &mut cand_r,
            0,
            n,
            &gain_steps,
            true,
            false,
            &mut false,
            process_mono,
        );

        prop_assert_eq!(s_cand.current_value().to_bits(), s_ref.current_value().to_bits());
        for i in 0..n {
            prop_assert_eq!(cand_l[i].to_bits(), ref_l[i].to_bits());
            if !process_mono {
                prop_assert_eq!(cand_r[i].to_bits(), ref_r[i].to_bits());
            }
        }
    }

    #[test]
    fn prop_empty_steps_equals_single_ramp(
        n in 1usize..=512,
        alpha in 0.0002f32..0.4,
        initial in 0.01f32..4.0,
        target in 0.01f32..8.0f32,
    ) {
        let mut a: Vec<f32> = (0..n).map(|i| ((i as f32) * 0.011).sin()).collect();
        let mut ar: Vec<f32> = vec![0.5; n];
        let mut b = a.clone();
        let mut br: Vec<f32> = vec![0.5; n];

        let mut s_a = smoother_for_alpha(alpha);
        s_a.set(initial);
        s_a.set_target(target);
        apply_iir_gain_ramp_sub_block(&mut s_a, &mut a, &mut ar, 0, n, false, &mut false, true);

        let mut s_b = smoother_for_alpha(alpha);
        s_b.set(initial);
        s_b.set_target(target);
        apply_gain_ramp_with_steps(
            &mut s_b, &mut b, &mut br, 0, n, &[], true, false, &mut false, true,
        );

        prop_assert_eq!(s_b.current_value().to_bits(), s_a.current_value().to_bits());
        for i in 0..n {
            prop_assert_eq!(b[i].to_bits(), a[i].to_bits());
        }
    }
}

// ── copy_output_from_sub_block fused candidate equivalence ─────────

fn assert_copy_variant_equivalent(
    n_out: usize,
    out_l_len: Option<usize>,
    out_r_len: Option<usize>,
    output_offset: usize,
    process_mono: bool,
    inject_nonfinite: bool,
) -> (f32, f32, f32, f32) {
    let buf_len = n_out.max(16);
    let mut src_l: Vec<f32> = (0..buf_len)
        .map(|i| ((i as f32) * 0.137).sin() * 0.85)
        .collect();
    let mut src_r: Vec<f32> = (0..buf_len)
        .map(|i| ((i as f32) * 0.193).cos() * 0.72)
        .collect();
    if inject_nonfinite {
        src_l[0] = f32::NAN;
        src_l[3] = f32::INFINITY;
        src_l[buf_len - 1] = f32::NEG_INFINITY;
        src_r[2] = f32::NAN;
        src_r[5] = f32::NEG_INFINITY;
    }

    let mut ref_l = out_l_len.map(|len| vec![-9.0f32; len]);
    let mut ref_r = out_r_len.map(|len| vec![-9.0f32; len]);
    let ref_metrics = {
        let mut ol = ref_l.as_deref_mut();
        let mut or = ref_r.as_deref_mut();
        copy_output_from_sub_block_two_pass_ref(
            &mut ol,
            &mut or,
            &src_l,
            &src_r,
            n_out,
            output_offset,
            process_mono,
        )
    };

    let mut cand_l = out_l_len.map(|len| vec![-9.0f32; len]);
    let mut cand_r = out_r_len.map(|len| vec![-9.0f32; len]);
    let cand_metrics = {
        let mut ol = cand_l.as_deref_mut();
        let mut or = cand_r.as_deref_mut();
        copy_output_from_sub_block(
            &mut ol,
            &mut or,
            &mut src_l,
            &mut src_r,
            n_out,
            output_offset,
            process_mono,
        )
    };

    let mut scalar_l = out_l_len.map(|len| vec![-9.0f32; len]);
    let mut scalar_r = out_r_len.map(|len| vec![-9.0f32; len]);
    let scalar_metrics = {
        let mut ol = scalar_l.as_deref_mut();
        let mut or = scalar_r.as_deref_mut();
        copy_output_from_sub_block_fused_scalar(
            &mut ol,
            &mut or,
            &src_l,
            &src_r,
            n_out,
            output_offset,
            process_mono,
        )
    };

    // Sample-by-sample bit identity (including sentinel prefix/suffix and NaN/Inf -> +0.0)
    assert_eq!(cand_l, ref_l, "fused_avx2: out_l mismatch");
    assert_eq!(cand_r, ref_r, "fused_avx2: out_r mismatch");
    assert_eq!(scalar_l, ref_l, "fused_scalar: out_l mismatch");
    assert_eq!(scalar_r, ref_r, "fused_scalar: out_r mismatch");

    // Peak bit identity
    assert_eq!(cand_metrics.0.to_bits(), ref_metrics.0.to_bits());
    assert_eq!(cand_metrics.1.to_bits(), ref_metrics.1.to_bits());
    assert_eq!(scalar_metrics.0.to_bits(), ref_metrics.0.to_bits());
    assert_eq!(scalar_metrics.1.to_bits(), ref_metrics.1.to_bits());

    // Sum-of-squares: scalar is bit-identical; 8-lane AVX2/FMA allows associative rounding delta
    assert_eq!(scalar_metrics.2.to_bits(), ref_metrics.2.to_bits());
    assert_eq!(scalar_metrics.3.to_bits(), ref_metrics.3.to_bits());
    let tol_l = 1e-5 * ref_metrics.2.max(1.0);
    let tol_r = 1e-5 * ref_metrics.3.max(1.0);
    assert!(
        (cand_metrics.2 - ref_metrics.2).abs() <= tol_l,
        "fused_avx2: sum_sq_l diff {} vs {}",
        cand_metrics.2,
        ref_metrics.2
    );
    assert!(
        (cand_metrics.3 - ref_metrics.3).abs() <= tol_r,
        "fused_avx2: sum_sq_r diff {} vs {}",
        cand_metrics.3,
        ref_metrics.3
    );

    if n_out >= buf_len {
        let mut dry_l = out_l_len.map(|len| vec![-9.0f32; len]);
        let mut dry_r = out_r_len.map(|len| vec![-9.0f32; len]);
        let dry_metrics = {
            let mut ol = dry_l.as_deref_mut();
            let mut or = dry_r.as_deref_mut();
            copy_delayed_dry_to_output(
                &mut ol,
                &mut or,
                &mut src_l,
                &mut src_r,
                output_offset,
                process_mono,
            )
        };
        assert_eq!(dry_l, cand_l, "copy_delayed_dry_to_output: out_l mismatch");
        assert_eq!(dry_r, cand_r, "copy_delayed_dry_to_output: out_r mismatch");
        assert_eq!(dry_metrics.0.to_bits(), cand_metrics.0.to_bits());
        assert_eq!(dry_metrics.1.to_bits(), cand_metrics.1.to_bits());
        assert_eq!(dry_metrics.2.to_bits(), cand_metrics.2.to_bits());
        assert_eq!(dry_metrics.3.to_bits(), cand_metrics.3.to_bits());
    }

    (
        (cand_metrics.2 - ref_metrics.2).abs(),
        (cand_metrics.3 - ref_metrics.3).abs(),
        if ref_metrics.2 > 0.0 {
            (cand_metrics.2 - ref_metrics.2).abs() / ref_metrics.2
        } else {
            0.0
        },
        if ref_metrics.3 > 0.0 {
            (cand_metrics.3 - ref_metrics.3).abs() / ref_metrics.3
        } else {
            0.0
        },
    )
}

#[test]
fn test_f10_copy_output_fused_candidates_equivalence() {
    let mut max_abs_diff = 0.0f32;
    let mut max_rel_diff = 0.0f32;
    for &n_out in &[0usize, 1, 7, 32, 37, 64, 128] {
        for &mono in &[false, true] {
            for &nonfinite in &[false, true] {
                for (ol, or) in [
                    (Some(n_out + 8), Some(n_out + 8)),
                    (Some(n_out / 2 + 4), Some(n_out + 4)),
                    (None, Some(n_out + 4)),
                    (Some(n_out + 4), None),
                ] {
                    let (dl, dr, rl, rr) =
                        assert_copy_variant_equivalent(n_out, ol, or, 4, mono, nonfinite);
                    max_abs_diff = max_abs_diff.max(dl).max(dr);
                    max_rel_diff = max_rel_diff.max(rl).max(rr);
                }
            }
        }
    }
    // Measured: max_abs_diff=1.144409e-5, max_rel_diff=3.564256e-7 across n_out in 0..=128.
    assert!(
        max_abs_diff <= 2e-5,
        "sum_sq max_abs_diff {max_abs_diff:e} exceeded threshold 2e-5"
    );
    assert!(
        max_rel_diff <= 1e-5,
        "sum_sq max_rel_diff {max_rel_diff:e} exceeded threshold 1e-5"
    );
}

fn f32_with_bit_offset(x: f32, delta: i64) -> f32 {
    f32::from_bits((i64::from(x.to_bits()) + delta) as u32)
}

#[test]
fn test_ramp_input_clip_boundary_matrix_is_strictly_greater_than_one() {
    // Measured: on the ramp path the gain is the f32 cast of the smoother tick, and the
    // clip decision is `|s * g| > 1.0` on the f32 product. Each case uses a fresh one-sample
    // block and a fresh latch so no state leaks between boundary samples.
    let mut base = ParamSmoother::new(1.5, 48000.0, 20.0);
    base.set_target(1.0);

    for k in 0..3usize {
        let mut probe = base;
        for _ in 0..k {
            probe.tick();
        }
        assert!(
            !probe.is_settled(),
            "step {k} must stay on the ramp (slow) path"
        );
        let g = {
            let mut next = probe;
            next.tick()
        };

        let s0 = 1.0f32 / g;
        let exact = (-8i64..=8)
            .map(|d| f32_with_bit_offset(s0, d))
            .find(|&s| s * g == 1.0)
            .unwrap_or_else(|| panic!("no f32 sample yields s * g == 1.0 for g={g}"));
        let above = f32_with_bit_offset(exact, 1);
        let below = f32_with_bit_offset(exact, -1);
        assert!(above * g > 1.0, "next f32 above must exceed 1.0 at g={g}");
        assert!(
            below * g < 1.0,
            "next f32 below must stay under 1.0 at g={g}"
        );

        for (label, sample, expect_clip) in [
            ("exactly 1.0 product", exact, false),
            ("next f32 above", above, true),
            ("next f32 below", below, false),
        ] {
            for sign in [1.0f32, -1.0] {
                let mut state = probe;
                let mut buf_l = [sign * sample];
                let mut buf_r = [sign * sample];
                let mut clipped = false;
                apply_iir_gain_ramp_sub_block(
                    &mut state,
                    &mut buf_l,
                    &mut buf_r,
                    0,
                    1,
                    true,
                    &mut clipped,
                    true,
                );
                assert_eq!(
                    clipped, expect_clip,
                    "mono ramp step {k}, {label}, sign {sign}: sample {sample}, gain {g}"
                );
                assert_eq!(buf_l[0], sign * sample * g, "ramp product must match s * g");
            }
        }

        for (label, sample, expect_clip) in [
            ("exactly 1.0 product", exact, false),
            ("next f32 above", above, true),
            ("next f32 below", below, false),
        ] {
            let mut state = probe;
            let mut buf_l = [0.0f32];
            let mut buf_r = [sample];
            let mut clipped = false;
            apply_iir_gain_ramp_sub_block(
                &mut state,
                &mut buf_l,
                &mut buf_r,
                0,
                1,
                true,
                &mut clipped,
                false,
            );
            assert_eq!(
                clipped, expect_clip,
                "stereo ramp step {k}, right-only {label}: sample {sample}, gain {g}"
            );
        }
    }
}

#[test]
fn t10_2_drain_tail_clears_stale_scratch_and_advances_smoothers_and_dc_blocker() {
    use crate::clap::processor::dsp::dry_delay::DryDelayLine;
    use crate::clap::processor::dsp::orchestrator::audio_loop::chunked::drain_tail_into;
    use crate::clap::processor::dsp::orchestrator::worker::GainStep;
    use crate::clap::processor::state::BypassCrossfader;
    use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
    use neural_amp_modeler_rs::dsp::adaptive::AdaptiveCompute;
    use neural_amp_modeler_rs::dsp::dc_blocker::DcBlocker;
    use neural_amp_modeler_rs::dsp::gate::{DynamicHysteresis, GateParams};
    use neural_amp_modeler_rs::dsp::limiter::OutputLimiter;
    use neural_amp_modeler_rs::dsp::oversample::OversampleEngine;
    use neural_amp_modeler_rs::dsp::resampler::NamResampler;
    use neural_amp_modeler_rs::loader::ChannelMode;
    use std::sync::atomic::AtomicU64;

    const N: usize = 64;
    let mut resampler = Box::new(NamResampler::new(48000, 48000).expect("resampler"));
    let mut os_l = Box::new(
        OversampleEngine::new(
            neural_amp_modeler_rs::dsp::oversample::OversampleFactor::Off,
            N,
        )
        .expect("os_l"),
    );
    let mut os_r = Box::new(
        OversampleEngine::new(
            neural_amp_modeler_rs::dsp::oversample::OversampleFactor::Off,
            N,
        )
        .expect("os_r"),
    );
    let mut model_l = None;
    let mut model_r = None;
    let mut silence_hyst = DynamicHysteresis::new();
    let mut mono_hyst = DynamicHysteresis::new();
    let mut process_mono = false;
    let rt_status = RtStatusFlags::default();
    let mut adaptive =
        AdaptiveCompute::new(neural_amp_modeler_rs::common::params::AdaptiveComputeMode::Off);
    let gate_params = GateParams::default();

    let mut ctx = DspPipelineContext {
        resampler: &mut resampler,
        os_l: &mut os_l,
        os_r: &mut os_r,
        active_model_l: &mut model_l,
        active_model_r: &mut model_r,
        input_gain_mult: 1.0,
        output_gain_mult: 1.0,
        gate_params: &gate_params,
        silence_hysteresis: &mut silence_hyst,
        mono_hysteresis: &mut mono_hyst,
        threshold_open_sq: 0.0,
        threshold_close_sq: 0.0,
        process_mono: &mut process_mono,
        rt_status: &rt_status,
        adaptive: &mut adaptive,
        bridge_writer: None,
        conv: None,
        conv_pair: None,
        sri_l: None,
        sri_r: None,
        channel_mode: ChannelMode::DualMono,
    };

    let mut host_l = [0.0f32; N];
    let mut host_r = [0.0f32; N];
    // Fill output scratch with non-zero sentinel representing stale wet audio.
    let mut out_l = [0.75f32; N];
    let mut out_r = [-0.5f32; N];
    let mut os_in_l = [0.0f32; N];
    let mut os_in_r = [0.0f32; N];
    let mut os_model_l = [0.0f32; N];
    let mut os_model_r = [0.0f32; N];
    let mut xfade_dry_l = [0.0f32; N];
    let mut xfade_dry_r = [0.0f32; N];
    let mut xfd_l = [0.0f32; N];
    let mut xfd_r = [0.0f32; N];

    let mut scratch = SubBlockScratch {
        buf_host_l: &mut host_l,
        buf_host_r: &mut host_r,
        buf_out_l: &mut out_l,
        buf_out_r: &mut out_r,
        buf_os_in_l: &mut os_in_l,
        buf_os_in_r: &mut os_in_r,
        buf_os_model_l: &mut os_model_l,
        buf_os_model_r: &mut os_model_r,
        buf_xfade_dry_l: &mut xfade_dry_l,
        buf_xfade_dry_r: &mut xfade_dry_r,
        buf_xfd_scratch_l: &mut xfd_l,
        buf_xfd_scratch_r: &mut xfd_r,
    };

    let mut cab_slot = None;
    let mut cab_needs_reset = false;
    let mut cab_nam_dirty = false;
    let mut cab_nam_generation = 0u64;
    let mut cab_nam_rebuild_in_flight = false;
    let cab_nam_rebuild_req = AtomicU64::new(0);
    let mut cab_bypass_xfade = BypassCrossfader::new(false);
    let mut cab_dry_delay = DryDelayLine::new(N, 0);
    let mut buf_cab_dry_l = [0.0f32; N];
    let mut buf_cab_dry_r = [0.0f32; N];
    let mut buf_cab_nam_in_l = [0.0f32; N];
    let mut buf_cab_nam_in_r = [0.0f32; N];
    let buf_cab_zero_l = [0.0f32; N];
    let buf_cab_zero_r = [0.0f32; N];
    let mut dc_blocker = DcBlocker::new();
    dc_blocker.set_enabled(true);
    // Seed non-zero DC state so we verify the filter actually advances on silence.
    let mut seed_l = [0.5f32; 16];
    let mut seed_r = [0.5f32; 16];
    dc_blocker.process_stereo(&mut seed_l, &mut seed_r);
    let mut output_limiter = OutputLimiter::new(48000);

    let mut cab = CabinetStage {
        cab_slot: &mut cab_slot,
        cab_bypass: false,
        cab_needs_reset: &mut cab_needs_reset,
        cab_nam_dirty: &mut cab_nam_dirty,
        cab_nam_generation: &mut cab_nam_generation,
        cab_nam_rebuild_in_flight: &mut cab_nam_rebuild_in_flight,
        cab_nam_rebuild_req: &cab_nam_rebuild_req,
        cab_bypass_xfade: &mut cab_bypass_xfade,
        cab_dry_delay: &mut cab_dry_delay,
        buf_cab_dry_l: &mut buf_cab_dry_l,
        buf_cab_dry_r: &mut buf_cab_dry_r,
        buf_cab_nam_in_l: &mut buf_cab_nam_in_l,
        buf_cab_nam_in_r: &mut buf_cab_nam_in_r,
        buf_cab_zero_l: &buf_cab_zero_l,
        buf_cab_zero_r: &buf_cab_zero_r,
        dc_blocker: &mut dc_blocker,
        dc_blocker_enabled: true,
        output_limiter: &mut output_limiter,
    };

    let mut smoother_out = ParamSmoother::new(1.0, 48000.0, 5.0);
    let mut smoother_cal_out = ParamSmoother::new(1.0, 48000.0, 5.0);
    smoother_cal_out.set_target(2.0);
    let steps = [GainStep {
        offset: 16,
        target: 0.25,
        is_input: false,
    }];

    let drained = drain_tail_into(
        N,
        &mut ctx,
        false,
        &mut smoother_out,
        &mut smoother_cal_out,
        &mut scratch,
        &mut cab,
        48000,
        &steps,
    );

    assert_eq!(
        drained, N,
        "non-zero DC blocker tail during silence must be reported for emission"
    );
    assert!(
        scratch
            .buf_out_l
            .iter()
            .chain(scratch.buf_out_r.iter())
            .all(|s| s.is_finite()),
        "drained silence tail must be finite"
    );
    assert!(
        scratch.buf_out_l[0].abs() < 0.6 && scratch.buf_out_r[0].abs() < 0.6,
        "stale wet scratch (0.75 / -0.5) must never survive drain_tail_into: L={}, R={}",
        scratch.buf_out_l[0],
        scratch.buf_out_r[0]
    );
    assert!(
        smoother_out.current_value() < 1.0 && smoother_out.current_value() > 0.25,
        "smoother_out must advance partway toward 0.25 without snapping prematurely: {}",
        smoother_out.current_value()
    );
    assert!(
        smoother_cal_out.current_value() > 1.0 && smoother_cal_out.current_value() < 2.0,
        "smoother_cal_out must advance without snapping prematurely: {}",
        smoother_cal_out.current_value()
    );
}
