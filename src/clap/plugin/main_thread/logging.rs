// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! RT-Safe logging via atomic flags — consumes transient events on the main thread.

use super::NamClapMainThread;
use crate::clap::plugin::shared::{
    UI_ALERT_CABSIM_CONTRACT, UI_ALERT_DEGRADE_MINIMAL, UI_ALERT_DEGRADE_REDUCED,
    UI_ALERT_HOST_CONTRACT, UI_ALERT_NON_FINITE_INPUT, UI_ALERT_POISONED,
    UI_ALERT_RESAMPLER_FAILED,
};
use clack_extensions::log::{HostLog, LogSeverity};
use std::ffi::CString;
use std::sync::atomic::Ordering;

pub(crate) fn lossy_cstring(msg: &str) -> CString {
    if !msg.as_bytes().contains(&0) {
        return CString::new(msg).unwrap_or_default();
    }
    let sanitized: String = msg
        .chars()
        .map(|ch| if ch == '\0' { '\u{FFFD}' } else { ch })
        .collect();
    CString::new(sanitized).unwrap_or_default()
}

impl<'a> NamClapMainThread<'a> {
    /// Emits an instance-scoped alert once to `LogBuffer` and the DAW `HostLog`.
    ///
    /// When `NamLogger` is active and has an instance sink registered for this
    /// plugin, `log::*!` inside `scope_instance` forwards to `HostLog`
    /// automatically; calling `HostLog::log` directly as well would duplicate
    /// every message on the host console. Only fall back to direct `HostLog`
    /// dispatch when `NamLogger` forwarding is unavailable.
    fn emit_alert_log(&self, severity: LogSeverity, msg: &str) {
        let level = match severity {
            LogSeverity::Error => log::Level::Error,
            LogSeverity::Warning => log::Level::Warn,
            LogSeverity::Info => log::Level::Info,
            LogSeverity::Debug => log::Level::Debug,
            _ => log::Level::Info,
        };
        let forwarded_by_logger =
            neural_amp_modeler_rs::common::diagnostics::logger::NamLogger::global().is_some()
                && log::log_enabled!(level)
                && self
                    .shared
                    .cold
                    .host_log_sink
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
        match severity {
            LogSeverity::Error => log::error!("{msg}"),
            LogSeverity::Warning => log::warn!("{msg}"),
            LogSeverity::Info => log::info!("{msg}"),
            LogSeverity::Debug => log::debug!("{msg}"),
            _ => log::info!("{msg}"),
        }
        if !forwarded_by_logger && let Some(log) = self.host.get_extension::<HostLog>() {
            let cmsg = lossy_cstring(msg);
            log.log(&self.host.shared(), severity, &cmsg);
        }
    }

    /// Refreshes alert bits and emits host log messages for RT telemetry flags.
    pub(crate) fn emit_pending_logs(&self) {
        self.emit_pending_logs_impl(true);
    }

    /// Emits host log messages right after `housekeeping()` has already refreshed
    /// alert bits, avoiding a redundant `update_alert_bits()` pass per tick.
    pub(crate) fn emit_pending_logs_after_housekeeping(&self) {
        self.emit_pending_logs_impl(false);
    }

    fn emit_pending_logs_impl(&self, refresh_alerts: bool) {
        let _scope = neural_amp_modeler_rs::common::diagnostics::scope_instance(
            self.shared.cold.instance_id,
        );
        if refresh_alerts {
            self.update_alert_bits();
        }
        let status_bits = self
            .shared
            .cold
            .rt_status
            .status_bits
            .load(Ordering::Relaxed);

        // Standardized alert transition logs to host.
        // Emits only on 0 -> 1 transitions to prevent flooding.
        let current_alerts = self.shared.cold.ui_alert_bits.load(Ordering::Acquire);
        let last_alerts = self.last_seen_alert_bits.get();
        let new_alerts = current_alerts & !last_alerts;
        self.last_seen_alert_bits.set(current_alerts);

        const ALERT_LOGS: &[(u32, LogSeverity, &str)] = &[
            (
                UI_ALERT_POISONED,
                LogSeverity::Error,
                "NAM-Plug: Audio processor is poisoned due to a fatal panic in RT callback! DSP halted — restart requested.",
            ),
            (
                UI_ALERT_HOST_CONTRACT,
                LogSeverity::Error,
                "NAM-Plug: Host audio buffer size exceeded negotiated maximum contract limit!",
            ),
            (
                UI_ALERT_RESAMPLER_FAILED,
                LogSeverity::Error,
                "NAM-Plug: Resampler rebuild failed for current host sample rate!",
            ),
            (
                UI_ALERT_CABSIM_CONTRACT,
                LogSeverity::Error,
                "NAM-Plug: Host buffer size violates CabSim partition contract limit!",
            ),
            (
                UI_ALERT_DEGRADE_MINIMAL,
                LogSeverity::Warning,
                "NAM-Plug: DSP degraded to minimal quality mode due to critical CPU pressure.",
            ),
            (
                UI_ALERT_DEGRADE_REDUCED,
                LogSeverity::Warning,
                "NAM-Plug: DSP degraded to reduced quality mode due to high CPU pressure.",
            ),
            (
                UI_ALERT_NON_FINITE_INPUT,
                LogSeverity::Warning,
                "NAM-Plug: Non-finite input samples (NaN/Inf) detected — recovering DSP state.",
            ),
        ];
        for &(bit, severity, msg) in ALERT_LOGS {
            if (new_alerts & bit) != 0 {
                self.emit_alert_log(severity, msg);
            }
        }

        // Emit before RT_STATUS_MODEL_LOAD_FAILED (which uses rising-edge detection).
        const EARLY_RT_FLAG_LOGS: &[(u64, LogSeverity, &str)] = &[
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_HAS_CLIPPED,
                LogSeverity::Warning,
                "NAM-Plug: Output clipping detected! Consider reducing input/output gain, \
                 or checking whether the model carries a large DC offset.",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_GC_OVERFLOW,
                LogSeverity::Error,
                "NAM-Plug: GC channel overflow! Possible memory leak.",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_GC_TIER3,
                LogSeverity::Warning,
                "NAM-Plug: GC cascade reached Tier 3 (overflow buffer). Sustained GC pressure.",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_GC_CORRUPTED,
                LogSeverity::Error,
                "NAM-Plug: GC overflow buffer corrupted! Forced leak to avoid UB.",
            ),
        ];
        for &(flag, severity, msg) in EARLY_RT_FLAG_LOGS {
            if (status_bits & flag) != 0 && self.shared.cold.rt_status.check_and_clear_flag(flag) {
                self.emit_alert_log(severity, msg);
            }
        }

        // Rising-edge detection only: the RT thread keeps this flag set while
        // the failure persists, so consuming it here (check_and_clear) would let
        // a failure flood the log at every host tick.
        let model_load_failed =
            (status_bits & neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED) != 0;
        let was_failed = self.last_seen_model_load_failed.replace(model_load_failed);
        if model_load_failed && !was_failed {
            self.emit_alert_log(
                LogSeverity::Error,
                "NAM-Plug: Critical failure! No active model for processing.",
            );
        }

        const LATE_RT_FLAG_LOGS: &[(u64, LogSeverity, &str)] = &[
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_HEAP_ALLOC,
                LogSeverity::Error,
                "NAM-Plug: Heap allocation detected in audio thread during process()!",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_HUGEPAGE_OK,
                LogSeverity::Info,
                "NAM-Plug: HugeTLB explicit 2 MB pages active — reduced TLB pressure on DSP thread.",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_THP_ACTIVE,
                LogSeverity::Info,
                "NAM-Plug: Transparent Huge Pages (THP) advice active — kernel may promote to 2 MB.",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_SLIMMABLE_SLICE_FAILED,
                LogSeverity::Error,
                "NAM-Plug: WaveNet slimmable slice_channels rebuild failed.",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_SPSC_DRAIN_TRUNCATED,
                LogSeverity::Warning,
                "Event queue saturation: SPSC drain limit (64) or input event budget (4096) exceeded - deferred commands kept, excess input events discarded for this block",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_GUI_EVENT_BACKPRESSURE,
                LogSeverity::Warning,
                "NAM-Plug: GUI event queue backpressure - host output full; gesture events retained for retry",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_STRUCTURAL_DEFERRED,
                LogSeverity::Info,
                "NAM-Plug: Structural command deferred to the next callback (command budget 1/callback) - FIFO order preserved",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_STRUCTURAL_SUPERSEDED,
                LogSeverity::Info,
                "NAM-Plug: Deferred structural command superseded by a newer same-kind command; obsolete resources discarded off-RT (coalescing)",
            ),
            (
                neural_amp_modeler_rs::common::spsc::RT_STATUS_EVENT_TIMING_ANOMALY,
                LogSeverity::Warning,
                "NAM-Plug: Parameter event timing anomaly detected (out-of-order, late, or beyond block limits); clamped defensively with zero event loss",
            ),
        ];
        for &(flag, severity, msg) in LATE_RT_FLAG_LOGS {
            if (status_bits & flag) != 0 && self.shared.cold.rt_status.check_and_clear_flag(flag) {
                self.emit_alert_log(severity, msg);
            }
        }

        // Rate-limited DSP overload/xrun warning — at most 1 warning / 5 s.
        let overloads = self
            .shared
            .cold
            .rt_status
            .dsp_overloads
            .load(Ordering::Relaxed);
        let last_overloads = self.last_seen_overloads.get();
        if overloads > last_overloads {
            let now = std::time::Instant::now();
            let should_log = match self.last_overload_log_instant.get() {
                None => true,
                Some(last) => now.duration_since(last) >= std::time::Duration::from_secs(5),
            };
            if should_log {
                let delta = overloads - last_overloads;
                self.last_seen_overloads.set(overloads);
                self.last_overload_log_instant.set(Some(now));

                let peak_permille = self
                    .shared
                    .rt_to_ui
                    .dsp_overload_peak_permille
                    .swap(0, Ordering::Relaxed);
                let ewma_permille = self
                    .shared
                    .rt_to_ui
                    .dsp_load_permille
                    .load(Ordering::Relaxed);
                let permille = peak_permille.max(ewma_permille);
                let load_pct = (permille as u32 + 5) / 10;

                let msg_str = format!(
                    "NAM-Plug: {delta} blocks exceeded 85% of the callback budget (load {load_pct}%)"
                );
                self.emit_alert_log(LogSeverity::Warning, &msg_str);
            }
        }

        let box_discarded = self.shared.cold.box_overflow.discarded_total();
        let last_box_discarded = self.last_seen_box_discarded.get();
        if box_discarded > last_box_discarded {
            self.last_seen_box_discarded.set(box_discarded);
            let delta = box_discarded - last_box_discarded;
            let msg_str = format!(
                "NAM-Plug: RetiredBoxOverflow rejected {delta} box shell(s) when full (total={box_discarded})."
            );
            self.emit_alert_log(LogSeverity::Error, &msg_str);
        }
    }
}

#[cfg(test)]
#[path = "logging_test.rs"]
mod tests;
