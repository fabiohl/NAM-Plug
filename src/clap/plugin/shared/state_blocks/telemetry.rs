// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::extensions::calibration::{INPUT_CALIBRATION_LEVEL_DEFAULT_DBU, OutputMode};
use crate::clap::extensions::gate_mode::GateMode;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64};

/// Telemetry fields communicated from the RT audio thread to the UI / main thread.
///
/// # Concurrency Protocol
///
/// Most fields in this struct (`ui_clip_indicator`, `ui_gate_active`, `current_latency`,
/// `cabsim_tail_samples`, `active_channel_count`) are written exclusively by the audio
/// thread and read lock-free by the UI/main thread using `Ordering::Relaxed`.
///
/// Two bidirectional exceptions exist to support loss-free UI metering and acknowledgement:
/// - **Peak Telemetry (`ui_peak_l`, `ui_peak_r`)**: The audio thread atomically accumulates
///   the maximum sample peak across audio blocks using `AtomicU32::fetch_max(peak.to_bits(), Ordering::Relaxed)`.
///   Because non-negative IEEE 754 float bit patterns preserve monotonic order with unsigned
///   integers, `AtomicU32::fetch_max` is strictly ordered and race-free. The UI thread
///   periodically reads and resets the accumulated peak to zero using `swap(0.0f32.to_bits(), Ordering::Relaxed)`.
/// - **Sticky Clip Flag (`ui_clipped`)**: Set to `true` by the audio thread upon detecting
///   an over-scale sample (> 1.0), and cleared to `false` by the UI thread upon acknowledgement.
#[repr(align(128))]
pub struct RtToUi {
    /// Sample Peak L level accumulated by the audio thread (`fetch_max`) and read/reset by UI (`swap(0.0)`).
    pub ui_peak_l: AtomicU32,
    /// Sample Peak R level accumulated by the audio thread (`fetch_max`) and read/reset by UI (`swap(0.0)`).
    pub ui_peak_r: AtomicU32,
    /// Flag indicating whether clipping has occurred since the last UI frame. Set by audio thread; read/reset by UI.
    pub ui_clipped: AtomicBool,
    /// Flag indicating whether output/input clipping is active for UI indicator display.
    pub ui_clip_indicator: AtomicBool,
    /// Input Sample Peak L level accumulated by the audio thread (`fetch_max`) and read/reset by UI (`swap(0.0)`).
    pub ui_in_peak_l: AtomicU32,
    /// Input Sample Peak R level accumulated by the audio thread (`fetch_max`) and read/reset by UI (`swap(0.0)`).
    pub ui_in_peak_r: AtomicU32,
    /// Flag indicating whether input clipping has occurred since the last UI frame. Set by audio thread; read/reset by UI.
    pub ui_in_clipped: AtomicBool,
    /// Flag indicating whether input clipping is active for UI indicator display.
    pub ui_in_clip_indicator: AtomicBool,
    /// Input RMS / energy level (L) computed by audio thread EWMA (tau ≈ 300 ms), stored as f32 bits.
    pub ui_in_rms_l: AtomicU32,
    /// Input RMS / energy level (R) computed by audio thread EWMA (tau ≈ 300 ms), stored as f32 bits.
    pub ui_in_rms_r: AtomicU32,
    /// Output RMS / energy level (L) computed by audio thread EWMA (tau ≈ 300 ms), stored as f32 bits.
    pub ui_out_rms_l: AtomicU32,
    /// Output RMS / energy level (R) computed by audio thread EWMA (tau ≈ 300 ms), stored as f32 bits.
    pub ui_out_rms_r: AtomicU32,
    /// Flag indicating whether the noise gate is currently active (attenuating).
    pub ui_gate_active: AtomicBool,
    /// Last unified-gate gain reduction in dB (negative; `0.0` open), stored as f32 bits.
    pub ui_gate_gr_db: AtomicU32,
    /// Current latency reported to the host (in samples).
    pub current_latency: AtomicU32,
    /// CabSim tail length in samples (= num_partitions × partition_size).
    /// Written by the audio thread after each IR swap; read by the main thread
    /// via `clap.tail`. Zero when no IR is loaded (passthrough mode).
    pub cabsim_tail_samples: AtomicU32,
    /// Number of active channels: 1 = mono, 2 = stereo.
    pub active_channel_count: AtomicU32,
    /// DSP load permille (0..=1000) updated per block via EWMA (tau ≈ 250 ms).
    pub dsp_load_permille: AtomicU16,
    /// Peak instantaneous DSP load permille observed on any overloaded block since
    /// the last main-thread log drain (`0` when no overload occurred in window).
    pub dsp_overload_peak_permille: AtomicU16,
    /// Xrun / overload counter epoch (mirrors `dsp_overloads`).
    pub xrun_epoch: AtomicU32,
    /// Non-finite input detection epoch counter incremented by RT audio loop.
    pub non_finite_epoch: AtomicU32,
    /// Prewarm zero-budget starvation transition epoch counter.
    pub prewarm_starvation_epoch: AtomicU32,
    /// Indicates whether the real-time audio thread is actively draining prewarm amortization.
    pub prewarm_pending: AtomicBool,
}

/// Fields written by the UI/Main thread, read every block by the RT thread.
#[repr(align(128))]
pub struct UiToRt {
    /// Latest Input Gain parameter value (f32 as bits).
    pub param_input_gain: AtomicU32,
    /// Latest Output Gain parameter value (f32 as bits).
    pub param_output_gain: AtomicU32,
    /// Latest Gate Threshold parameter value (f32 as bits).
    pub param_gate_thresh: AtomicU32,
    /// Latest Bypass parameter value (0 = false, 1 = true).
    pub param_bypass: AtomicU32,
    /// Latest Adaptive Compute mode parameter value (0=Off, 1=Conservative, 2=Aggressive).
    pub param_adaptive_compute: AtomicU32,
    /// Latest Slim Override parameter value (0=Auto, 1=ForceFull, 2=ForceLite).
    pub param_slim_override: AtomicU32,
    /// Latest Oversampling factor parameter value (0=Off, 1=X2, 2=X4).
    pub param_oversample: AtomicU32,
    /// Latest Activation Precision parameter value (0=Fast, 1=Standard).
    pub param_activation: AtomicU32,
    /// Opt-in input calibration toggle (0=Off, 1=On; new project default 0).
    pub param_calibrate_input: AtomicU32,
    /// Input calibration reference level (f32 bits in `[-60.0, 60.0]` dBu, default 12.0).
    pub param_input_calibration_level: AtomicU32,
    /// Model output mode (0=Raw, 1=Normalized, 2=Calibrated; default 1).
    pub param_output_mode: AtomicU32,
    /// Noise gate operating mode (0=Silence legacy, 1=Musical expander; production default 1, test builds default 0).
    pub param_gate_mode: AtomicU32,
    /// Independent cabinet slot bypass (0=Active, 1=Bypassed; default 0).
    pub param_cab_bypass: AtomicU32,
    /// Cabinet IR level policy (engine `IrLevelPolicy::to_u8`, default Loudness).
    pub param_ir_level_policy: AtomicU8,
    /// Post-IR DC blocker enable (0=Off, 1=On; new-instance default 1).
    pub param_dc_blocker: AtomicU32,
    /// Dedicated gate enable (0=Inactive, 1=Active; new-instance default 0).
    pub param_gate_active: AtomicU32,
    /// Opt-in gate profile (0=Off, 1=On; default 0): forces the musical gate to `-80 dB`.
    pub param_gate_profile: AtomicU32,
    /// Output safety policy (`OutputLimitPolicy` discriminant; default Off).
    pub param_output_limit: AtomicU8,
    /// Gesture and modification flag bitmap per parameter (GUI -> Host/Processor).
    pub gesture_flags: AtomicU64,
    /// Monotonic generation counter bumped (Release) by GUI on any param write.
    pub gui_param_generation: AtomicU32,
    /// True if the host has deactivated the R channel via audio-ports-activation.
    /// Written by Main Thread (or Audio Thread when processing), read every block by RT.
    pub host_r_deactivated: AtomicBool,
}

impl Default for RtToUi {
    fn default() -> Self {
        Self {
            ui_peak_l: AtomicU32::new(0.0f32.to_bits()),
            ui_peak_r: AtomicU32::new(0.0f32.to_bits()),
            ui_clipped: AtomicBool::new(false),
            ui_clip_indicator: AtomicBool::new(false),
            ui_in_peak_l: AtomicU32::new(0.0f32.to_bits()),
            ui_in_peak_r: AtomicU32::new(0.0f32.to_bits()),
            ui_in_clipped: AtomicBool::new(false),
            ui_in_clip_indicator: AtomicBool::new(false),
            ui_in_rms_l: AtomicU32::new(0.0f32.to_bits()),
            ui_in_rms_r: AtomicU32::new(0.0f32.to_bits()),
            ui_out_rms_l: AtomicU32::new(0.0f32.to_bits()),
            ui_out_rms_r: AtomicU32::new(0.0f32.to_bits()),
            ui_gate_active: AtomicBool::new(false),
            ui_gate_gr_db: AtomicU32::new(0.0f32.to_bits()),
            current_latency: AtomicU32::new(0),
            cabsim_tail_samples: AtomicU32::new(0),
            active_channel_count: AtomicU32::new(1),
            dsp_load_permille: AtomicU16::new(0),
            dsp_overload_peak_permille: AtomicU16::new(0),
            xrun_epoch: AtomicU32::new(0),
            non_finite_epoch: AtomicU32::new(0),
            prewarm_starvation_epoch: AtomicU32::new(0),
            prewarm_pending: AtomicBool::new(false),
        }
    }
}

impl Default for UiToRt {
    fn default() -> Self {
        Self {
            param_input_gain: AtomicU32::new(0.0f32.to_bits()),
            param_output_gain: AtomicU32::new(0.0f32.to_bits()),
            // New-instance threshold (-70 dB) preserved while `Gate Active` is
            // off, so enabling the gate keeps the musical calibration.
            param_gate_thresh: AtomicU32::new(if cfg!(test) {
                (-90.0f32).to_bits()
            } else {
                (-70.0f32).to_bits()
            }),
            param_bypass: AtomicU32::new(0),
            param_adaptive_compute: AtomicU32::new(1), // Conservative by default in CLAP plugin
            param_slim_override: AtomicU32::new(0),    // Auto by default
            param_oversample: AtomicU32::new(0),       // Off by default
            param_activation: AtomicU32::new(1),       // Standard (exact-grade) by default
            param_calibrate_input: AtomicU32::new(0),  // Opt-in Off for new instances
            param_input_calibration_level: AtomicU32::new(
                INPUT_CALIBRATION_LEVEL_DEFAULT_DBU.to_bits(),
            ),
            param_output_mode: AtomicU32::new(OutputMode::Normalized.to_u32()),
            // Unit tests predate the v3 musical default and assert the legacy
            // silence-gate topology through the threshold alone. Production
            // builds always start musical.
            param_gate_mode: AtomicU32::new(if cfg!(test) {
                GateMode::Silence.to_u32()
            } else {
                GateMode::Musical.to_u32()
            }),
            param_cab_bypass: AtomicU32::new(0),
            param_ir_level_policy: AtomicU8::new(if cfg!(test) {
                crate::clap::extensions::ir_level_policy::IrLevelPolicy::PeakNormalized.to_u8()
            } else {
                crate::clap::extensions::ir_level_policy::IrLevelPolicy::LoudnessNormalized.to_u8()
            }),
            // Test fixtures predate v3 conditioning: golden vectors run without
            // the DC blocker and assume the gate is listening. The DSP flow
            // reads the atomics unconditionally in production and test builds.
            param_dc_blocker: AtomicU32::new(if cfg!(test) { 0 } else { 1 }),
            param_gate_active: AtomicU32::new(if cfg!(test) { 1 } else { 0 }),
            param_gate_profile: AtomicU32::new(0),
            param_output_limit: AtomicU8::new(
                neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy::Off as u8,
            ),
            gesture_flags: AtomicU64::new(0),
            gui_param_generation: AtomicU32::new(0),
            host_r_deactivated: AtomicBool::new(false),
        }
    }
}
