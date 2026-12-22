// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

impl<'a> NamClapProcessor<'a> {
    #[inline(always)]
    pub(super) fn configure_channel_gate_and_model_flag(&mut self) {
        let is_stereo_config = self
            .shared
            .cold
            .selected_port_config
            .load(Ordering::Relaxed)
            == crate::clap::plugin::CONFIG_ID_STEREO;
        if self
            .shared
            .ui_to_rt
            .host_r_deactivated
            .load(Ordering::Acquire)
        {
            self.process_mono = true;
        }
        self.cached_gate_params.mono_epsilon = if !self.process_mono && is_stereo_config {
            -1.0
        } else {
            1e-4
        };
        self.refresh_gate_config();

        if (self.model_l.is_some() || self.params.bypass)
            && self
                .rt_status
                .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED)
        {
            self.rt_status
                .clear_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn update_rms_alpha_cold(&mut self, n_samples: u32, sample_rate: u32) {
        self.cached_rms_samples = n_samples;
        self.cached_rms_sample_rate = sample_rate;
        self.cached_rms_ewma_alpha = compute_rms_ewma_alpha(n_samples, sample_rate);
    }

    #[inline(always)]
    pub(super) fn update_rms_and_telemetry(
        &mut self,
        metrics: &BlockMetricsAccumulator,
        sample_rate: u32,
    ) {
        let effective_sr = if sample_rate > 0 { sample_rate } else { 48000 };
        let n = metrics.total_samples;
        if n > 0 {
            let n_u32 = n.min(u32::MAX as usize) as u32;
            if self.cached_rms_samples != n_u32 || self.cached_rms_sample_rate != effective_sr {
                self.update_rms_alpha_cold(n_u32, effective_sr);
            }
            let n_f = n as f32;
            // Smooth mean-square power, not amplitude: E[sqrt(X)] <= sqrt(E[X])
            // (Jensen), so smoothing the per-block RMS would bias the meter down
            // as a function of block size. The square root is taken only once,
            // immediately before publishing to the UI atomics.
            let block_in_mean_sq_l = metrics.in_sum_sq_l / n_f;
            let block_in_mean_sq_r = metrics.in_sum_sq_r / n_f;
            let block_out_mean_sq_l = metrics.out_sum_sq_l / n_f;
            let block_out_mean_sq_r = metrics.out_sum_sq_r / n_f;

            let alpha = self.cached_rms_ewma_alpha;
            self.in_mean_sq_ewma_l += alpha * (block_in_mean_sq_l - self.in_mean_sq_ewma_l);
            self.in_mean_sq_ewma_r += alpha * (block_in_mean_sq_r - self.in_mean_sq_ewma_r);
            self.out_mean_sq_ewma_l += alpha * (block_out_mean_sq_l - self.out_mean_sq_ewma_l);
            self.out_mean_sq_ewma_r += alpha * (block_out_mean_sq_r - self.out_mean_sq_ewma_r);
        }

        peaks::store_peaks(self.shared, metrics.out_peak_l, metrics.out_peak_r);
        peaks::store_input_peaks(self.shared, metrics.in_peak_l, metrics.in_peak_r);
        peaks::store_rms(
            self.shared,
            self.in_mean_sq_ewma_l.max(0.0).sqrt(),
            self.in_mean_sq_ewma_r.max(0.0).sqrt(),
            self.out_mean_sq_ewma_l.max(0.0).sqrt(),
            self.out_mean_sq_ewma_r.max(0.0).sqrt(),
        );
    }

    #[inline]
    pub(super) fn report_gate_telemetry(
        &self,
        any_sub_block_ran: bool,
        any_gate_attenuating: bool,
        last_gate_state: GateState,
    ) {
        match self.gate_mode {
            GateMode::Silence => {
                let is_gate_active =
                    !self.params.bypass && any_sub_block_ran && any_gate_attenuating;
                self.shared
                    .rt_to_ui
                    .ui_gate_active
                    .store(is_gate_active, Ordering::Relaxed);

                if any_sub_block_ran {
                    gate_flags::report_gate_flags(&self.rt_status, last_gate_state);
                } else {
                    gate_flags::report_gate_flags(&self.rt_status, GateState::Closed);
                }
            }
            GateMode::Musical => {
                let attenuating =
                    !self.params.bypass && self.musical_gate.is_attenuating(self.process_mono);
                self.shared
                    .rt_to_ui
                    .ui_gate_active
                    .store(attenuating, Ordering::Relaxed);
                gate_flags::report_gate_flags(
                    &self.rt_status,
                    if attenuating {
                        GateState::Closed
                    } else {
                        GateState::Open
                    },
                );
            }
        }
    }
}

#[inline]
fn compute_rms_ewma_alpha(n_samples: u32, sample_rate: u32) -> f32 {
    if n_samples == 0 || sample_rate == 0 {
        return 0.0;
    }
    let n_f = n_samples as f32;
    let sr = sample_rate as f32;
    one_minus_exp_neg(n_f / (sr * 0.300)).clamp(0.0, 1.0)
}

/// Evaluates `1 - exp(-x)` for `x >= 0`.
///
/// For `x <= 0.07` the degree-4 Taylor polynomial `x - x²/2 + x³/6 - x⁴/24` is used:
/// its truncation error is bounded by `x⁵/120 < 1.4e-8`, so the result stays within
/// the meter's precision without a transcendental call. Larger arguments fall back to
/// the exact `exp`, which only runs on the cold path that re-derives the coefficient.
#[inline]
fn one_minus_exp_neg(x: f32) -> f32 {
    if x <= 0.07 {
        x * (1.0 - x * (0.5 - x * (1.0 / 6.0 - x * (1.0 / 24.0))))
    } else {
        1.0 - (-x).exp()
    }
}

#[cfg(test)]
mod tests {
    use super::compute_rms_ewma_alpha;

    #[test]
    fn rms_ewma_alpha_matches_exponential_decay_contract() {
        let a64 = compute_rms_ewma_alpha(64, 48_000);
        let expected_64 = 1.0 - (-64.0f32 / (48_000.0 * 0.300)).exp();
        assert!((a64 - expected_64).abs() <= f32::EPSILON);
        assert!(a64 > 0.0 && a64 < 1.0);

        assert_eq!(compute_rms_ewma_alpha(0, 48_000), 0.0);
        assert_eq!(compute_rms_ewma_alpha(64, 0), 0.0);
    }

    #[test]
    fn rms_ewma_alpha_polynomial_matches_f64_reference_across_block_sizes() {
        let mut max_err = 0.0f64;
        for &sr in &[44_100u32, 48_000, 96_000, 192_000] {
            for n in 1..=4096u32 {
                let reference = 1.0 - (-(n as f64) / (sr as f64 * 0.300)).exp();
                let got = compute_rms_ewma_alpha(n, sr) as f64;
                let err = (got - reference).abs();
                max_err = max_err.max(err);
                assert!(
                    err <= 1e-7,
                    "alpha mismatch at n={n} sr={sr}: got={got} reference={reference}"
                );
            }
        }
        // Measured: max |alpha - f64 reference| = 5.47e-8 over 1..=4096 x {44.1, 48, 96, 192} kHz.
        assert!(max_err <= 1e-7, "max_err={max_err}");
    }
}
