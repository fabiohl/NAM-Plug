// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::extensions::calibration::CalibrationConfig;
use crate::clap::extensions::gate_mode::GateMode;
use crate::clap::extensions::params::PARAM_COUNT;
use neural_amp_modeler_rs::common::params::RtProcessingParams;

#[derive(Debug)]
pub(super) struct CoalesceBuffer {
    slots: [Option<f64>; PARAM_COUNT],
    pub(super) dirty_mask: u16,
    pub(super) pending_calibration: Option<CalibrationConfig>,
    pub(super) pending_gate_mode: Option<GateMode>,
    pub(super) pending_cab_bypass: Option<bool>,
}

impl Default for CoalesceBuffer {
    fn default() -> Self {
        Self {
            slots: [None; PARAM_COUNT],
            dirty_mask: 0,
            pending_calibration: None,
            pending_gate_mode: None,
            pending_cab_bypass: None,
        }
    }
}

impl CoalesceBuffer {
    pub(super) fn set(&mut self, param_id: u32, value: f64) {
        let idx = param_id as usize;
        if idx < PARAM_COUNT {
            self.slots[idx] = Some(value);
            self.dirty_mask |= 1u16 << idx;
        }
    }

    pub(super) fn take_snapshot(&mut self) -> Option<RtProcessingParams> {
        if self.dirty_mask == 0 {
            return None;
        }
        let mask = self.dirty_mask;
        self.dirty_mask = 0;

        let mut params = RtProcessingParams::default();

        if mask & (1 << 0) != 0
            && let Some(v) = self.slots[0].take()
        {
            params.input_gain_db = v as f32;
        }
        if mask & (1 << 1) != 0
            && let Some(v) = self.slots[1].take()
        {
            params.output_gain_db = v as f32;
        }
        if mask & (1 << 2) != 0
            && let Some(v) = self.slots[2].take()
        {
            params.gate_threshold_db = v as f32;
        }
        if mask & (1 << 3) != 0
            && let Some(v) = self.slots[3].take()
        {
            params.bypass = v != 0.0;
        }
        if mask & (1 << 4) != 0
            && let Some(v) = self.slots[4].take()
        {
            params.adaptive_compute =
                neural_amp_modeler_rs::common::params::AdaptiveComputeMode::from_f32(v as f32);
        }
        if mask & (1 << 5) != 0
            && let Some(v) = self.slots[5].take()
        {
            params.slim_override =
                neural_amp_modeler_rs::dsp::adaptive::SlimOverride::from_f32(v as f32);
        }
        if mask & (1 << 6) != 0
            && let Some(v) = self.slots[6].take()
        {
            params.oversample =
                neural_amp_modeler_rs::dsp::oversample::OversampleFactor::from_f32(v as f32);
        }
        if mask & (1 << 7) != 0
            && let Some(v) = self.slots[7].take()
        {
            params.activation_precision =
                neural_amp_modeler_rs::common::params::ActivationPrecision::from_f32(v as f32);
        }

        Some(params)
    }

    /// Re-inserts a snapshot taken by [`take_snapshot`](Self::take_snapshot) back
    /// into the coalescing buffer. Used to retain the latest values on SPSC
    /// `Full` instead of silently dropping them.
    pub(super) fn restore_snapshot(&mut self, params: RtProcessingParams) {
        self.set(0, params.input_gain_db as f64);
        self.set(1, params.output_gain_db as f64);
        self.set(2, params.gate_threshold_db as f64);
        self.set(3, if params.bypass { 1.0 } else { 0.0 });
        self.set(4, params.adaptive_compute as u32 as f64);
        self.set(5, params.slim_override as u32 as f64);
        self.set(6, params.oversample as u32 as f64);
        self.set(7, params.activation_precision as u32 as f64);
    }
}
