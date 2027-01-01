// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::chunked::drain_tail_into;
use super::*;

/// Blends the wet and dry legs over the remaining bypass crossfade window and advances
/// the crossfader. Samples past the window take the dry leg (bypass target) or silence
/// (engaged target), so the steady-state wet path never carries these locals.
#[cold]
#[inline(never)]
fn mix_bypass_crossfade(
    scratch: &mut SubBlockScratch<'_>,
    crossfader: &mut BypassCrossfader,
    n_out: usize,
    dry_n: usize,
    process_mono: bool,
    out_mono: bool,
) {
    let n_xfade_raw = n_out.min(crossfader.remaining);
    let n_xfade = n_xfade_raw.min(dry_n);
    debug_assert!(
        n_xfade <= dry_n,
        "n_xfade ({n_xfade}) exceeded dry_n ({dry_n}) in bypass crossfade"
    );
    let step = crossfader.step;
    let mut mix = crossfader.mix;

    let (dry_l, dry_r, wet_l, wet_r) = {
        let s = &mut *scratch;
        (
            &s.buf_xfade_dry_l[..n_xfade],
            &s.buf_xfade_dry_r[..n_xfade],
            &mut s.buf_out_l[..n_xfade],
            &mut s.buf_out_r[..n_xfade],
        )
    };
    for i in 0..n_xfade {
        let d_l = dry_l[i];
        let d_r = if process_mono { d_l } else { dry_r[i] };
        let w_r_in = if out_mono { wet_l[i] } else { wet_r[i] };
        wet_l[i] = d_l + (wet_l[i] - d_l) * mix;
        wet_r[i] = d_r + (w_r_in - d_r) * mix;
        mix += step;
    }

    for i in n_xfade..n_xfade_raw {
        scratch.buf_out_l[i] *= mix;
        if out_mono {
            scratch.buf_out_r[i] = scratch.buf_out_l[i];
        } else {
            scratch.buf_out_r[i] *= mix;
        }
        mix += step;
    }

    let final_mix = if crossfader.target { 0.0 } else { 1.0 };
    if (final_mix - 1.0f32).abs() > f32::EPSILON {
        for i in n_xfade_raw..n_out {
            if i < dry_n {
                scratch.buf_out_l[i] = scratch.buf_xfade_dry_l[i];
                scratch.buf_out_r[i] = if process_mono {
                    scratch.buf_xfade_dry_l[i]
                } else {
                    scratch.buf_xfade_dry_r[i]
                };
            } else {
                scratch.buf_out_l[i] = 0.0;
                scratch.buf_out_r[i] = 0.0;
            }
        }
    }

    crossfader.mix = mix.clamp(0.0, 1.0);
    crossfader.remaining = crossfader.remaining.saturating_sub(n_xfade_raw);
    if crossfader.remaining == 0 {
        crossfader.active = false;
        crossfader.mix = final_mix;
    }
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "cold wet-leg fans out to out_*/ctx/stream/crossfader/scratch/smoothers/scalars; scalars stay scalar so ctx and engine-owned borrows keep their domain (R2)"
)]
pub(super) fn process_crossfade_sub_block(
    offset: usize,
    n_samples: usize,
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    output_offset: usize,
    ctx: &mut DspPipelineContext<'_>,
    stream: &mut StreamingResampleBuffer,
    process_mono: bool,
    crossfader: &mut BypassCrossfader,
    scratch: &mut SubBlockScratch<'_>,
    cab: &mut CabinetStage<'_>,
    input_clipped: &mut bool,
    smoother_in: &mut ParamSmoother,
    smoother_out: &mut ParamSmoother,
    smoother_cal_in: &mut ParamSmoother,
    smoother_cal_out: &mut ParamSmoother,
    shared_sample_rate: u32,
    gate_mode: GateMode,
    musical_gate: &mut GateStage,
) -> SubBlockMetrics {
    let dry_n = n_samples.min(scratch.buf_xfade_dry_l.len());
    debug_assert_eq!(
        dry_n, n_samples,
        "dry delay output must cover the full sub-block (n_samples={n_samples})"
    );

    apply_iir_gain_ramp_sub_block(
        smoother_in,
        scratch.buf_host_l,
        scratch.buf_host_r,
        offset,
        n_samples,
        true,
        input_clipped,
        process_mono,
    );

    let (in_peak_l, in_sum_sq_l) =
        compute_peak_and_sum_sq(&scratch.buf_host_l[offset..offset + n_samples]);
    let (in_peak_r, in_sum_sq_r) = if process_mono {
        (in_peak_l, in_sum_sq_l)
    } else {
        compute_peak_and_sum_sq(&scratch.buf_host_r[offset..offset + n_samples])
    };

    let (gate_state, amp_is_1to2, amp_out_ch, saved_process_mono) =
        prepare_amp_stage_with_daw_policy(
            offset,
            n_samples,
            ctx,
            process_mono,
            scratch,
            smoother_cal_in,
            gate_mode,
            musical_gate,
        );

    let (n_out, out_mono) = if gate_state == GateState::Closed {
        if amp_is_1to2 {
            *ctx.process_mono = saved_process_mono;
        }
        let cab_is_stereo_out =
            matches!(*cab.cab_slot, Some(CabSlotDsp::NamModel(ref nam)) if nam.is_stereo_out());
        let tail_mono = process_mono && !amp_is_1to2 && !cab_is_stereo_out;
        let drained = drain_tail_into(
            n_samples,
            ctx,
            process_mono,
            smoother_out,
            smoother_cal_out,
            scratch,
            cab,
            shared_sample_rate,
            &[],
        );
        debug_assert!(drained <= n_samples);
        // `drain_tail_into` guarantees `buf_out_l/r[..n_samples]` is completely
        // populated (drained tail + DC decay or clean zeros); crossfade the full
        // sub-block without exposing stale scratch.
        (n_samples, tail_mono)
    } else {
        let n_o = run_inference_streaming(
            &scratch.buf_host_l[offset..offset + n_samples],
            &scratch.buf_host_r[offset..offset + n_samples],
            &mut scratch.buf_out_l[..n_samples],
            &mut scratch.buf_out_r[..n_samples],
            n_samples,
            ctx,
            stream,
            scratch.buf_os_in_l,
            scratch.buf_os_in_r,
            scratch.buf_os_model_l,
            scratch.buf_os_model_r,
            scratch.buf_xfd_scratch_l,
            scratch.buf_xfd_scratch_r,
        );
        let amp_out_mono = *ctx.process_mono && amp_out_ch <= 1;
        if amp_is_1to2 {
            *ctx.process_mono = saved_process_mono;
        }

        if gate_mode == GateMode::Musical {
            if amp_is_1to2 {
                musical_gate.apply_shared_gain_stereo(
                    &mut scratch.buf_out_l[..n_o],
                    &mut scratch.buf_out_r[..n_o],
                    n_o,
                );
            } else {
                musical_gate.apply_gain(
                    &mut scratch.buf_out_l[..n_o],
                    &mut scratch.buf_out_r[..n_o],
                    n_o,
                    amp_out_mono,
                );
            }
        }

        let cab_out_mono = process_cabinet_stage(
            cab,
            &mut scratch.buf_out_l[..n_o],
            &mut scratch.buf_out_r[..n_o],
            n_o,
            amp_out_mono,
            ctx.rt_status,
        );

        apply_output_stage_calibrated(
            &mut scratch.buf_out_l[..n_o],
            &mut scratch.buf_out_r[..n_o],
            n_o,
            smoother_cal_out,
            ctx.silence_hysteresis,
            ctx.rt_status,
            cab_out_mono,
            ctx.adaptive,
            shared_sample_rate,
        );

        apply_iir_gain_ramp_sub_block(
            smoother_out,
            scratch.buf_out_l,
            scratch.buf_out_r,
            0,
            n_o,
            false,
            &mut false,
            cab_out_mono,
        );

        (n_o, cab_out_mono)
    };

    let final_out_mono = out_mono && process_mono;
    mix_bypass_crossfade(scratch, crossfader, n_out, dry_n, process_mono, out_mono);

    cab.output_limiter.process_block_stereo(
        &mut scratch.buf_out_l[..n_out],
        &mut scratch.buf_out_r[..n_out],
    );

    let (out_peak_l, out_peak_r, out_sum_sq_l, out_sum_sq_r) = copy_output_from_sub_block(
        out_l,
        out_r,
        scratch.buf_out_l,
        scratch.buf_out_r,
        n_out,
        output_offset,
        final_out_mono,
    );

    SubBlockMetrics {
        n_out,
        gate_state,
        in_peak_l,
        in_peak_r,
        in_sum_sq_l,
        in_sum_sq_r,
        out_peak_l,
        out_peak_r,
        out_sum_sq_l,
        out_sum_sq_r,
    }
}
