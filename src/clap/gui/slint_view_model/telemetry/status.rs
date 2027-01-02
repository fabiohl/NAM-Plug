// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Calibration readout, model/cabinet status synchronization, and alert-pill evaluation.

use std::sync::atomic::Ordering;

use super::super::formatting::{extract_cal_flags, format_cal_readout, format_model_arch};
use super::{SlintViewModelInner, cal_meta_signature};
use crate::clap::extensions::cabinet::{CabAssetKind, disambiguated_cab_label};

impl SlintViewModelInner {
    /// Applies the transparent calibration badge (`Model dBu | ADC dBu → Δ dB`)
    /// using an already-acquired metadata reference (no re-entrant locking).
    pub(super) fn apply_calibration_readout(
        &self,
        meta: Option<&crate::clap::plugin::NamModelMetadata>,
        adc_dbu: f32,
    ) {
        let (text, warn) = format_cal_readout(meta, adc_dbu);
        self.window.set_calibration_readout(text.into());
        self.window.set_calibration_readout_warn(warn);
    }

    /// Refreshes the transparent calibration badge (`Model dBu | ADC dBu → Δ dB`).
    /// Leaves `cal_readout_dirty` set when the metadata mutex is contended so the
    /// next telemetry tick retries automatically.
    pub(super) fn refresh_calibration_readout(&mut self, adc_dbu: f32) {
        let Ok(guard) = self.shared.cold.ui_model_metadata.try_lock() else {
            self.cal_readout_dirty = true;
            return;
        };
        let meta = guard.as_ref();
        self.last_cal_flags = extract_cal_flags(meta);
        self.last_cal_meta_sig = cal_meta_signature(meta);
        self.apply_calibration_readout(meta, adc_dbu);
        self.cal_readout_dirty = false;
    }

    pub(super) fn sync_model_and_cab_status(&mut self) {
        let model_loading = self.shared.cold.ui_loading.load(Ordering::Relaxed);
        if model_loading != self.window.get_model_loading() {
            self.window.set_model_loading(model_loading);
        }

        let model_error = self.shared.cold.ui_load_error.load(Ordering::Relaxed);
        if model_error != self.window.get_model_error() {
            self.window.set_model_error(model_error);
            if model_error {
                if let Ok(msg) = self.shared.cold.ui_load_error_msg.try_lock() {
                    self.window.set_model_error_msg(msg.as_str().into());
                }
            } else {
                self.window.set_model_error_msg("".into());
            }
        }

        if let Ok(name_guard) = self.shared.cold.ui_model_name.try_lock() {
            let has_model = !name_guard.is_empty();
            let current_name = if has_model {
                name_guard.as_str()
            } else {
                "No model loaded"
            };
            if self.window.get_has_model() != has_model {
                self.window.set_has_model(has_model);
            }
            if self.last_model_name != current_name {
                self.last_model_name = current_name.to_string();
                self.window.set_model_name(current_name.into());
            }
        }

        if let Ok(meta_guard) = self.shared.cold.ui_model_metadata.try_lock() {
            let current_arch = match meta_guard.as_ref() {
                Some(meta) => format_model_arch(meta),
                None => "No model loaded".to_string(),
            };
            if self.last_model_arch != current_arch {
                self.last_model_arch = current_arch.clone();
                self.window.set_model_arch(current_arch.into());
            }
            let meta = meta_guard.as_ref();
            let cal_flags = extract_cal_flags(meta);
            let meta_sig = cal_meta_signature(meta);
            let flags_changed = self.last_cal_flags != cal_flags;
            if flags_changed || self.last_cal_meta_sig != meta_sig || self.cal_readout_dirty {
                if flags_changed {
                    self.last_cal_flags = cal_flags;
                    self.window.set_has_input_cal_meta(cal_flags.0);
                    self.window.set_has_output_cal_meta(cal_flags.1);
                    self.window.set_has_loudness_meta(cal_flags.2);
                }
                self.last_cal_meta_sig = meta_sig;
                let level = self.window.get_input_calibration_level_dbu();
                self.apply_calibration_readout(meta, level);
                self.cal_readout_dirty = false;
            }
        }

        let ir_loading = self.shared.cold.ui_ir_loading.load(Ordering::Relaxed);
        if ir_loading != self.window.get_ir_loading() {
            self.window.set_ir_loading(ir_loading);
        }

        let ir_error = self.shared.cold.ui_ir_load_error.load(Ordering::Relaxed);
        if ir_error != self.window.get_ir_error() {
            self.window.set_ir_error(ir_error);
            if ir_error {
                if let Ok(msg) = self.shared.cold.ui_ir_load_error_msg.try_lock() {
                    self.window.set_ir_error_msg(msg.as_str().into());
                }
            } else {
                self.window.set_ir_error_msg("".into());
            }
        }

        let cab_kind_raw = self.shared.cold.cab_kind.load(Ordering::Relaxed);
        if cab_kind_raw != self.last_cab_kind {
            self.last_cab_kind = cab_kind_raw;
            if let Some(kind) = CabAssetKind::from_u8(cab_kind_raw) {
                self.window.set_cab_kind_label(kind.badge_label().into());
                self.window.set_cab_is_neural(kind.is_neural());
            } else {
                self.window.set_cab_kind_label("CAB".into());
                self.window.set_cab_is_neural(false);
            }
        }

        if let Ok(meta_guard) = self.shared.cold.cab_ui_meta.try_lock() {
            if let Some(ref meta) = *meta_guard {
                if self.last_ir_path.as_deref() != Some(meta.disambiguated_name.as_str()) {
                    self.last_ir_path = Some(meta.disambiguated_name.clone());
                    self.window
                        .set_ir_name(meta.disambiguated_name.as_str().into());
                }
                if self.last_cab_status != meta.status_summary {
                    self.last_cab_status = meta.status_summary.clone();
                    self.window
                        .set_ir_status(meta.status_summary.as_str().into());
                }
                let detail = meta.gear_summary.as_deref().unwrap_or("");
                if self.last_cab_detail != detail {
                    self.last_cab_detail = detail.to_string();
                    self.window.set_cab_detail(detail.into());
                }
                if !self.window.get_has_ir() {
                    self.window.set_has_ir(true);
                }
            } else if let Ok(ir_guard) = self.shared.cold.ir_path.try_lock() {
                let has_ir = ir_guard.is_some();
                if has_ir != self.window.get_has_ir() {
                    self.window.set_has_ir(has_ir);
                }
                if let Some(ref path_str) = *ir_guard {
                    let label = disambiguated_cab_label(std::path::Path::new(path_str));
                    if self.last_ir_path.as_deref() != Some(label.as_str()) {
                        self.last_ir_path = Some(label.clone());
                        self.window.set_ir_name(label.as_str().into());
                    }
                    if let Some(kind) =
                        CabAssetKind::detect_from_path(std::path::Path::new(path_str))
                        && cab_kind_raw == 0
                    {
                        self.window.set_cab_kind_label(kind.badge_label().into());
                        self.window.set_cab_is_neural(kind.is_neural());
                    }
                } else {
                    if self.last_ir_path.is_some() {
                        self.last_ir_path = None;
                        self.window.set_ir_name("No cabinet loaded".into());
                    }
                    if !self.last_cab_status.is_empty() {
                        self.last_cab_status.clear();
                        self.window.set_ir_status("—".into());
                    }
                    if !self.last_cab_detail.is_empty() {
                        self.last_cab_detail.clear();
                        self.window.set_cab_detail("".into());
                    }
                }
            }
        }
        let ir_policy = crate::clap::extensions::ir_level_policy::IrLevelPolicy::from_u8(
            self.shared.cold.ir_level_policy.load(Ordering::Relaxed),
        );
        if ir_policy != self.last_ir_policy {
            self.last_ir_policy = ir_policy;
            self.window
                .set_ir_policy_label(ir_policy.display_label().into());
        }
    }

    pub(super) fn evaluate_alert_pill(&self) {
        use crate::clap::plugin::shared::{
            UI_ALERT_CABSIM_CONTRACT, UI_ALERT_DEGRADE_MINIMAL, UI_ALERT_DEGRADE_REDUCED,
            UI_ALERT_HOST_CONTRACT, UI_ALERT_NON_FINITE_INPUT, UI_ALERT_POISONED,
            UI_ALERT_RESAMPLER_FAILED,
        };
        use neural_amp_modeler_rs::common::spsc::{
            RT_STATUS_CABSIM_CONTRACT_VIOLATION, RT_STATUS_DEGRADE_MINIMAL,
            RT_STATUS_DEGRADE_REDUCED, RT_STATUS_HOST_CONTRACT_VIOLATION,
            RT_STATUS_NON_FINITE_INPUT_DETECTED, RT_STATUS_PROCESSOR_POISONED,
            RT_STATUS_RESAMPLER_REBUILD_FAILED,
        };

        let rt = &self.shared.cold.rt_status;
        let mut effective_bits = self.shared.cold.ui_alert_bits.load(Ordering::Relaxed);
        let flag_map = [
            (RT_STATUS_PROCESSOR_POISONED, UI_ALERT_POISONED),
            (RT_STATUS_HOST_CONTRACT_VIOLATION, UI_ALERT_HOST_CONTRACT),
            (
                RT_STATUS_RESAMPLER_REBUILD_FAILED,
                UI_ALERT_RESAMPLER_FAILED,
            ),
            (
                RT_STATUS_CABSIM_CONTRACT_VIOLATION,
                UI_ALERT_CABSIM_CONTRACT,
            ),
            (RT_STATUS_DEGRADE_MINIMAL, UI_ALERT_DEGRADE_MINIMAL),
            (RT_STATUS_DEGRADE_REDUCED, UI_ALERT_DEGRADE_REDUCED),
            (
                RT_STATUS_NON_FINITE_INPUT_DETECTED,
                UI_ALERT_NON_FINITE_INPUT,
            ),
        ];
        for (rt_flag, ui_bit) in flag_map {
            if rt.check_flag(rt_flag) {
                effective_bits |= ui_bit;
            }
        }

        const RED: u32 = 0xFF_F7_4E_4E;
        const AMBER: u32 = 0xFF_EB_CB_8B;
        let alerts: [(u32, &'static str, u32); 7] = [
            (UI_ALERT_POISONED, "Plugin parado — reiniciando…", RED),
            (UI_ALERT_HOST_CONTRACT, "Bloco do host acima do limite", RED),
            (
                UI_ALERT_RESAMPLER_FAILED,
                "Falha ao reconstruir resampler",
                RED,
            ),
            (
                UI_ALERT_CABSIM_CONTRACT,
                "Violação de partição do CabSim",
                RED,
            ),
            (
                UI_ALERT_DEGRADE_MINIMAL,
                "Qualidade mínima: CPU alta",
                AMBER,
            ),
            (
                UI_ALERT_DEGRADE_REDUCED,
                "Qualidade reduzida: CPU alta",
                AMBER,
            ),
            (
                UI_ALERT_NON_FINITE_INPUT,
                "Entrada inválida (NaN) — reconvergindo",
                AMBER,
            ),
        ];
        let alert = alerts
            .iter()
            .find(|(bit, _, _)| (effective_bits & *bit) != 0)
            .map(|(_, text, argb)| (*text, slint::Color::from_argb_encoded(*argb)));

        match alert {
            Some((text, color)) => {
                if !self.window.get_alert_active() {
                    self.window.set_alert_active(true);
                }
                self.window.set_alert_text(text.into());
                self.window.set_alert_color(color);
            }
            None => {
                if self.window.get_alert_active() {
                    self.window.set_alert_active(false);
                    self.window.set_alert_text("".into());
                }
            }
        }
    }
}
