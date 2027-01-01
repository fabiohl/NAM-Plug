// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::super::payloads::{
    ClapParamPayload, NamModelMetadata, PendingModel, PendingModelRequest, RecoveredCommands,
    SlimmableRebuild,
};
use crate::clap::extensions::cabinet::{CabAssetKind, CabUiMeta};
use crate::clap::extensions::calibration::CalibrationConfig;
use crate::clap::extensions::gate_mode::GateMode;
use crate::clap::extensions::params::PARAM_COUNT;
use crate::clap::gui::dialog_state::{DialogSharedState, IrDialogSharedState};
use crate::clap::plugin::retired_box::{RetiredBox, RetiredBoxOverflow};
use crate::clap::processor::DeactivatedDspState;
use neural_amp_modeler_rs::common::spsc::{GcItem, GcOverflowBuffer, RtStatusFlags};
use neural_amp_modeler_rs::models::StaticModel;
use rtrb::{Consumer, Producer};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex};

/// Fields accessed at low frequency by both threads (init, shutdown, rare events).
#[repr(align(128))]
pub struct ColdShared {
    /// Unique instance identifier for multi-instance telemetry and logging isolation.
    pub instance_id: u64,
    /// SPSC channel: Main Thread -> Audio Thread (New parameters/models).
    /// Payloads travel boxed: boxes are created on the main-thread push path
    /// only, so the audio thread pops with zero allocation.
    pub param_tx: Mutex<Option<Producer<Box<ClapParamPayload>>>>,
    /// SPSC channel: Main Thread -> Audio Thread (Consumer).
    pub param_rx: Mutex<Option<Consumer<Box<ClapParamPayload>>>>,
    /// GC channel: Audio Thread -> Main Thread (Obsolete models for disposal).
    pub gc_tx: Mutex<Option<Producer<GcItem>>>,
    /// GC channel: Audio Thread -> Main Thread (Consumer).
    pub gc_rx: Mutex<Option<Consumer<GcItem>>>,
    /// Fallback buffer for GC overflow (overwrite).
    pub gc_overflow: Arc<GcOverflowBuffer>,
    /// Off-RT disposal channel for consumed command/slimmable `Box` envelopes.
    pub(crate) box_gc_tx: Mutex<Option<Producer<RetiredBox>>>,
    /// Main-thread consumer for retired `Box` envelopes.
    pub(crate) box_gc_rx: Mutex<Option<Consumer<RetiredBox>>>,
    /// Atomic overflow table for retired `Box` envelopes if SPSC + parking lot saturate.
    pub(crate) box_overflow: RetiredBoxOverflow,
    /// Atomic status flags (RT->Main telemetry).
    pub rt_status: Arc<RtStatusFlags>,
    /// Aggregated UI alert bits derived from RT status flags by housekeeping.
    pub ui_alert_bits: AtomicU32,
    /// Native sample rate required by the actively loaded model.
    pub model_sample_rate: AtomicU32,
    /// `true` when the loaded model is a True Dual-Mono pair (two independent
    /// mono models).
    ///
    /// The polyphase oversampling bank is a mono-only construct, so a
    /// right-channel bank is only built for a dual-mono pair. A coupled
    /// topology keeps the legacy half-band oversampler (D1).
    pub model_is_dual_mono: AtomicBool,
    /// `true` when the loaded model has a coupled topology — i.e. it is not a
    /// mono `(1,1)` model (the input or the output channel count is `> 1`).
    ///
    /// The polyphase oversampling bank is mono-only, so a coupled model falls
    /// back to `Off` (bypass without rate-shift, D1). The flag is published at
    /// commit time so `activate()` can resolve the applied factor before the
    /// oversampling engines are built.
    pub model_is_coupled: AtomicBool,
    /// Monotonic counter of oversampling rebuild envelopes (main thread).
    ///
    /// Each built envelope carries the counter value as its generation, so the
    /// audio thread can reject a superseded envelope without touching the
    /// installed banks.
    pub os_rebuild_generation: AtomicU64,
    /// Detected host sample rate.
    pub sample_rate: AtomicU32,
    /// Host buffer size.
    pub buffer_size: AtomicU32,
    /// Latency contribution (host-rate samples) of the streaming resample
    /// adapter **currently installed** on the audio thread.
    pub current_stream_latency: AtomicU32,
    /// Latency contribution (host-rate samples) of the active oversampler
    /// (SRI polyphase bank or legacy half-band engine) **currently installed**
    /// on the audio thread.
    pub current_os_latency: AtomicU32,
    /// Effective oversampling factor **currently applied** on the audio thread,
    /// encoded with `OversampleFactor::to_f32() as u32` (`0` = Off, `1` = 2×,
    /// `2` = 4×). May differ from the requested factor when degraded to `Off`
    /// (e.g., `Linear` bypass, coupled topology, or no model).
    pub applied_oversample_factor: AtomicU32,
    /// Latency contribution (host-rate samples) of the cab-sim convolution
    /// adapter **currently installed** on the audio thread (`0` when no IR is loaded).
    pub current_cabsim_latency: AtomicU32,
    /// Dynamic accent color based on DAW track color (packed ARGB).
    pub track_accent_color: AtomicU32,
    /// Parameter indication (mapping, automation, and override) for all parameters.
    /// Bit 0: Mapped, Bit 1: Automating, Bit 2: Override.
    pub param_indication: [AtomicU8; PARAM_COUNT],
    /// Indicated/mapped parameter colors (packed ARGB).
    /// Automation / override color (`INDICATION_AUTOMATING` / `INDICATION_OVERRIDING`).
    pub param_indication_color: [AtomicU32; PARAM_COUNT],
    /// Mapping color (`INDICATION_MAPPED`), stored separately so clearing
    /// automation never erases an active mapping color (and vice versa).
    pub param_indication_mapping_color: [AtomicU32; PARAM_COUNT],
    /// Model load counter (incremented on each successful model load).
    pub model_load_counter: AtomicU32,
    /// Monotonic model-generation allocator (`0` is reserved for "no model installed yet").
    pub model_generation: AtomicU64,
    /// Milliseconds since `ui_monotonic_ms`'s process epoch of the last user
    /// interaction with the GUI, or [`crate::clap::plugin::shared::UI_NO_INTERACTION`] when none has been recorded yet.
    pub ui_last_interaction_ms: AtomicU64,
    /// Loaded model name (path basename). Written by the main thread, read by the UI thread.
    pub ui_model_name: Mutex<String>,
    /// Loaded model metadata for UI display.
    pub ui_model_metadata: Mutex<Option<NamModelMetadata>>,
    /// Pending model load requests to be processed by the Main Thread (bounded FIFO queue).
    pub pending_model_requests: Mutex<std::collections::VecDeque<PendingModelRequest>>,
    /// Whether the model file-picker dialog is currently open.
    pub ui_dialog_open: AtomicBool,
    /// Whether a model load is actually running.
    pub ui_loading: AtomicBool,
    /// Flag signaling that a model loading error occurred.
    pub ui_load_error: AtomicBool,
    /// Detailed error message for the GUI.
    pub ui_load_error_msg: Mutex<String>,
    /// Dynamic model info for diagnostics.
    pub ui_model_info: Mutex<Option<neural_amp_modeler_rs::common::diagnostics::ModelInfo>>,
    /// Dynamic model memory footprint in bytes for diagnostics (0 if no model).
    pub ui_model_memory_bytes: AtomicUsize,
    /// Flag signaling that the model should be cleared (unload model).
    pub ui_clear_model: AtomicBool,
    /// Lifetime fence: true while the plugin exists. Checked by the File Picker thread.
    pub alive_fence: Arc<AtomicBool>,
    /// Backend signal: the user closed the GUI window (WM close button, Alt-F4).
    pub gui_user_closed: AtomicBool,
    /// Render mode as set by the host via `clap.render`: 0 = Realtime, 1 = Offline.
    pub render_mode: AtomicU32,
    /// Current GUI scale factor (f32 bits).
    pub gui_scale_factor: AtomicU32,
    /// Active cab-sim IR file path (for state save/load and GUI display).
    pub ir_path: Mutex<Option<String>>,
    /// SHA-256 hex digest of the active cab-sim IR file.
    pub ir_hash: Mutex<Option<String>>,
    /// Pending IR path to be loaded by the Main Thread. Written by the UI thread.
    pub ui_pending_ir: Mutex<Option<PathBuf>>,
    /// Indicates whether the GUI is in the middle of an asynchronous IR load.
    pub ui_ir_loading: AtomicBool,
    /// Flag signaling that an IR loading error occurred.
    pub ui_ir_load_error: AtomicBool,
    /// Detailed error message for the GUI.
    pub ui_ir_load_error_msg: Mutex<String>,
    /// Flag signaling that the IR should be cleared (bypass cabsim).
    pub ui_clear_ir: AtomicBool,
    /// Raw IR samples stored for adaptive partition rebuild without WAV reload.
    pub ir_raw_samples: Mutex<Option<Vec<f32>>>,
    /// Native sample rate of the stored `ir_raw_samples`.
    pub ir_raw_sample_rate: AtomicU32,
    /// Active cabinet IR level policy (`IrLevelPolicy::to_u8()`).
    pub ir_level_policy: std::sync::atomic::AtomicU8,
    /// Active cabinet slot format (`0` = none, `1` = WAV IR, `2` = NAM, `3` = NAMB).
    pub cab_kind: AtomicU8,
    /// Preserved raw cabinet neural model bytes for reactivation/resampling rebuilds.
    pub cab_nam_raw_bytes: Mutex<Option<(CabAssetKind, Vec<u8>)>>,
    /// Disambiguated cabinet display metadata (format, parent/file label, arch/rate, gear tags).
    pub cab_ui_meta: Mutex<Option<CabUiMeta>>,
    /// In-flight cabinet bypass state update retained when SPSC push saturates.
    pub in_flight_cab_bypass: Mutex<Option<bool>>,
    /// Flag signaling that the IR level policy changed in the UI and the
    /// active `CabSimPair` should be rebuilt from `ir_raw_samples`.
    pub ui_ir_policy_rebuild_pending: AtomicBool,
    /// SPSC channel: Main Thread -> Audio Thread (Slimmable model producer).
    pub slimmable_tx: Mutex<Option<Producer<Box<SlimmableRebuild>>>>,
    /// SPSC channel: Main Thread -> Audio Thread (Slimmable model consumer).
    pub slimmable_rx: Mutex<Option<Consumer<Box<SlimmableRebuild>>>>,
    /// Slimmable rebuild request payload: the monotonic model generation the
    /// audio thread was running when it requested the rebuild.
    pub requested_slimmable_generation: AtomicU64,
    /// Whether the request targets both channels (dual-mono).
    pub requested_slimmable_dual: AtomicBool,
    /// Seqlock counter for the request snapshot.
    pub slimmable_request_seq: AtomicU64,
    /// Monotonic allocator for slimmable request identities (`0` reserved).
    pub slimmable_request_counter: AtomicU64,
    /// Identity of the slimmable request currently owned by the main thread (`0` = none).
    pub slimmable_request_id: AtomicU64,
    /// Newest request identity ever published (`0` = none / cancelled).
    pub latest_slimmable_request_id: AtomicU64,
    /// Telemetry: total slimmable rebuilds discarded by the audio thread for stale generation.
    pub slimmable_stale_discarded_total: AtomicU32,
    /// Packed RT request for off-RT neural cabinet rebuild: `(generation << 1) | (pending_bit)`.
    pub cab_nam_rebuild_req: AtomicU64,
    /// Telemetry counter incremented when RT discards a stale `RebuildCabNam` delivery.
    pub cab_nam_stale_discarded_total: AtomicU64,
    /// Full WaveNet model weights stored for main-thread slimmable rebuild.
    pub full_wavenet_model: Mutex<Option<Box<StaticModel>>>,
    /// Parsed root model data retained for the lifetime of the loaded model.
    ///
    /// The SRI polyphase bank is built from this data, so keeping it alive
    /// lets `activate()` rebuild the bank when the oversampling factor is not
    /// `Off` without re-reading the model file from disk. Cleared to `None`
    /// on unload and replaced (never duplicated) on a successful swap.
    pub model_data:
        Mutex<Option<std::sync::Arc<neural_amp_modeler_rs::loader::nam_json::NamModelData>>>,
    /// Monotonic command sequence counter incremented by the main thread.
    pub cmd_next_seq: AtomicU64,
    /// Last sequence fully drained and processed by the audio thread.
    pub cmd_last_ack: AtomicU64,
    /// Worst-case GC items reserved for un-acked commands in `param_tx`/`cmd_drain`.
    pub cmd_in_flight_gc: AtomicUsize,
    /// Number of `SlimmableRebuild` payloads currently in flight (`slimmable_tx` + deferred).
    pub slimmable_in_flight: AtomicUsize,
    /// Non-model commands recovered from the command ring after failed `activate()`.
    pub recovered_commands: Mutex<RecoveredCommands>,
    /// Generation of the most recent restore transaction applied atomically by RT.
    pub last_applied_generation: AtomicU64,
    /// Highest restore-transaction generation accepted on the main thread
    /// (continuous or restart-staged). Any transaction with a smaller
    /// generation is stale and ignored by both RT and ack publication.
    pub latest_restore_generation: AtomicU64,
    /// Pending restart oversampling request (`PendingRestartOs` encoding).
    pub pending_restart_os_factor: AtomicU32,
    /// Set by every writer of `pending_restart_os_factor` that runs while the
    /// plugin is active. The orchestrator consumes it at the end of the
    /// callback (and `flush_inner` at its end) to issue exactly one
    /// `request_restart()` per callback, even when the factor was published
    /// before the callback began (GUI sync / SPSC drain).
    pub restart_wanted: AtomicBool,
    /// Last tail length in samples reported to the host via `HostTail::changed`.
    pub last_reported_tail_samples: AtomicU32,
    /// In-flight parameter snapshot retained when SPSC push saturates.
    pub in_flight_params: Mutex<Option<neural_amp_modeler_rs::common::params::RtProcessingParams>>,
    /// In-flight calibration snapshot retained when SPSC push saturates.
    pub in_flight_calibration: Mutex<Option<CalibrationConfig>>,
    /// In-flight gate mode update retained when SPSC push saturates.
    pub in_flight_gate_mode: Mutex<Option<GateMode>>,
    /// Model loaded before `activate()` (state restore while `buffer_size == 0`).
    pub pending_model: Mutex<Option<PendingModel>>,
    /// Heavy DSP resources preserved across deactivate/activate cycles.
    pub(crate) deactivated_dsp: Mutex<Option<DeactivatedDspState>>,
    /// Dialog state for model file-dialog (Arc-backed, UAF-safe).
    pub(crate) dialog_state: Option<Arc<DialogSharedState>>,
    /// Dialog state for IR file-dialog (Arc-backed, UAF-safe).
    pub(crate) ir_dialog_state: Option<Arc<IrDialogSharedState>>,
    /// Sink for model dialog thread handle.
    pub(crate) dialog_handle_sink: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Sink for IR dialog thread handle.
    pub(crate) ir_dialog_handle_sink: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Host-log bridge sink for forwarding `log::*` macros to the DAW host.
    pub(crate) host_log_sink:
        Mutex<Option<Arc<neural_amp_modeler_rs::common::diagnostics::logger::HostLogFn>>>,
    /// Synchronization fence for host log sink quiescence during plugin teardown.
    pub(crate) host_log_quiescence: Arc<crate::clap::plugin::quiescence::HostLogQuiescence>,
    /// Synchronization fence for host calls from detachable threads.
    pub host_call_quiescence: Arc<crate::clap::plugin::quiescence::HostCallQuiescence>,
    /// Whether the audio processor is currently active in audio processing.
    pub is_processing: AtomicBool,
    /// Total wakeups of the background model loader worker thread.
    pub loader_worker_wakeups: AtomicU64,
    /// Selected audio ports configuration (0 = Mono, 1 = Stereo).
    pub selected_port_config: AtomicU32,
    /// Whether audio port 0 input is active.
    pub port_input_active: AtomicBool,
    /// Whether audio port 0 output is active.
    pub port_output_active: AtomicBool,
    /// Test-only per-instance hook to inject a panic inside `process()`.
    #[cfg(any(test, feature = "testing"))]
    pub test_panic_injection: AtomicBool,
    /// Test-only per-instance hook to inject a panic inside `reset()`.
    #[cfg(any(test, feature = "testing"))]
    pub test_reset_panic_injection: AtomicBool,
    /// Test-only per-instance hook to inject a panic inside the audio-thread `flush()`.
    #[cfg(any(test, feature = "testing"))]
    pub test_flush_panic_injection: AtomicBool,
}
