// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::cabinet::{apply_dc_blocker, blend_cabinet_crossfade};
use super::*;

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "cold overflow chunker mirrors the process_sub_block signature by construction (iterative splitter)"
)]
pub(super) fn process_sub_block_chunked(
    offset: usize,
    n_samples: usize,
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    output_offset: usize,
    ctx: &mut DspPipelineContext<'_>,
    stream: &mut StreamingResampleBuffer,
    bypass: bool,
    process_mono: bool,
    crossfader: &mut BypassCrossfader,
    dry_delay: &mut DryDelayLine,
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
    let mut total_out = 0;
    let mut last_gate = GateState::Open;
    let mut curr_offset = offset;
    let mut curr_out_offset = output_offset;
    let mut remaining = n_samples;
    let mut in_peak_l = 0.0f32;
    let mut in_peak_r = 0.0f32;
    let mut in_sum_sq_l = 0.0f32;
    let mut in_sum_sq_r = 0.0f32;
    let mut out_peak_l = 0.0f32;
    let mut out_peak_r = 0.0f32;
    let mut out_sum_sq_l = 0.0f32;
    let mut out_sum_sq_r = 0.0f32;

    while remaining > 0 {
        let chunk = remaining.min(neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF);
        let m = process_sub_block(
            curr_offset,
            chunk,
            out_l,
            out_r,
            curr_out_offset,
            ctx,
            stream,
            bypass,
            process_mono,
            crossfader,
            dry_delay,
            scratch,
            cab,
            input_clipped,
            smoother_in,
            smoother_out,
            smoother_cal_in,
            smoother_cal_out,
            shared_sample_rate,
            &[],
            gate_mode,
            musical_gate,
        );
        total_out += m.n_out;
        last_gate = m.gate_state;
        in_peak_l = in_peak_l.max(m.in_peak_l);
        in_peak_r = in_peak_r.max(m.in_peak_r);
        in_sum_sq_l += m.in_sum_sq_l;
        in_sum_sq_r += m.in_sum_sq_r;
        out_peak_l = out_peak_l.max(m.out_peak_l);
        out_peak_r = out_peak_r.max(m.out_peak_r);
        out_sum_sq_l += m.out_sum_sq_l;
        out_sum_sq_r += m.out_sum_sq_r;
        curr_offset += chunk;
        curr_out_offset += m.n_out;
        remaining -= chunk;
    }
    SubBlockMetrics {
        n_out: total_out,
        gate_state: last_gate,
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

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "gate-closed drain kernel fans out to ctx/smoother/scratch/steps with no further grouping available without unsafe"
)]
pub(super) fn drain_tail_into(
    n_samples: usize,
    ctx: &mut DspPipelineContext<'_>,
    process_mono: bool,
    smoother_out: &mut ParamSmoother,
    smoother_cal_out: &mut ParamSmoother,
    scratch: &mut SubBlockScratch<'_>,
    cab: &mut CabinetStage<'_>,
    shared_sample_rate: u32,
    gain_steps: &[GainStep],
) -> usize {
    let SubBlockScratch {
        buf_host_l: _,
        buf_host_r: _,
        buf_out_l,
        buf_out_r,
        buf_os_in_l: _,
        buf_os_in_r: _,
        buf_os_model_l: _,
        buf_os_model_r: _,
        buf_xfade_dry_l: _,
        buf_xfade_dry_r: _,
        buf_xfd_scratch_l: _,
        buf_xfd_scratch_r: _,
    } = scratch;
    let amp_is_stereo_out = ctx
        .active_model_l
        .as_deref()
        .is_some_and(|m| m.num_output_channels() > 1);
    let drain_mono = process_mono && !amp_is_stereo_out;
    let cab_is_stereo_out =
        matches!(*cab.cab_slot, Some(CabSlotDsp::NamModel(ref nam)) if nam.is_stereo_out());
    let tail_out_mono = drain_mono && !cab_is_stereo_out;

    // Early-exit helper state: always leave `buf_out_l/r[..n_samples]` clean
    // (zeroed or DC-blocker-decayed) and advance calibration/output smoothers
    // through the full block so mid-silence gain events are never dropped and
    // callers like `crossfade.rs` can never mix stale scratch.
    let advance_silence_tail = |cab: &mut CabinetStage<'_>,
                                buf_out_l: &mut [f32],
                                buf_out_r: &mut [f32],
                                smoother_cal_out: &mut ParamSmoother,
                                smoother_out: &mut ParamSmoother|
     -> usize {
        buf_out_l[..n_samples].fill(0.0);
        buf_out_r[..n_samples].fill(0.0);
        apply_dc_blocker(cab, buf_out_l, buf_out_r, n_samples, tail_out_mono);
        let has_dc_tail = cab.dc_blocker_enabled
            && (buf_out_l[..n_samples].iter().any(|&s| s != 0.0)
                || (!tail_out_mono && buf_out_r[..n_samples].iter().any(|&s| s != 0.0)));
        advance_smoother_if_active(smoother_cal_out, n_samples);
        apply_gain_ramp_with_steps(
            smoother_out,
            buf_out_l,
            buf_out_r,
            0,
            n_samples,
            gain_steps,
            false,
            false,
            &mut false,
            tail_out_mono,
        );
        if has_dc_tail { n_samples } else { 0 }
    };

    let Some(ref mut slot) = *cab.cab_slot else {
        cab.cab_bypass_xfade.active = false;
        return advance_silence_tail(cab, buf_out_l, buf_out_r, smoother_cal_out, smoother_out);
    };
    cab.cab_dry_delay.process_block(
        &cab.buf_cab_zero_l[..n_samples],
        &cab.buf_cab_zero_r[..n_samples],
        &mut cab.buf_cab_dry_l[..n_samples],
        &mut cab.buf_cab_dry_r[..n_samples],
        n_samples,
        drain_mono,
    );
    if cab.cab_bypass && !cab.cab_bypass_xfade.active {
        *cab.cab_needs_reset = true;
        return advance_silence_tail(cab, buf_out_l, buf_out_r, smoother_cal_out, smoother_out);
    }
    let drain = n_samples.min(slot.remaining_tail_samples(drain_mono));

    if drain > 0 {
        buf_out_l[..drain].fill(0.0);
        if !tail_out_mono {
            buf_out_r[..drain].fill(0.0);
        }
        match slot {
            CabSlotDsp::WavIr(pair) => {
                if !drain_mono {
                    pair.drain_tail_stereo(
                        &mut buf_out_l[..drain],
                        &mut buf_out_r[..drain],
                        Some(ctx.rt_status),
                    );
                } else {
                    pair.l
                        .drain_tail(&mut buf_out_l[..drain], Some(ctx.rt_status));
                }
            }
            CabSlotDsp::NamModel(nam) => {
                let _ = nam.drain_tail(
                    &cab.buf_cab_zero_l[..drain],
                    &cab.buf_cab_zero_r[..drain],
                    &mut buf_out_l[..drain],
                    &mut buf_out_r[..drain],
                    drain,
                    drain_mono,
                );
            }
        }
        if cab.cab_bypass_xfade.active {
            blend_cabinet_crossfade(
                cab.cab_bypass_xfade,
                &cab.buf_cab_dry_l[..drain],
                &cab.buf_cab_dry_r[..drain],
                &mut buf_out_l[..drain],
                &mut buf_out_r[..drain],
                drain,
                tail_out_mono,
            );
            if !cab.cab_bypass_xfade.active && cab.cab_bypass {
                *cab.cab_needs_reset = true;
            }
        }
        if drain < n_samples {
            buf_out_l[drain..n_samples].fill(0.0);
            buf_out_r[drain..n_samples].fill(0.0);
        }
        // Match the open-gate stage order: DC blocker -> calibrated output -> output gain.
        apply_dc_blocker(cab, buf_out_l, buf_out_r, n_samples, tail_out_mono);
        apply_output_stage_calibrated(
            &mut buf_out_l[..drain],
            &mut buf_out_r[..drain],
            drain,
            smoother_cal_out,
            &mut DynamicHysteresis::new(),
            ctx.rt_status,
            tail_out_mono,
            ctx.adaptive,
            shared_sample_rate,
        );
        if drain < n_samples {
            advance_smoother_if_active(smoother_cal_out, n_samples - drain);
        }
        apply_gain_ramp_with_steps(
            smoother_out,
            buf_out_l,
            buf_out_r,
            0,
            n_samples,
            gain_steps,
            false,
            false,
            &mut false,
            tail_out_mono,
        );
        return drain;
    }

    advance_silence_tail(cab, buf_out_l, buf_out_r, smoother_cal_out, smoother_out)
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "gate-closed drain fans out to out_*/ctx/smoother/scratch with no further grouping available without unsafe"
)]
pub(super) fn process_tail_drain(
    n_samples: usize,
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    output_offset: usize,
    ctx: &mut DspPipelineContext<'_>,
    process_mono: bool,
    smoother_out: &mut ParamSmoother,
    smoother_cal_out: &mut ParamSmoother,
    scratch: &mut SubBlockScratch<'_>,
    cab: &mut CabinetStage<'_>,
    shared_sample_rate: u32,
    gain_steps: &[GainStep],
) -> (f32, f32, f32, f32) {
    let amp_is_stereo_out = ctx
        .active_model_l
        .as_deref()
        .is_some_and(|m| m.num_output_channels() > 1);
    let cab_is_stereo_out =
        matches!(*cab.cab_slot, Some(CabSlotDsp::NamModel(ref nam)) if nam.is_stereo_out());
    let tail_out_mono = process_mono && !amp_is_stereo_out && !cab_is_stereo_out;
    let drained = drain_tail_into(
        n_samples,
        ctx,
        process_mono,
        smoother_out,
        smoother_cal_out,
        scratch,
        cab,
        shared_sample_rate,
        gain_steps,
    );

    if drained == 0 {
        return copy_silence_to_output(out_l, out_r, output_offset, n_samples, process_mono);
    }

    let SubBlockScratch {
        buf_host_l: _,
        buf_host_r: _,
        buf_out_l,
        buf_out_r,
        buf_os_in_l: _,
        buf_os_in_r: _,
        buf_os_model_l: _,
        buf_os_model_r: _,
        buf_xfade_dry_l: _,
        buf_xfade_dry_r: _,
        buf_xfd_scratch_l: _,
        buf_xfd_scratch_r: _,
    } = scratch;
    cab.output_limiter
        .process_block_stereo(&mut buf_out_l[..n_samples], &mut buf_out_r[..n_samples]);
    copy_output_from_sub_block(
        out_l,
        out_r,
        buf_out_l,
        buf_out_r,
        n_samples,
        output_offset,
        tail_out_mono,
    )
}
