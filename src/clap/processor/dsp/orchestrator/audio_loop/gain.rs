// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Gain smoothing, calibration scaling, and piecewise IIR ramp kernels for `audio_loop`.

use super::super::worker::GainStep;
use neural_amp_modeler_rs::dsp::gate::DynamicHysteresis;
use neural_amp_modeler_rs::dsp::pipeline::apply_output_stage;
use neural_amp_modeler_rs::dsp::smoother::ParamSmoother;

#[inline]
pub(super) fn advance_smoother_if_active(smoother: &mut ParamSmoother, n_samples: usize) {
    if !smoother.is_settled() {
        for _ in 0..n_samples {
            smoother.tick();
        }
        smoother.snap_to_target();
    }
}

/// Resolves the input calibration multiplier *before* the engine input stage.
///
/// While the calibration smoother is ramping, the ramp is applied to the buffer
/// exactly once here and the input stage receives a unity multiplier. Once the
/// smoother has settled, the stage applies the constant target. This prevents
/// the historical double calibration (`cal_in²`) across the normal, crossfade,
/// and chunked paths.
#[inline]
pub(super) fn resolve_input_calibration_before_stage(
    smoother_cal_in: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    offset: usize,
    n_samples: usize,
    process_mono: bool,
) -> f32 {
    if smoother_cal_in.is_settled() {
        smoother_cal_in.snap_to_target();
        smoother_cal_in.target_value()
    } else {
        let mut dummy = false;
        apply_iir_gain_ramp_sub_block(
            smoother_cal_in,
            buf_l,
            buf_r,
            offset,
            n_samples,
            false,
            &mut dummy,
            process_mono,
        );
        1.0
    }
}

#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "wrapper around apply_output_stage plus optional calibration smoother ramp"
)]
pub(super) fn apply_output_stage_calibrated(
    buf_out_l: &mut [f32],
    buf_out_r: &mut [f32],
    n_out: usize,
    smoother_cal_out: &mut ParamSmoother,
    silence_hysteresis: &mut DynamicHysteresis,
    rt_status: &neural_amp_modeler_rs::common::spsc::RtStatusFlags,
    process_mono: bool,
    adaptive: &mut neural_amp_modeler_rs::dsp::adaptive::AdaptiveCompute,
    shared_sample_rate: u32,
) {
    let cal_out_smoothing = !smoother_cal_out.is_settled();
    let scalar_cal_out = if cal_out_smoothing {
        1.0
    } else {
        smoother_cal_out.snap_to_target();
        smoother_cal_out.target_value()
    };
    apply_output_stage(
        buf_out_l,
        buf_out_r,
        n_out,
        scalar_cal_out,
        silence_hysteresis,
        rt_status,
        process_mono,
        adaptive,
        shared_sample_rate,
    );
    if cal_out_smoothing && n_out > 0 {
        let mut dummy = false;
        apply_iir_gain_ramp_sub_block(
            smoother_cal_out,
            buf_out_l,
            buf_out_r,
            0,
            n_out,
            false,
            &mut dummy,
            process_mono,
        );
    }
}

#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors apply_iir_gain_ramp_sub_block plus the fused step list"
)]
pub(super) fn apply_gain_ramp_with_steps(
    smoother: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    offset: usize,
    n: usize,
    steps: &[GainStep],
    want_input: bool,
    detect_clip: bool,
    input_clipped: &mut bool,
    process_mono: bool,
) {
    if steps.is_empty() {
        apply_iir_gain_ramp_sub_block(
            smoother,
            buf_l,
            buf_r,
            offset,
            n,
            detect_clip,
            input_clipped,
            process_mono,
        );
        return;
    }
    apply_gain_ramp_step_list(
        smoother,
        buf_l,
        buf_r,
        offset,
        n,
        steps,
        want_input,
        detect_clip,
        input_clipped,
        process_mono,
    );
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "outlined automation step splitter for piecewise IIR gain ramps"
)]
fn apply_gain_ramp_step_list(
    smoother: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    offset: usize,
    n: usize,
    steps: &[GainStep],
    want_input: bool,
    detect_clip: bool,
    input_clipped: &mut bool,
    process_mono: bool,
) {
    let end = offset + n;
    let mut pos = offset;
    for step in steps {
        if step.is_input != want_input {
            continue;
        }
        let step_off = offset + (step.offset as usize).min(n);
        if step_off > pos {
            apply_iir_gain_ramp_sub_block(
                smoother,
                buf_l,
                buf_r,
                pos,
                step_off - pos,
                detect_clip,
                input_clipped,
                process_mono,
            );
            pos = step_off;
        }
        // The target for the next piece is applied at this exact offset, so
        // the concatenated ramps equal the legacy per-event sub-block split.
        smoother.set_target(step.target);
    }
    if pos < end {
        apply_iir_gain_ramp_sub_block(
            smoother,
            buf_l,
            buf_r,
            pos,
            end - pos,
            detect_clip,
            input_clipped,
            process_mono,
        );
    }
}

#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "FFI design or complex DSP kernel signature required by construction"
)]
pub(crate) fn apply_iir_gain_ramp_sub_block(
    smoother: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    offset: usize,
    n: usize,
    detect_clip: bool,
    input_clipped: &mut bool,
    process_mono: bool,
) {
    #[cfg(feature = "dual-mono")]
    let stereo = !process_mono;
    #[cfg(not(feature = "dual-mono"))]
    let _stereo = false;
    #[cfg(not(feature = "dual-mono"))]
    let _ = (_stereo, process_mono);
    // Fast path: gain is stable — single SIMD multiply with the exact target.
    if smoother.is_settled() {
        smoother.snap_to_target();
        let gain = smoother.target_value();
        #[cfg(feature = "dual-mono")]
        {
            if stereo {
                if detect_clip {
                    // SAFETY: buf_l and buf_r slices are valid for length n.
                    let clipped = unsafe {
                        neural_amp_modeler_rs::math::dsp::gain::apply_gain_and_detect_clipping_stereo(
                            &mut buf_l[offset..offset + n],
                            &mut buf_r[offset..offset + n],
                            gain,
                        )
                    };
                    if clipped {
                        *input_clipped = true;
                    }
                } else {
                    // SAFETY: buf_l and buf_r slices are valid for length n.
                    unsafe {
                        neural_amp_modeler_rs::math::dsp::gain::apply_gain_stereo(
                            &mut buf_l[offset..offset + n],
                            &mut buf_r[offset..offset + n],
                            gain,
                        );
                    }
                }
            } else if detect_clip {
                // SAFETY: buf_l slice is valid for length n.
                let clipped = unsafe {
                    neural_amp_modeler_rs::math::dsp::gain::apply_gain_and_detect_clipping_mono(
                        &mut buf_l[offset..offset + n],
                        gain,
                    )
                };
                if clipped {
                    *input_clipped = true;
                }
            } else {
                neural_amp_modeler_rs::math::dsp::gain::apply_gain_simd(
                    &mut buf_l[offset..offset + n],
                    gain,
                );
            }
        }
        #[cfg(not(feature = "dual-mono"))]
        {
            let _ = buf_r;
            if detect_clip {
                // SAFETY: buf_l slice is valid for length n.
                let clipped = unsafe {
                    neural_amp_modeler_rs::math::dsp::gain::apply_gain_and_detect_clipping_mono(
                        &mut buf_l[offset..offset + n],
                        gain,
                    )
                };
                if clipped {
                    *input_clipped = true;
                }
            } else {
                neural_amp_modeler_rs::math::dsp::gain::apply_gain_simd(
                    &mut buf_l[offset..offset + n],
                    gain,
                );
            }
        }
        return;
    }

    apply_iir_gain_ramp_slow(
        smoother,
        buf_l,
        buf_r,
        offset,
        n,
        detect_clip,
        input_clipped,
        process_mono,
    );
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "outlined slow IIR ramp path keeps the steady-state fast path compact"
)]
fn apply_iir_gain_ramp_slow(
    smoother: &mut ParamSmoother,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
    offset: usize,
    n: usize,
    detect_clip: bool,
    input_clipped: &mut bool,
    process_mono: bool,
) {
    #[cfg(feature = "dual-mono")]
    let stereo = !process_mono;
    #[cfg(not(feature = "dual-mono"))]
    let _ = process_mono;

    let slice_l = &mut buf_l[offset..offset + n];
    #[cfg(feature = "dual-mono")]
    let slice_r = &mut buf_r[offset..offset + n];
    #[cfg(not(feature = "dual-mono"))]
    let _ = buf_r;

    // `tick()` keeps the accumulator in f64 and snaps exactly on convergence,
    // so the ramp can never stall at an f32 ULP fixed point.
    #[cfg(feature = "dual-mono")]
    if stereo {
        for (p_l, p_r) in slice_l.iter_mut().zip(slice_r.iter_mut()) {
            let gain = smoother.tick();
            *p_l *= gain;
            *p_r *= gain;
        }
    } else {
        for p_l in slice_l.iter_mut() {
            *p_l *= smoother.tick();
        }
    }
    #[cfg(not(feature = "dual-mono"))]
    for p_l in slice_l.iter_mut() {
        *p_l *= smoother.tick();
    }

    if detect_clip {
        let max_l = slice_l.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
        #[cfg(feature = "dual-mono")]
        let clipped = if stereo {
            let max_r = slice_r.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
            max_l > 1.0 || max_r > 1.0
        } else {
            max_l > 1.0
        };
        #[cfg(not(feature = "dual-mono"))]
        let clipped = max_l > 1.0;

        if clipped {
            *input_clipped = true;
        }
    }

    // The smoother already holds the exact post-ramp state (snapped on settle).
}
