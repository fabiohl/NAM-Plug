// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Processor state (struct definition).

use crate::clap::extensions::cabinet::CabSlotDsp;
use crate::clap::plugin::{CommandConsumer, NamClapShared, SlimmableRebuild};
use crate::clap::processor::dsp::dry_delay::DryDelayLine;
use crate::clap::processor::dsp::orchestrator::ScheduledEventBuf;
use clack_plugin::host::HostAudioProcessorHandle;
use neural_amp_modeler_rs::common::params::{ActivationPrecision, RtProcessingParams};
use neural_amp_modeler_rs::common::spsc::{
    GcItem, GcOverflowBuffer, RtStatusFlags, RtSwapDrain, SwapTunables,
};
use neural_amp_modeler_rs::dsp::adaptive::AdaptiveCompute;
use neural_amp_modeler_rs::dsp::gate::{DynamicHysteresis, GateParams};
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor, SriModelBank};
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::dsp::smoother::ParamSmoother;
use neural_amp_modeler_rs::math::common::AlignedVec;
use neural_amp_modeler_rs::models::StaticModel;
use rtrb::Producer;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Number of samples in the click-free master bypass linear crossfade ramp.
pub const BYPASS_XFADE_SAMPLES: usize = 64;
pub(crate) const BYPASS_XFADE_INV: f32 = 1.0 / BYPASS_XFADE_SAMPLES as f32;

/// Command Budgeting: maximum number of structural (heavy swap) commands
/// applied per audio callback.
///
/// Structural applies (model/resampler swap, cab-sim IR swap, oversample engine
/// rebuild, full state restore) recompute latency, feed the GC cascade and may
/// call host extensions (`HostTail::changed`) — their cost is not bounded by
/// command *count*, so a burst of 64 structural payloads must not all execute
/// in one callback. A single deferred structural command is parked per callback
/// and applied at the start of the next one, preserving FIFO ordering and the
/// atomicity of composite transactions (`RestoreTxn`).
pub(crate) const MAX_STRUCTURAL_COMMANDS_PER_CALLBACK: u32 = 1;

/// Engine drain tuning for the mixed command ring — the canonical
/// structural-swap scheduler's configuration surface for this consumer:
/// a 64-pop coalescing window, `MAX_STRUCTURAL_COMMANDS_PER_CALLBACK`
/// structural applies per callback, and truncation-style telemetry
/// (`backlog_flag` off ⇒ `RT_STATUS_SPSC_DRAIN_TRUNCATED` when the pop cap
/// is hit with a non-empty ring instead of the scalar backlog flag).
pub(crate) const CMD_SWAP_TUNABLES: SwapTunables = SwapTunables {
    pops_per_callback: 64,
    swaps_per_callback: MAX_STRUCTURAL_COMMANDS_PER_CALLBACK as usize,
    backlog_flag: false,
};

/// Engine drain tuning for the dedicated slimmable ring — the canonical
/// structural-swap scheduler's configuration surface for this consumer:
/// an 8-pop coalescing window covering the full queue plus refills (channel
/// capacity 4), `MAX_STRUCTURAL_COMMANDS_PER_CALLBACK` structural applies per
/// callback under the callback-shared budget, and truncation-style telemetry
/// (`backlog_flag` off ⇒ `RT_STATUS_SPSC_DRAIN_TRUNCATED` when the pop cap
/// is hit with a non-empty ring).
pub(crate) const SLIMMABLE_SWAP_TUNABLES: SwapTunables = SwapTunables {
    pops_per_callback: 8,
    swaps_per_callback: MAX_STRUCTURAL_COMMANDS_PER_CALLBACK as usize,
    backlog_flag: false,
};

/// Sample-accurate bypass crossfade state machine.
///
/// When bypass toggles via CLAP host event, a 64-sample linear crossfade
/// blends between the dry (passthrough) and wet (pipeline) signals to
/// prevent click artifacts and phase discontinuities.
///
/// Direction:
/// - `mix = 0` → fully dry (bypass ON)
/// - `mix = 1` → fully wet (bypass OFF = pipeline running)
/// - On un-bypass (OFF→ON or equiv): `step = +INV`, ramp from current to target
/// - On bypass (ON→OFF or equiv): `step = -INV`, ramp from current to target
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BypassCrossfader {
    /// Target bypass state (false = pipeline, true = bypass).
    pub target: bool,
    /// Whether a crossfade is in progress.
    pub active: bool,
    /// Current mix position [0.0 = dry, 1.0 = wet].
    pub mix: f32,
    /// Per-sample step for the mix ramp.
    pub step: f32,
    /// Samples remaining in the crossfade.
    pub remaining: usize,
}

impl BypassCrossfader {
    /// Creates a new crossfader initialized in either the bypassed or active state.
    pub fn new(initial_bypass: bool) -> Self {
        let mix = if initial_bypass { 0.0 } else { 1.0 };
        Self {
            target: initial_bypass,
            active: false,
            mix,
            step: 0.0,
            remaining: 0,
        }
    }

    /// Trigger a crossfade towards the given bypass state.
    /// If already at or transitioning to `target`, does nothing.
    ///
    /// # Design Rationale — Rapid Automation Toggling
    ///
    /// If bypass toggles rapidly (faster than `BYPASS_XFADE_SAMPLES` = 64 samples),
    /// invoking `trigger()` while a crossfade is still active restarts the 64-sample
    /// ramp from the current intermediate `mix` position `[0.0, 1.0]` towards the new
    /// target state (`remaining` is reset to 64 and `step` reverses direction).
    ///
    /// Preserving the current `mix` value ensures continuous signal transitions without
    /// instantaneous level jumps or clicks. However, rapid direction reversals mid-ramp
    /// under extreme automation rates may produce subtle transition dynamics.
    pub fn trigger(&mut self, target: bool) {
        if self.target == target {
            return;
        }
        self.target = target;
        self.active = true;
        self.remaining = BYPASS_XFADE_SAMPLES;
        if target {
            self.step = -BYPASS_XFADE_INV;
        } else {
            self.step = BYPASS_XFADE_INV;
        }
    }
}

/// RT-safe audio processor. Runs on the host's audio thread.
///
/// Holds pre-allocated buffers and mutable inference state.
/// Created in `activate()` and destroyed in `deactivate()`.
///
/// The structural-swap *scheduler* is the engine's generic scheduler (the
/// canonical 3-phase protocol in `neural_amp_modeler_rs::common::spsc::swap`),
/// adopted here through its documented tuning surface
/// ([`CMD_SWAP_TUNABLES`] / [`SLIMMABLE_SWAP_TUNABLES`]: never an averaged
/// or unified configuration). [`cmd_drain`](Self::cmd_drain) owns the
/// command ring ([`CommandConsumer`], the engine `SwapRing` impl) and its
/// deferred slot; [`slimmable_drain`](Self::slimmable_drain) owns the
/// dedicated slimmable ring. The drain's 3-phase resolution is the only
/// writer of both. The cold *handlers* (`apply_structural` /
/// `discard_structural_payload` in `events/command_handler.rs`) stay here: [`GcItem`]
/// decomposition, latency recompute, and command sequence bookkeeping are
/// host-specific. `deactivate()` resolves a payload still parked at
/// teardown via `RtSwapDrain::into_parts` (heap resources dropped on the
/// main thread, never on the audio thread).
pub struct NamClapProcessor<'a> {
    /// Active model for the left channel (None = bypass).
    pub(crate) model_l: Option<Box<StaticModel>>,
    /// Active model for the right channel in dual-mono mode (None = bypass or mono).
    pub(crate) model_r: Option<Box<StaticModel>>,
    /// Permanent empty slot used as `active_model_r` when running in mono port
    /// configuration so the RT path never constructs or drops an `Option<Box<StaticModel>>`.
    pub(crate) scratch_none_model: Option<Box<StaticModel>>,
    /// Monotonic generation of the currently active model identity.
    ///
    /// Set to the generation carried by the model-install payload in
    /// `cold_load_model()` — never read back from the shared atomic, which may
    /// have already advanced past this model. `signal_slimmable_rebuild()`
    /// publishes it into the rebuild request and the slimmable swap handler
    /// compares it against each rebuilt delivery to reject stale results.
    pub(crate) model_generation: u64,
    /// Active cabinet slot (WAV IR convolution pair or 1-in/1-out NAM/NAMB model).
    /// `None` when no cabinet is loaded. Held pre-allocated end-to-end
    /// (main thread -> SPSC -> RT swap -> GC) so installing/swapping/clearing
    /// never allocates or frees on the audio thread.
    pub(crate) cab_slot: Option<CabSlotDsp>,
    /// Independent cabinet bypass state (`PARAM_CAB_BYPASS`).
    pub(crate) cab_bypass: bool,
    /// Set while the cabinet is bypassed (when active state became dirty) or reset
    /// so re-engaging wet resets `WavIr` in place or holds `NamModel` on
    /// delayed dry until the off-RT worker delivers a freshly prewarmed slot.
    pub(crate) cab_needs_reset: bool,
    /// True once `CabSlotDsp::NamModel` has processed at least one wet block
    /// since installation; prevents redundant off-RT rebuilds on untouched slots.
    pub(crate) cab_nam_dirty: bool,
    /// Monotonic cabinet epoch incremented whenever RT requests an off-RT
    /// neural cabinet rebuild or installs/clears a cabinet via `LoadCabIr`.
    pub(crate) cab_nam_generation: u64,
    /// True while RT is waiting for an off-RT `RebuildCabNam` matching
    /// `cab_nam_generation` (prevents duplicate rebuild requests per transition).
    pub(crate) cab_nam_rebuild_in_flight: bool,
    /// Click-free 64-sample crossfade state machine for cabinet bypass.
    pub(crate) cab_bypass_xfade: BypassCrossfader,
    /// Phase-aligns the dry cabinet-bypass signal with `cab_slot.latency_samples()`.
    pub(crate) cab_dry_delay: DryDelayLine,
    /// Non-model commands recovered from a failed activation, replayed once at
    /// the start of the first callback. Moved off `ColdShared` in `activate()`
    /// (main thread), so the audio thread never locks or allocates for it.
    pub(crate) recovered_commands: crate::clap::plugin::shared::RecoveredCommands,
    /// Polyphase sinc resampler (bypass when sample_rate == 48000).
    /// Held in Box for RT-safe disposal without allocation.
    pub(crate) resampler: Box<NamResampler>,
    /// Strict-cardinality streaming resample adapter.
    /// Owns the bounded FIFO pipeline that guarantees exactly `frames_count`
    /// host samples are produced per callback. Built off-RT; swapped on the
    /// audio thread via SPSC with the old box disposed by GC.
    pub(crate) stream: Box<neural_amp_modeler_rs::dsp::resampling::StreamingResampleBuffer>,
    /// Half-band oversampling engine for the left channel.
    pub(crate) os_l: Box<OversampleEngine>,
    /// Half-band oversampling engine for the right channel.
    pub(crate) os_r: Box<OversampleEngine>,
    /// Polyphase oversampling bank for the left channel (`SriModelBank`).
    ///
    /// `None` is the Zero-Touch state: the factor is `Off`, the model is a
    /// `Linear` (intelligent bypass) or the model is a coupled `(1,2)`/`(2,1)`/
    /// `(2,2)` topology that the mono-only bank cannot represent. A coupled
    /// model degrades the *applied* factor to `Off` (bypass without
    /// rate-shift, D1), so the legacy `os_l`/`os_r` half-band engines carry no
    /// oversampling in that case. When a bank is present it owns the left
    /// channel's oversampling entirely.
    pub(crate) sri_l: Option<Box<SriModelBank>>,
    /// Polyphase oversampling bank for the right channel (`SriModelBank`).
    ///
    /// `None` for mono models and for the same fallback reasons as
    /// [`sri_l`](Self::sri_l).
    pub(crate) sri_r: Option<Box<SriModelBank>>,
    /// Generation of the newest polyphase bank pair installed on the audio
    /// thread.
    ///
    /// A delivered pair whose generation is at or below this value is stale
    /// (it belongs to a superseded rebuild) and is discarded without touching
    /// the installed banks.
    pub(crate) applied_sri_generation: u64,
    /// Current parameters on the audio thread (snapshotted from SPSC at each process()).
    pub(crate) params: RtProcessingParams,
    /// Oversampling factor **actually applied** by the active engines
    /// (`os_l`/`os_r`).
    ///
    /// Updated **only** at the instant engines are installed — `activate()`
    /// and `cold_load_os()` (derived from the incoming engine itself). Never
    /// updated eagerly by parameter events: `params.oversample` carries the
    /// user/DAW-requested factor and may diverge from this field while a host
    /// restart is pending. `deactivate()` persists this applied factor into
    /// [`DeactivatedDspState::os_factor`] so a reactivation can verify real
    /// engine compatibility instead of trusting the requested value.
    pub(crate) applied_os_factor: OversampleFactor,

    /// Intermediate buffers pre-allocated in activate() — ZERO alloc in process().
    /// 1. Copy of host input (variable sample_rate)
    pub(crate) buf_host_l: AlignedVec<f32>,
    pub(crate) buf_host_r: AlignedVec<f32>,
    /// 3. Post-resampler output / Final (variable sample_rate)
    pub(crate) buf_out_l: AlignedVec<f32>,
    pub(crate) buf_out_r: AlignedVec<f32>,
    /// 4. Oversampled input buffers (pre-model, at 2×/4× rate).
    pub(crate) buf_os_in_l: AlignedVec<f32>,
    pub(crate) buf_os_in_r: AlignedVec<f32>,
    /// 5. Oversampled model output buffers (post-model, at 2×/4× rate).
    pub(crate) buf_os_model_l: AlignedVec<f32>,
    pub(crate) buf_os_model_r: AlignedVec<f32>,

    /// Hysteresis for absolute silence detection.
    pub(crate) silence_hyst: DynamicHysteresis,
    /// Hysteresis for mono signal detection. Persistent field to avoid
    /// re-initialization on every port_pair iteration.
    pub(crate) mono_hyst: DynamicHysteresis,
    /// Flag indicating whether we are processing in mono (for optimization).
    pub(crate) process_mono: bool,
    /// Pre-allocated event buffer for host CLAP parameter events.
    /// Cleared and refilled each process() cycle — zero alloc on RT thread.
    pub(crate) scheduled_events: ScheduledEventBuf,
    /// Whether the current `scheduled_events` are non-decreasing in time
    /// (the host contract). Set during scheduling; when false the block
    /// carries an out-of-order anomaly and gain fusion is disabled so the
    /// defensive legacy path is used verbatim.
    pub(crate) scheduled_events_sorted: bool,
    /// Bypass crossfade state machine for click-free bypass transitions.
    pub(crate) bypass_xfade: BypassCrossfader,
    /// Pre-allocated circular dry delay line: delays the dry (bypass/crossfade)
    /// signal by exactly the applied wet latency (`cached_effective_latency`)
    /// so dry and wet always represent the same temporal instant, and the
    /// fully-bypassed path keeps the physical latency declared to the host.
    /// Zero allocations on the audio thread.
    pub(crate) dry_delay: DryDelayLine,
    /// Dry input signal storage for bypass crossfade blending.
    /// `dry_delay` writes the latency-compensated dry here each sub-block;
    /// the pipeline modifies `buf_host_l/r` in place, and these preserve the
    /// *delayed* dry signal for the bypass output and the crossfade blend.
    pub(crate) buf_xfade_dry_l: AlignedVec<f32>,
    pub(crate) buf_xfade_dry_r: AlignedVec<f32>,
    /// Pre-allocated scratch buffers for cabinet bypass dry delay & neural cabinet I/O.
    pub(crate) buf_cab_dry_l: AlignedVec<f32>,
    pub(crate) buf_cab_dry_r: AlignedVec<f32>,
    pub(crate) buf_cab_nam_in_l: AlignedVec<f32>,
    pub(crate) buf_cab_nam_in_r: AlignedVec<f32>,
    /// Immutable all-zero source fed to the cabinet engine for its silent /
    /// tail-drain input. Allocated zeroed in `activate()` and never written
    /// afterwards, so `reset()` has nothing to clear.
    pub(crate) buf_cab_zero_l: AlignedVec<f32>,
    pub(crate) buf_cab_zero_r: AlignedVec<f32>,
    /// 6. WaveNet crossfade scratch buffers (motor 0.5.0 `run_inference`):
    ///    second-pass output used when processing is chunked (active
    ///    resampler). Pre-allocated `MAX_RESAMP_BUF` each — zero alloc in
    ///    `process()`.
    pub(crate) buf_xfd_scratch_l: AlignedVec<f32>,
    pub(crate) buf_xfd_scratch_r: AlignedVec<f32>,

    /// Status flags for RT telemetry.
    pub(crate) rt_status: Arc<RtStatusFlags>,
    /// Adaptive compute FSM for soft-degrade under CPU pressure.
    pub(crate) adaptive_compute: AdaptiveCompute,
    /// Reference to shared state (to return channels on deactivate).
    pub(crate) shared: &'a NamClapShared,
    /// Smoothers for input and output gains.
    pub(crate) smoother_in: ParamSmoother,
    /// Smoothers for input and output gains.
    pub(crate) smoother_out: ParamSmoother,
    /// Smoother for model input calibration multiplier (ramped on live changes).
    pub(crate) smoother_cal_in: ParamSmoother,
    /// Smoother for model output calibration multiplier (ramped on live changes).
    pub(crate) smoother_cal_out: ParamSmoother,
    /// Active input calibration and output mode configuration.
    pub(crate) cal_config: crate::clap::extensions::calibration::CalibrationConfig,
    /// Calibration metadata of the currently active model.
    pub(crate) model_cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta,
    /// Model input calibration multiplier target (from input_level_dbu metadata).
    /// Applied as `input_gain_mult` in the DSP pipeline context, separate from
    /// user-configured input gain applied via `smoother_in`.
    pub(crate) model_input_mult_adj: f32,
    /// Model output calibration multiplier target (from loudness metadata).
    /// Applied as `output_gain_mult` in the DSP pipeline context, separate from
    /// user-configured output gain applied via `smoother_out`.
    pub(crate) model_output_mult_adj: f32,
    /// Input mean-square power exponential moving average (tau ≈ 300 ms).
    pub(crate) in_mean_sq_ewma_l: f32,
    pub(crate) in_mean_sq_ewma_r: f32,
    /// Output mean-square power exponential moving average (tau ≈ 300 ms).
    pub(crate) out_mean_sq_ewma_l: f32,
    pub(crate) out_mean_sq_ewma_r: f32,
    /// Parking lot for model/resampler disposal if the GC channel is full.
    /// `parking_lot_dirty` is stored with `Release` before each GC cascade so
    /// the audio-thread drain can skip the 16-slot sweep with a single `Acquire`
    /// load when nothing was ever parked.
    pub(crate) parking_lot: [Option<GcItem>; 16],
    /// Dirty latch for the RT parking lot. Set with `Release` by every
    /// [`GcSink`](neural_amp_modeler_rs::common::spsc::GcSink)-style cascade
    /// before retiring through the parking lot; cleared with `Release` by the
    /// audio thread once the sweep finds the lot empty.
    pub(crate) parking_lot_dirty: AtomicBool,
    /// Parking lot for retired command/slimmable `Box` envelopes when the
    /// off-RT box channel is full.
    pub(crate) box_parking_lot: [Option<crate::clap::plugin::retired_box::RetiredBox>; 16],
    /// Dirty latch avoiding full scans of `box_parking_lot` in steady state.
    pub(crate) box_parking_lot_dirty: AtomicBool,
    /// Engine structural-swap scheduler for the command channel.
    ///
    /// Owns the audio-thread end of the command SPSC ([`CommandConsumer`],
    /// the engine `SwapRing` impl with gapless sequence bookkeeping) and the
    /// single deferred slot of the canonical 3-phase protocol. Shares the
    /// callback [`SwapBudget`](neural_amp_modeler_rs::common::spsc::SwapBudget)
    /// with [`slimmable_drain`](Self::slimmable_drain) (command drains first,
    /// slimmable second — deterministic ordering). When the per-callback
    /// structural budget is exhausted, the drained structural
    /// command parks in the drain's deferred slot (its sequence slot rolled
    /// back so the ack never covers an unapplied command) and the drain
    /// stops — everything still in the ring is causally *after* this
    /// command, so FIFO order is preserved. At the start of the next
    /// callback the parked command resolves first: applied under the budget,
    /// or superseded by a newer same-kind coalescible ring head (command
    /// coalescing), in which case its resources are discarded off-RT through
    /// the GC cascade.
    pub(crate) cmd_drain: RtSwapDrain<CommandConsumer<'a>>,
    /// Engine structural-swap scheduler for the dedicated slimmable ring.
    ///
    /// Owns the audio-thread end of the slimmable SPSC
    /// (`Consumer<Box<SlimmableRebuild>>`, the engine `SwapRing` impl with
    /// no-op sequence hooks — the slimmable channel carries no ack) and the
    /// single deferred slot of the canonical 3-phase protocol. Shares the
    /// callback [`SwapBudget`](neural_amp_modeler_rs::common::spsc::SwapBudget)
    /// with `cmd_drain` (command drains first, slimmable second — deterministic
    /// ordering), so at most `MAX_STRUCTURAL_COMMANDS_PER_CALLBACK` structural
    /// applies land per callback across both drains. A budget-exhausted head
    /// stays queued with FIFO intact; a stale or superseded delivery retires
    /// through the GC cascade without touching the active DSP state.
    pub(crate) slimmable_drain: RtSwapDrain<rtrb::Consumer<Box<SlimmableRebuild>>>,
    /// GC channel: Audio Thread -> Main Thread (Producer).
    pub(crate) gc_tx: Producer<GcItem>,
    /// Fallback buffer for GC overflow (overwrite).
    pub(crate) gc_overflow: Arc<GcOverflowBuffer>,
    /// SPSC producer returning inert `Box` shells to the main thread for off-RT drop.
    pub(crate) box_gc_tx: Producer<crate::clap::plugin::retired_box::RetiredBox>,
    /// Modulation offsets (CLAP Parameter Modulation).
    pub(crate) mod_input_gain: f32,
    /// Modulation offsets (CLAP Parameter Modulation).
    pub(crate) mod_output_gain: f32,
    /// Modulation offsets (CLAP Parameter Modulation).
    pub(crate) mod_gate_thresh: f32,
    /// Pre-computed thresholds (linear²) — invalidated only when
    /// gate_threshold_db or mod_gate_thresh changes.
    /// SHARED ALGORITHM: Any change to the cache/invalidation logic
    /// here must be mirrored in src/standalone/pw_host.rs (threshold_open_sq
    /// and threshold_close_sq), and vice-versa. Both pre-calculate thresholds in
    /// linear² via LUT to avoid lookups on the RT hotpath.
    pub(crate) cached_threshold_open_sq: f32,
    pub(crate) cached_threshold_close_sq: f32,
    pub(crate) cached_gate_params: GateParams,
    pub(crate) gate_dirty: bool,
    /// Selected noise gate operating mode (`Silence` legacy vs `Musical` expander).
    pub(crate) gate_mode: crate::clap::extensions::gate_mode::GateMode,
    /// Reference-compatible downward expander state & pre-allocated scratch buffers.
    pub(crate) musical_gate: crate::clap::processor::dsp::musical_gate::GateStage,
    /// Post-IR DC blocker (`f64` TDF-II, 5 Hz).
    pub(crate) dc_blocker: neural_amp_modeler_rs::dsp::dc_blocker::DcBlocker,
    /// Whether the DC blocker is inserted in the chain.
    pub(crate) dc_blocker_enabled: bool,
    /// Whether the noise gate is allowed to attenuate (dedicated `Gate Active`).
    pub(crate) gate_active_enabled: bool,
    pub(crate) gate_profile_enabled: bool,
    /// Transparent output safety limiter (`Off`/`Clamp`/`SoftClip`).
    pub(crate) output_limiter: neural_amp_modeler_rs::dsp::limiter::OutputLimiter,
    /// One-shot RT-thread setup latch for the current audio thread.
    ///
    /// Set by `start_processing()` (the CLAP audio-thread callback) after the
    /// confirmed scheduling telemetry, activation TLS priming and DAZ/FTZ
    /// application ran for this thread; invalidated by `stop_processing()` and
    /// re-armed by `reset()` so a host that migrates the audio thread re-runs
    /// the setup on the new thread. `process()` keeps a cheap flag re-check as
    /// a defensive fallback for hosts that skip `start_processing()`.
    /// True once `apply_rt_thread_setup()` has run on the current audio thread.
    pub(crate) rt_thread_setup_done: bool,
    /// Tracks whether this processor instance currently holds one count in the
    /// thread-local `RT_THREAD_DEPTH` guard so overlapping `start_processing`/
    /// `stop_processing` calls across instances on the same thread keep the
    /// engine's realtime panic-hook flag accurate.
    pub(crate) rt_depth_held: bool,
    /// Monotonic generation counter for GUI param synchronization.
    /// Guard: only load atomics from UiToRt when generation differs.
    pub(crate) last_seen_generation: u32,
    /// Host audio buffer size, used for RT-safety contract validation.
    pub(crate) max_frames_count: usize,
    /// Minimum frames count from host audio config, captured in activate().
    pub(crate) min_frames_count: usize,
    /// Host audio sample rate, captured in activate() for RT-budget scaling.
    pub(crate) sample_rate: f64,
    /// Integer host sample rate installed for this activation (clamped to `[4000, MAX_DSP_SAMPLE_RATE]`).
    pub(crate) installed_host_rate: u32,
    /// Sample rate of the model currently installed on the audio thread (never read from `ColdShared`).
    pub(crate) installed_model_rate: u32,
    /// One-shot latch set when `PARAM_IR_LEVEL_POLICY` changes inside `process()`/`flush()`,
    /// consumed at block boundary to notify the host via `request_callback()`.
    pub(crate) ir_policy_rebuild_wanted: bool,
    /// Set when the host rate exceeds `MAX_DSP_SAMPLE_RATE`: the DSP is built at the
    /// clamped rate, so every block is routed through the latency-compensated dry
    /// path instead of running the engine against a mismatched stream.
    pub(crate) rate_passthrough: bool,
    /// Last seen render mode for transition detection (0 = Realtime, 1 = Offline).
    pub(crate) last_render_mode: u32,
    /// Immutable snapshot of activation precision captured when entering
    /// Offline mode. Restored when returning to Realtime.
    /// Initialized to the same value as `params.activation_precision`
    /// during activate().
    pub(crate) realtime_activation: ActivationPrecision,
    /// Effective latency (resampler + oversample + cab-sim) in host-rate
    /// samples, cached on the audio thread. Recomputed only in the cold
    /// handlers that swap latency-affecting resources (model/resampler,
    /// cab-sim IR, oversample engines) — `process_events` reads this cache
    /// instead of recomputing on every block.
    pub(crate) cached_effective_latency: u32,
    /// Host audio processor handle. Used for `host.request_restart()` when
    /// structural latency changes are pending.
    pub(crate) host: HostAudioProcessorHandle<'a>,
    /// Host `tail` extension resolved at activation (`None` when the host does not
    /// implement it). Cached so the RT path never performs an extension lookup.
    pub(crate) host_tail: Option<clack_extensions::tail::HostTail>,
    /// Processor failure containment latch.
    /// Latched to true when a panic occurs during audio processing or reset.
    /// In the poisoned state, process() silences audio and returns immediately with O(1) determinism,
    /// avoiding repeated panics, allocations, and log floods. Reset to false upon activate().
    pub(crate) poisoned: bool,
    /// Two-phase reset latch: set by the phase-zero `reset()` after
    /// `NamModel::prewarm_reset` clears the model to the freshly-built
    /// condition without its stabilization feed, and cleared when the model
    /// reports convergence through the per-callback amortization window, when
    /// a new model is installed, and on `activate()`. While armed, every
    /// callback drains a fixed zeroed-sample budget and holds the block on
    /// the latency-compensated dry path (bypass-leg semantics) so the
    /// non-converged model never reaches the wet pipeline.
    ///
    /// Deliberately a `bool`, not a counter: the engine owns the exact
    /// per-family accounting (`prewarm_step` returns the remainder,
    /// `prewarm_complete` reports convergence — LSTM `usize`, WaveNet/ConvNet
    /// one-shot `bool`, A2/Linear RF `usize`, Cascade/Container
    /// max-of-pendings), so a plugin-side counter would duplicate units that
    /// only the engine can interpret. A callback-window microstate: never
    /// persisted in `DeactivatedDspState` (a re-activated model completes any
    /// outstanding pass eagerly in `activate()`, off the audio thread).
    pub(crate) prewarm_pending: bool,
    /// Measured per-sample inference cost of the installed model in
    /// nanoseconds, produced off-RT by the engine's
    /// [`measure_cost_ns_per_sample`](neural_amp_modeler_rs::models::NamModel::measure_cost_ns_per_sample).
    ///
    /// Seeds the adaptive prewarm budget (`None` = use the per-family table).
    /// Refined in place every amortization callback by an EWMA of the real
    /// `prewarm_step` elapsed time. A plain scalar: written and
    /// read on the audio thread with no allocation or lock.
    pub(crate) prewarm_cost_ns_per_sample: Option<f32>,
    /// Frozen-table latch: when set (debug builds, where the measured cost is not
    /// release-representative) the adaptive prewarm policy ignores the measured
    /// cost (and the EWMA) and falls back to the frozen per-family table.
    pub(crate) prewarm_static: bool,
    /// Consecutive audio callbacks where the prewarm budget was zero.
    ///
    /// Incremented when `prewarm_pending` is true but `compute_prewarm_step` returns 0
    /// (e.g. callback duration too small to fit even 1 sample without breaking deadline).
    /// Reset to 0 when `step > 0`, on `reset()`, or upon model convergence.
    /// When reaching [`PREWARM_ZERO_BUDGET_STARVATION_LIMIT`](crate::clap::processor::prewarm_policy::PREWARM_ZERO_BUDGET_STARVATION_LIMIT),
    /// latches [`RT_STATUS_HOST_CONTRACT_VIOLATION`](neural_amp_modeler_rs::common::spsc::RT_STATUS_HOST_CONTRACT_VIOLATION)
    /// and resets poisoned EWMA cost to recover liveness.
    pub(crate) prewarm_zero_budget_count: u32,
    /// EWMA smoothed DSP load permille (0.0 ..= 1000.0, tau ≈ 250 ms).
    pub(crate) dsp_load_ewma: f32,
    /// Cached block frame count for hot-path budget reciprocal scaling.
    pub(crate) cached_n_samples: u32,
    /// Cached sample rate for hot-path budget reciprocal scaling.
    pub(crate) cached_sample_rate: u32,
    /// Pre-calculated inverse budget in permille per nanosecond (1000.0 / budget_ns).
    pub(crate) cached_inv_budget_permille: f32,
    /// Pre-calculated discrete EWMA smoothing coefficient (1.0 - exp(-dt / 0.250)).
    pub(crate) cached_ewma_alpha: f32,
    /// Cached block sample count for RMS EWMA smoothing coefficient lookup.
    pub(crate) cached_rms_samples: u32,
    /// Cached effective sample rate for RMS EWMA smoothing coefficient lookup.
    pub(crate) cached_rms_sample_rate: u32,
    /// Pre-calculated discrete RMS EWMA smoothing coefficient (1.0 - exp(-dt / 0.300)).
    pub(crate) cached_rms_ewma_alpha: f32,
    /// Pre-calculated 85% overload budget threshold in nanoseconds.
    pub(crate) cached_threshold_ns: u64,
    /// Pre-calculated block budget in microseconds for adaptive compute.
    pub(crate) cached_budget_us: u64,
}

#[cfg(test)]
#[path = "state_test.rs"]
mod tests;
