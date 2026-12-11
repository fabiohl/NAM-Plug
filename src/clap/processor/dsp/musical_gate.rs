// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! CLAP processor adapter for the shared musical noise gate.
//!
//! The gate implementation (quadratic downward expander, `libm`-free
//! `fast_log10`/`fast_pow10`, boxed scratch buffers and `#[cold] prepare`) is
//! the single upstream copy in `neural_amp_modeler_rs::dsp::musical_gate`.
//! This module re-exports it under the historical processor path and adds
//! [`GateStage`], which owns the user gate and the S6 gate-profile gate and
//! crossfades their gains (O1) when the profile is switched.

use core::ops::{Deref, DerefMut};
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;

pub use neural_amp_modeler_rs::dsp::musical_gate::*;

pub const GATE_PROFILE_THRESHOLD_DB: f64 = -80.0;
const GATE_PROFILE_RAMP_SEC: f32 = 0.010;

pub struct GateStage {
    user: MusicalNoiseGate,
    profile: MusicalNoiseGate,
    profile_target: bool,
    blend: f32,
    ramp_step: f32,
    user_l: Box<[f32]>,
    user_r: Box<[f32]>,
    profile_l: Box<[f32]>,
    profile_r: Box<[f32]>,
}

impl GateStage {
    pub fn new(sample_rate: u32, scratch: [Box<[f32]>; 4]) -> Self {
        let sr = sample_rate.max(1);
        let [user_l, user_r, profile_l, profile_r] = scratch;
        Self {
            user: MusicalNoiseGate::new(sr),
            profile: MusicalNoiseGate::new(sr),
            profile_target: false,
            blend: 0.0,
            ramp_step: 1.0 / (GATE_PROFILE_RAMP_SEC * sr as f32),
            user_l,
            user_r,
            profile_l,
            profile_r,
        }
    }

    #[cfg(test)]
    pub(crate) fn profile_target(&self) -> bool {
        self.profile_target
    }

    pub fn set_gate_profile(&mut self, on: bool) {
        if on && !self.profile_target {
            self.profile.set_threshold(GATE_PROFILE_THRESHOLD_DB, true);
        }
        self.profile_target = on;
    }

    pub fn process_trigger(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        n_samples: usize,
        process_mono: bool,
    ) {
        self.user
            .process_trigger(in_l, in_r, n_samples, process_mono);
        self.profile
            .process_trigger(in_l, in_r, n_samples, process_mono);
    }

    pub fn apply_gain(
        &mut self,
        out_l: &mut [f32],
        out_r: &mut [f32],
        n_out: usize,
        process_mono: bool,
    ) {
        if self.is_moving() {
            self.blend_apply(out_l, out_r, n_out, process_mono, false);
        } else if self.profile_target {
            self.profile.apply_gain(out_l, out_r, n_out, process_mono);
        } else {
            self.retire_profile();
            self.user.apply_gain(out_l, out_r, n_out, process_mono);
        }
    }

    pub fn apply_shared_gain_stereo(&mut self, out_l: &mut [f32], out_r: &mut [f32], n_out: usize) {
        if self.is_moving() {
            self.blend_apply(out_l, out_r, n_out, false, true);
        } else if self.profile_target {
            self.profile.apply_shared_gain_stereo(out_l, out_r, n_out);
        } else {
            self.retire_profile();
            self.user.apply_shared_gain_stereo(out_l, out_r, n_out);
        }
    }

    pub fn reset(&mut self) {
        self.user.reset();
        self.profile.reset();
        self.blend = 0.0;
    }

    pub fn is_attenuating(&self, process_mono: bool) -> bool {
        if self.blend > 0.0 {
            self.profile.is_attenuating(process_mono)
        } else {
            self.user.is_attenuating(process_mono)
        }
    }

    fn is_moving(&self) -> bool {
        if self.profile_target {
            self.blend < 1.0
        } else {
            self.blend > 0.0
        }
    }

    fn retire_profile(&mut self) {
        if self.profile.is_enabled() {
            self.profile.set_threshold(GATE_PROFILE_THRESHOLD_DB, false);
        }
    }

    fn blend_apply(
        &mut self,
        out_l: &mut [f32],
        out_r: &mut [f32],
        n_out: usize,
        process_mono: bool,
        shared: bool,
    ) {
        let mut n = n_out.min(MAX_RESAMP_BUF).min(out_l.len());
        let stereo_out = !process_mono || shared;
        if stereo_out {
            n = n.min(out_r.len());
        }
        self.user_l[..n].fill(1.0);
        self.user_r[..n].fill(1.0);
        self.profile_l[..n].fill(1.0);
        self.profile_r[..n].fill(1.0);
        let trigger_mono = process_mono || shared;
        self.user.apply_gain(
            &mut self.user_l[..n],
            &mut self.user_r[..n],
            n,
            trigger_mono,
        );
        self.profile.apply_gain(
            &mut self.profile_l[..n],
            &mut self.profile_r[..n],
            n,
            trigger_mono,
        );

        let target = if self.profile_target { 1.0 } else { 0.0 };
        let mut w = self.blend;
        for i in 0..n {
            w = if w < target {
                (w + self.ramp_step).min(target)
            } else {
                (w - self.ramp_step).max(target)
            };
            let gl = (1.0 - w) * self.user_l[i] + w * self.profile_l[i];
            out_l[i] *= gl;
            if shared {
                out_r[i] *= gl;
            } else if stereo_out {
                let gr = (1.0 - w) * self.user_r[i] + w * self.profile_r[i];
                out_r[i] *= gr;
            }
        }
        self.blend = w;
        if !self.profile_target && w <= 0.0 {
            self.retire_profile();
        }
    }
}

impl Deref for GateStage {
    type Target = MusicalNoiseGate;

    fn deref(&self) -> &Self::Target {
        &self.user
    }
}

impl DerefMut for GateStage {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.user
    }
}

#[cfg(test)]
#[path = "musical_gate_test.rs"]
mod musical_gate_test;
