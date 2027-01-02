// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Telemetry polling, IEC 60268-10 ballistics, echo-loop parameter sync, and
//! adaptive cadence control for [`super::SlintViewModel`].

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::MainWindow;
use super::formatting::{
    StatusBarCache, amp_to_meter_frac, format_cal_dbu_text, format_gain_text, format_gate_text,
    format_oversample_text,
};
use crate::clap::extensions::calibration::{OutputMode, sanitize_calibration_level_dbu};
use crate::clap::gui::GuiHostBridge;
use crate::clap::plugin::GuiSharedState;
use crate::clap::plugin::shared::{UI_NO_INTERACTION, ui_monotonic_ms};

mod status;

/// Ballistics decay multiplier per 60 Hz frame (~20 dB drop in 1.7 s: 0.10^(1/102) ≈ 0.978,
/// normalized to ~0.962 for responsive analog VU needle release).
pub const BALLISTICS_DECAY_RATE: f32 = 0.962;

/// Peak hold duration in 60 Hz frames (120 frames = 2.0 seconds).
pub const PEAK_HOLD_FRAMES: u32 = 120;

/// Full-rate telemetry period (60 Hz) — the rate at which the IEC 60268-10
/// ballistics ([`BALLISTICS_DECAY_RATE`], [`PEAK_HOLD_FRAMES`]) are calibrated.
pub const TELEMETRY_PERIOD_FULL: std::time::Duration = std::time::Duration::from_millis(16);

/// Reduced telemetry period (~30 Hz), used only in the silence state.
pub const TELEMETRY_PERIOD_LOW: std::time::Duration = std::time::Duration::from_millis(33);

/// Minimum time without GUI interaction before the telemetry cadence may drop
/// to [`TELEMETRY_PERIOD_LOW`].
pub const TELEMETRY_LOW_CADENCE_IDLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Unpacks an ARGB `u32` written by `track_info`/`param_indication`.
/// Returns `None` when `alpha == 0` (sentinel for "no host color").
#[inline]
fn unpack_argb(packed: u32) -> Option<slint::Color> {
    let a = ((packed >> 24) & 0xFF) as u8;
    if a == 0 {
        return None;
    }
    let r = ((packed >> 16) & 0xFF) as u8;
    let g = ((packed >> 8) & 0xFF) as u8;
    let b = (packed & 0xFF) as u8;
    Some(slint::Color::from_argb_u8(a, r, g, b))
}

/// Resolves `param_indication` bitflags into `(kind, color)` for `RotaryKnob`:
/// `0` = none, `1` = mapped, `2` = automating, `3` = overriding.
#[inline]
fn resolve_param_indication(bits: u8, packed_color: u32) -> (i32, slint::Color) {
    use crate::clap::extensions::param_indication::{
        INDICATION_AUTOMATING, INDICATION_MAPPED, INDICATION_OVERRIDING,
    };
    if bits & INDICATION_OVERRIDING != 0 {
        (
            3,
            unpack_argb(packed_color)
                .unwrap_or_else(|| slint::Color::from_rgb_u8(0xBF, 0x61, 0x6A)),
        )
    } else if bits & INDICATION_AUTOMATING != 0 {
        (
            2,
            unpack_argb(packed_color)
                .unwrap_or_else(|| slint::Color::from_rgb_u8(0xEB, 0xCB, 0x8B)),
        )
    } else if bits & INDICATION_MAPPED != 0 {
        (
            1,
            unpack_argb(packed_color)
                .unwrap_or_else(|| slint::Color::from_rgb_u8(0x88, 0xC0, 0xD0)),
        )
    } else {
        (0, slint::Color::from_argb_u8(0, 0, 0, 0))
    }
}

/// Silence threshold for the adaptive cadence: peaks below −90 dBFS map to a
/// 0.0 meter fraction.
const SILENCE_PEAK_AMP: f32 = 3.162_277_7e-5; // 10^(−90/20)

/// Returns a bit-level signature of the calibration fields inside model
/// metadata so changes to `input_level_dbu`, `output_level_dbu`, or `loudness`
/// invalidate the readout even when presence flags stay identical.
#[inline]
pub(super) fn cal_meta_signature(
    meta: Option<&crate::clap::plugin::NamModelMetadata>,
) -> (Option<u32>, Option<u32>, Option<u32>) {
    let norm = |v: f32| {
        if v == 0.0 {
            0.0f32.to_bits()
        } else {
            v.to_bits()
        }
    };
    match meta {
        Some(m) => (
            m.input_level_dbu.map(norm),
            m.output_level_dbu.map(norm),
            m.loudness.map(norm),
        ),
        None => (None, None, None),
    }
}

#[inline]
fn update_peak_ballistics(raw: f32, current: &mut f32, hold: &mut f32, timer: &mut u32) {
    let raw = if raw.is_finite() && raw > 0.0 {
        raw
    } else {
        0.0
    };
    if raw > *current {
        *current = raw;
    } else {
        *current = (*current * BALLISTICS_DECAY_RATE).max(raw);
    }
    if raw >= *hold {
        *hold = raw;
        *timer = PEAK_HOLD_FRAMES;
    } else if *timer > 0 {
        *timer -= 1;
    } else {
        *hold = (*hold * BALLISTICS_DECAY_RATE).max(raw);
    }
}

/// Drives the telemetry timer at the current cadence.
pub(super) fn arm_telemetry_timer(
    inner: &Rc<RefCell<SlintViewModelInner>>,
    period: std::time::Duration,
) {
    let weak = Rc::downgrade(inner);
    inner
        .borrow()
        .timer
        .start(slint::TimerMode::Repeated, period, move || {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let desired = inner.borrow_mut().tick_telemetry();
            if let Some(next_period) = desired
                && inner.borrow().telemetry_active
            {
                arm_telemetry_timer(&inner, next_period);
            }
        });
}

/// Suspends/resumes the telemetry timer.
pub(super) fn apply_telemetry_active(inner: &Rc<RefCell<SlintViewModelInner>>, active: bool) {
    let period = {
        let mut guard = inner.borrow_mut();
        guard.telemetry_active = active;
        if !active {
            guard.timer.stop();
            return;
        }
        guard.shared.note_ui_interaction();
        guard.cadence
    };
    arm_telemetry_timer(inner, period);
}

/// Internal mutable state for the Slint view model.
pub(crate) struct SlintViewModelInner {
    pub(super) window: MainWindow,
    pub(super) shared: Arc<GuiSharedState>,
    pub(super) _host: Option<GuiHostBridge>,

    // Parameter caches to prevent feedback loops and redundant UI sets
    pub(super) last_input_gain: f32,
    pub(super) last_output_gain: f32,
    pub(super) last_gate_thresh: f32,
    pub(super) last_gate_mode: u32,
    pub(super) last_gate_enabled: bool,
    pub(super) last_bypass: bool,
    pub(super) last_cab_bypass: bool,
    pub(super) last_oversampling: u32,
    pub(super) last_activation: u32,
    pub(super) last_calibrate_input: bool,
    pub(super) last_input_cal_level: f32,
    pub(super) last_output_mode: u32,
    pub(super) last_cal_flags: (bool, bool, bool),
    pub(super) last_cal_meta_sig: (Option<u32>, Option<u32>, Option<u32>),
    pub(super) cal_readout_dirty: bool,
    pub(super) last_model_name: String,
    pub(super) last_model_arch: String,
    pub(super) last_ir_path: Option<String>,
    pub(super) last_cab_kind: u8,
    pub(super) last_cab_status: String,
    pub(super) last_cab_detail: String,
    pub(super) last_ir_policy: crate::clap::extensions::ir_level_policy::IrLevelPolicy,
    pub(super) last_dsp_load_pct: Option<u32>,
    pub(super) last_seen_xrun_epoch: u32,
    pub(super) xrun_hold_frames: u32,

    // Ballistics state
    pub(super) current_in_peak_l: f32,
    pub(super) current_in_peak_r: f32,
    pub(super) hold_in_peak_l: f32,
    pub(super) hold_in_peak_r: f32,
    pub(super) hold_in_timer_l: u32,
    pub(super) hold_in_timer_r: u32,

    pub(super) current_peak_l: f32,
    pub(super) current_peak_r: f32,
    pub(super) hold_peak_l: f32,
    pub(super) hold_peak_r: f32,
    pub(super) hold_timer_l: u32,
    pub(super) hold_timer_r: u32,

    // Status-bar text cache: formats/publishes only on change.
    pub(super) status_bar: StatusBarCache,

    // Adaptive telemetry timer: suspended while the window is hidden.
    pub(super) timer: slint::Timer,
    pub(super) telemetry_active: bool,
    pub(super) cadence: std::time::Duration,
}

impl SlintViewModelInner {
    /// Polls RT telemetry, updates IEC 60268-10 ballistics, and synchronizes external
    /// parameter/model/IR updates without echo loops.
    pub fn tick_telemetry(&mut self) -> Option<std::time::Duration> {
        let (raw_l, raw_r) = self.update_meters();
        let channels = self.update_indicators();
        self.sync_params_to_ui();
        self.sync_host_visual_cues();
        self.sync_model_and_cab_status();

        // Status Bar Telemetry (cached).
        // `rt_to_ui.current_latency` carries the full effective latency
        // (`stream + oversample + cabsim`), matching CLAP PDC reporting.
        let sr = self.shared.cold.sample_rate.load(Ordering::Relaxed);
        let buf = self.shared.cold.buffer_size.load(Ordering::Relaxed);
        let total_lat = self.shared.rt_to_ui.current_latency.load(Ordering::Relaxed);
        self.status_bar
            .update(sr, buf, total_lat, channels, &self.window);

        self.evaluate_alert_pill();
        self.evaluate_cadence(raw_l, raw_r)
    }

    fn sync_host_visual_cues(&self) {
        let track_packed = self.shared.cold.track_accent_color.load(Ordering::Relaxed);
        if let Some(color) = unpack_argb(track_packed) {
            if !self.window.get_has_track_accent() {
                self.window.set_has_track_accent(true);
            }
            if self.window.get_track_accent_color() != color {
                self.window.set_track_accent_color(color);
            }
        } else if self.window.get_has_track_accent() {
            self.window.set_has_track_accent(false);
        }

        let (in_kind, in_color) =
            self.read_param_indication(crate::clap::extensions::params::PARAM_INPUT_GAIN as usize);
        if self.window.get_input_gain_indication() != in_kind {
            self.window.set_input_gain_indication(in_kind);
        }
        if self.window.get_input_gain_indication_color() != in_color {
            self.window.set_input_gain_indication_color(in_color);
        }

        let (out_kind, out_color) =
            self.read_param_indication(crate::clap::extensions::params::PARAM_OUTPUT_GAIN as usize);
        if self.window.get_output_gain_indication() != out_kind {
            self.window.set_output_gain_indication(out_kind);
        }
        if self.window.get_output_gain_indication_color() != out_color {
            self.window.set_output_gain_indication_color(out_color);
        }

        let (gate_kind, gate_color) =
            self.read_param_indication(crate::clap::extensions::params::PARAM_GATE_THRESH as usize);
        if self.window.get_gate_thresh_indication() != gate_kind {
            self.window.set_gate_thresh_indication(gate_kind);
        }
        if self.window.get_gate_thresh_indication_color() != gate_color {
            self.window.set_gate_thresh_indication_color(gate_color);
        }
    }

    fn read_param_indication(&self, idx: usize) -> (i32, slint::Color) {
        use crate::clap::extensions::param_indication::{
            INDICATION_AUTOMATING, INDICATION_OVERRIDING,
        };
        let bits = self
            .shared
            .cold
            .param_indication
            .get(idx)
            .map(|a| a.load(Ordering::Relaxed))
            .unwrap_or(0);
        let packed_color = if bits & (INDICATION_OVERRIDING | INDICATION_AUTOMATING) != 0 {
            self.shared
                .cold
                .param_indication_color
                .get(idx)
                .map(|a| a.load(Ordering::Relaxed))
                .unwrap_or(0)
        } else {
            self.shared
                .cold
                .param_indication_mapping_color
                .get(idx)
                .map(|a| a.load(Ordering::Relaxed))
                .unwrap_or(0)
        };
        resolve_param_indication(bits, packed_color)
    }

    fn update_meters(&mut self) -> (f32, f32) {
        let raw_in_l = f32::from_bits(
            self.shared
                .rt_to_ui
                .ui_in_peak_l
                .swap(0.0f32.to_bits(), Ordering::Relaxed),
        );
        let raw_in_r = f32::from_bits(
            self.shared
                .rt_to_ui
                .ui_in_peak_r
                .swap(0.0f32.to_bits(), Ordering::Relaxed),
        );
        update_peak_ballistics(
            raw_in_l,
            &mut self.current_in_peak_l,
            &mut self.hold_in_peak_l,
            &mut self.hold_in_timer_l,
        );
        update_peak_ballistics(
            raw_in_r,
            &mut self.current_in_peak_r,
            &mut self.hold_in_peak_r,
            &mut self.hold_in_timer_r,
        );

        let in_rms_l = f32::from_bits(self.shared.rt_to_ui.ui_in_rms_l.load(Ordering::Relaxed));
        let in_rms_r = f32::from_bits(self.shared.rt_to_ui.ui_in_rms_r.load(Ordering::Relaxed));
        let out_rms_l = f32::from_bits(self.shared.rt_to_ui.ui_out_rms_l.load(Ordering::Relaxed));
        let out_rms_r = f32::from_bits(self.shared.rt_to_ui.ui_out_rms_r.load(Ordering::Relaxed));

        self.window
            .set_in_peak_l(amp_to_meter_frac(self.current_in_peak_l));
        self.window
            .set_in_peak_r(amp_to_meter_frac(self.current_in_peak_r));
        self.window
            .set_in_peak_hold_l(amp_to_meter_frac(self.hold_in_peak_l));
        self.window
            .set_in_peak_hold_r(amp_to_meter_frac(self.hold_in_peak_r));
        self.window.set_in_rms_l(amp_to_meter_frac(in_rms_l));
        self.window.set_in_rms_r(amp_to_meter_frac(in_rms_r));

        let raw_l = f32::from_bits(
            self.shared
                .rt_to_ui
                .ui_peak_l
                .swap(0.0f32.to_bits(), Ordering::Relaxed),
        );
        let raw_r = f32::from_bits(
            self.shared
                .rt_to_ui
                .ui_peak_r
                .swap(0.0f32.to_bits(), Ordering::Relaxed),
        );
        update_peak_ballistics(
            raw_l,
            &mut self.current_peak_l,
            &mut self.hold_peak_l,
            &mut self.hold_timer_l,
        );
        update_peak_ballistics(
            raw_r,
            &mut self.current_peak_r,
            &mut self.hold_peak_r,
            &mut self.hold_timer_r,
        );

        self.window
            .set_peak_l(amp_to_meter_frac(self.current_peak_l));
        self.window
            .set_peak_r(amp_to_meter_frac(self.current_peak_r));
        self.window
            .set_peak_hold_l(amp_to_meter_frac(self.hold_peak_l));
        self.window
            .set_peak_hold_r(amp_to_meter_frac(self.hold_peak_r));
        self.window.set_rms_l(amp_to_meter_frac(out_rms_l));
        self.window.set_rms_r(amp_to_meter_frac(out_rms_r));
        (raw_l, raw_r)
    }

    fn update_indicators(&mut self) -> u32 {
        let in_clip = self
            .shared
            .rt_to_ui
            .ui_in_clip_indicator
            .load(Ordering::Relaxed)
            || self.shared.rt_to_ui.ui_in_clipped.load(Ordering::Relaxed);
        if in_clip != self.window.get_in_clip_active() {
            self.window.set_in_clip_active(in_clip);
        }

        let clip = self
            .shared
            .rt_to_ui
            .ui_clip_indicator
            .load(Ordering::Relaxed)
            || self.shared.rt_to_ui.ui_clipped.load(Ordering::Relaxed);
        if clip != self.window.get_clip_active() {
            self.window.set_clip_active(clip);
        }

        let gate = self.shared.rt_to_ui.ui_gate_active.load(Ordering::Relaxed);
        if gate != self.window.get_gate_active() {
            self.window.set_gate_active(gate);
        }

        let channels = self
            .shared
            .rt_to_ui
            .active_channel_count
            .load(Ordering::Relaxed);
        let is_stereo = channels >= 2;
        if is_stereo != self.window.get_is_stereo() {
            self.window.set_is_stereo(is_stereo);
        }

        let permille = self
            .shared
            .rt_to_ui
            .dsp_load_permille
            .load(Ordering::Relaxed);
        let pct = permille as u32 / 10;
        if self.last_dsp_load_pct != Some(pct) {
            self.last_dsp_load_pct = Some(pct);
            self.window.set_dsp_load_text(format!("{pct}% DSP").into());
        }

        let xrun_epoch = self.shared.rt_to_ui.xrun_epoch.load(Ordering::Relaxed);
        if xrun_epoch != self.last_seen_xrun_epoch {
            self.last_seen_xrun_epoch = xrun_epoch;
            self.xrun_hold_frames = PEAK_HOLD_FRAMES;
        }

        let xrun_active = self.xrun_hold_frames > 0;
        if xrun_active {
            self.xrun_hold_frames -= 1;
        }
        if xrun_active != self.window.get_xrun_active() {
            self.window.set_xrun_active(xrun_active);
        }
        channels
    }

    fn sync_params_to_ui(&mut self) {
        let in_gain = f32::from_bits(
            self.shared
                .ui_to_rt
                .param_input_gain
                .load(Ordering::Relaxed),
        );
        if (in_gain - self.window.get_input_gain_db()).abs() > 1e-4 {
            self.last_input_gain = in_gain;
            self.window.set_input_gain_db(in_gain);
            self.window
                .set_input_gain_text(format_gain_text(in_gain).into());
        }

        let out_gain = f32::from_bits(
            self.shared
                .ui_to_rt
                .param_output_gain
                .load(Ordering::Relaxed),
        );
        if (out_gain - self.window.get_output_gain_db()).abs() > 1e-4 {
            self.last_output_gain = out_gain;
            self.window.set_output_gain_db(out_gain);
            self.window
                .set_output_gain_text(format_gain_text(out_gain).into());
        }

        let gate_th = f32::from_bits(
            self.shared
                .ui_to_rt
                .param_gate_thresh
                .load(Ordering::Relaxed),
        );
        if (gate_th - self.window.get_gate_thresh_db()).abs() > 1e-4 {
            self.last_gate_thresh = gate_th;
            self.window.set_gate_thresh_db(gate_th);
            self.window
                .set_gate_thresh_text(format_gate_text(gate_th).into());
        }

        let gate_mode = self.shared.gate_mode().to_u32();
        if gate_mode != self.last_gate_mode || gate_mode as i32 != self.window.get_gate_mode() {
            self.last_gate_mode = gate_mode;
            self.window.set_gate_mode(gate_mode as i32);
        }

        let gate_enabled = self
            .shared
            .ui_to_rt
            .param_gate_active
            .load(Ordering::Relaxed)
            != 0;
        if gate_enabled != self.last_gate_enabled || gate_enabled != self.window.get_gate_enabled()
        {
            self.last_gate_enabled = gate_enabled;
            self.window.set_gate_enabled(gate_enabled);
        }

        let gate_profile = self
            .shared
            .ui_to_rt
            .param_gate_profile
            .load(Ordering::Relaxed)
            != 0;
        if gate_profile != self.window.get_gate_profile() {
            self.window.set_gate_profile(gate_profile);
        }
        super::gate_profile::sync_gate_profile_view(
            &self.window,
            self.shared.gate_mode(),
            gate_profile,
        );

        let bypass = self.shared.ui_to_rt.param_bypass.load(Ordering::Relaxed) != 0;
        if bypass != self.window.get_bypass_active() {
            self.last_bypass = bypass;
            self.window.set_bypass_active(bypass);
        }

        let cab_bypass = self
            .shared
            .ui_to_rt
            .param_cab_bypass
            .load(Ordering::Relaxed)
            != 0;
        if cab_bypass != self.last_cab_bypass || cab_bypass != self.window.get_cab_bypassed() {
            self.last_cab_bypass = cab_bypass;
            self.window.set_cab_bypassed(cab_bypass);
        }

        let os = self
            .shared
            .ui_to_rt
            .param_oversample
            .load(Ordering::Relaxed);
        if os as i32 != self.window.get_oversample_mode() {
            self.last_oversampling = os;
            self.window.set_oversample_mode(os as i32);
            self.window
                .set_oversample_text(format_oversample_text(os).into());
        }

        let act = self
            .shared
            .ui_to_rt
            .param_activation
            .load(Ordering::Relaxed);
        if act as i32 != self.window.get_activation_mode() {
            self.last_activation = act;
            self.window.set_activation_mode(act as i32);
        }

        let cal_in = self
            .shared
            .ui_to_rt
            .param_calibrate_input
            .load(Ordering::Relaxed)
            != 0;
        if cal_in != self.last_calibrate_input || cal_in != self.window.get_calibrate_input() {
            self.last_calibrate_input = cal_in;
            self.window.set_calibrate_input(cal_in);
        }

        let cal_level = sanitize_calibration_level_dbu(f32::from_bits(
            self.shared
                .ui_to_rt
                .param_input_calibration_level
                .load(Ordering::Relaxed),
        ));
        if (cal_level - self.last_input_cal_level).abs() > f32::EPSILON
            || (cal_level - self.window.get_input_calibration_level_dbu()).abs() > f32::EPSILON
        {
            self.last_input_cal_level = cal_level;
            self.window.set_input_calibration_level_dbu(cal_level);
            self.window
                .set_input_calibration_text(format_cal_dbu_text(cal_level).into());
            self.cal_readout_dirty = true;
            self.refresh_calibration_readout(cal_level);
        }

        let out_mode = OutputMode::from_u32(
            self.shared
                .ui_to_rt
                .param_output_mode
                .load(Ordering::Relaxed),
        )
        .to_u32();
        if out_mode != self.last_output_mode || out_mode as i32 != self.window.get_output_mode() {
            self.last_output_mode = out_mode;
            self.window.set_output_mode(out_mode as i32);
        }
    }

    /// Chooses the telemetry cadence for the next interval.
    fn evaluate_cadence(&mut self, raw_l: f32, raw_r: f32) -> Option<std::time::Duration> {
        let last_interaction = self
            .shared
            .cold
            .ui_last_interaction_ms
            .load(Ordering::Relaxed);
        let idle = last_interaction == UI_NO_INTERACTION
            || ui_monotonic_ms().saturating_sub(last_interaction)
                >= TELEMETRY_LOW_CADENCE_IDLE.as_millis() as u64;
        let silent = raw_l < SILENCE_PEAK_AMP
            && raw_r < SILENCE_PEAK_AMP
            && self.current_peak_l < SILENCE_PEAK_AMP
            && self.current_peak_r < SILENCE_PEAK_AMP
            && self.hold_peak_l < SILENCE_PEAK_AMP
            && self.hold_peak_r < SILENCE_PEAK_AMP;
        let target = if idle && silent {
            TELEMETRY_PERIOD_LOW
        } else {
            TELEMETRY_PERIOD_FULL
        };
        if target != self.cadence {
            self.cadence = target;
            return Some(target);
        }
        None
    }
}
