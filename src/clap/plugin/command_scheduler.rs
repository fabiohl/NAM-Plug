// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Thread-safe command channel with acknowledgment and coalescing.
//!
//! # Architecture
//!
//! The `CommandScheduler` provides a lossless, ordered channel between the
//! Main Thread and the Audio Thread, solving three critical coordination challenges:
//!
//! 1. **Coalescing** — rapid parameter automation bursts are merged so the
//!    SPSC never saturates. 10 000 host events reduce to ≤ 9 internal pushes
//!    (one per parameter, only the latest value survives).
//! 2. **Acknowledgment** — every command batch receives a monotonic sequence
//!    number. The audio thread atomically reports the last fully-drained
//!    batch, giving the main thread non-blocking confirmation of delivery.
//! 3. **Ordering** — non-coalescable commands (model load, IR swap,
//!    oversampling engine hot-swap) flush any pending coalesced parameters
//!    *before* being enqueued, preserving the total causal order.
//!
//! # Boxed transport and the engine `SwapRing` surface
//!
//! The ring carries `Box<ClapParamPayload>`: boxes are created only on the
//! main-thread push path (allocation is legal there), while the audio thread
//! receives payloads already boxed — zero allocation when popping. This is
//! the element shape the engine's structural-swap scheduler expects, so
//! [`CommandConsumer`] implements
//! [`SwapRing`] directly and
//! can be owned by an `RtSwapDrain` without any adapter ring: the drain
//! operates on the single source of truth for commands, and the sequence
//! bookkeeping stays in one place.

use super::retired_box::RetiredBoxOverflow;
use super::shared::ClapParamPayload;
use crate::clap::plugin::lock::lock_cold;
use neural_amp_modeler_rs::common::params::RtProcessingParams;
use neural_amp_modeler_rs::common::spsc::{GcOverflowBuffer, SwapRing, check_gc_backpressure};
use rtrb::{Consumer, Producer};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[inline]
pub(crate) fn ack_processed(last_ack: &AtomicU64, processed_seq: u64) {
    last_ack.fetch_max(processed_seq, Ordering::AcqRel);
}

/// Default capacity for the command SPSC ring buffer.
/// 256 was chosen to safely handle parameter automation bursts
/// while keeping memory footprint minimal (~8 KiB for pointers).
pub const CMD_QUEUE_CAPACITY: usize = 256;

use crate::clap::extensions::calibration::CalibrationConfig;
use crate::clap::extensions::gate_mode::GateMode;
use crate::clap::extensions::params::PARAM_COUNT;

/// Error returned when the SPSC ring buffer or GC retirement pipeline is
/// saturated and the command cannot be enqueued. The caller should retain the
/// payload and retry on a subsequent housekeeping tick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PushError {
    /// The destination SPSC ring buffer has no free slots.
    Full,
    /// The GC or retired-box discard pipeline is saturated; rejected off-RT
    /// before entering the audio thread (zero pointer loss).
    GcSaturated,
}

#[derive(Debug)]
struct CoalesceBuffer {
    slots: [Option<f64>; PARAM_COUNT],
    dirty_mask: u16,
    pending_calibration: Option<CalibrationConfig>,
    pending_gate_mode: Option<GateMode>,
    pending_cab_bypass: Option<bool>,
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
    fn set(&mut self, param_id: u32, value: f64) {
        let idx = param_id as usize;
        if idx < PARAM_COUNT {
            self.slots[idx] = Some(value);
            self.dirty_mask |= 1u16 << idx;
        }
    }

    fn take_snapshot(&mut self) -> Option<RtProcessingParams> {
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
    fn restore_snapshot(&mut self, params: RtProcessingParams) {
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

/// Main-thread side of the command scheduler.
///
/// Wraps an SPSC producer with coalescing logic, GC/retired-box backpressure,
/// and acknowledgment tracking. Owned exclusively by [`NamClapMainThread`](super::main_thread::NamClapMainThread).
pub struct CommandProducer<'a> {
    tx: Producer<Box<ClapParamPayload>>,
    next_seq: &'a AtomicU64,
    last_ack: &'a AtomicU64,
    coalescing: CoalesceBuffer,
    gc_overflow: Option<&'a GcOverflowBuffer>,
    box_overflow: Option<&'a RetiredBoxOverflow>,
    cmd_in_flight_gc: Option<&'a AtomicUsize>,
    slimmable_in_flight: Option<&'a AtomicUsize>,
    in_flight_gc: VecDeque<(u64, u16)>,
    in_flight_gc_sum: usize,
    in_flight_box_cmds: VecDeque<u64>,
    /// Sequence of the most recent un-acked `LoadCabIr { pair: None }` when no
    /// subsequent command installs a new cabinet slot. Any consecutive
    /// `LoadCabIr { pair: None }` behind it can retire at most `0` additional
    /// items because only one active cabinet slot exists on RT.
    last_cab_clear_seq: Option<u64>,
}

/// Audio-thread side of the command scheduler.
///
/// Wraps an SPSC consumer. Drains commands in `process_events()` and
/// updates the atomic acknowledgment counter so the main thread can
/// confirm delivery. The ring carries boxed payloads so the consumer can
/// implement the engine [`SwapRing`] surface with zero allocation on the
/// audio thread.
pub struct CommandConsumer<'a> {
    rx: Consumer<Box<ClapParamPayload>>,
    last_ack: &'a AtomicU64,
    /// Monotonic sequence number of the last command popped from the ring.
    ///
    /// The SPSC is FIFO and the producer assigns one sequence number per
    /// pushed item (no gaps), so the `k`-th popped command carries sequence
    /// `base + k`. This field tracks the exact sequence of the most recently
    /// popped command, enabling strict `ack_processed` semantics.
    processed_seq: u64,
}

/// Channel endpoints extracted from [`CommandScheduler`] during
/// plugin initialisation.
pub struct CommandSchedulerChannels {
    /// Producer (main-thread → audio-thread).
    pub cmd_tx: Producer<Box<ClapParamPayload>>,
    /// Consumer (audio-thread side).
    pub cmd_rx: Consumer<Box<ClapParamPayload>>,
}

/// Shared portion of the command scheduler stored in [`ColdShared`](super::shared::ColdShared).
///
/// Holds the SPSC channel ends (behind `Mutex<Option<>>` to satisfy
/// the `PluginShared` extraction protocol) and two atomic u64 for
/// sequence-number-based acknowledgment.
pub struct CommandScheduler {
    /// Lock-protected SPSC producer (main-thread side).
    pub cmd_tx: Mutex<Option<Producer<Box<ClapParamPayload>>>>,
    /// Lock-protected SPSC consumer (audio-thread side).
    pub cmd_rx: Mutex<Option<Consumer<Box<ClapParamPayload>>>>,
    /// Monotonic sequence counter incremented by the main thread.
    pub cmd_next_seq: AtomicU64,
    /// Last sequence fully drained by the audio thread (ack).
    pub cmd_last_ack: AtomicU64,
}

impl CommandScheduler {
    /// Creates a new command scheduler with a ring buffer of
    /// [`CMD_QUEUE_CAPACITY`] slots.
    pub fn new() -> Self {
        Self::with_capacity(CMD_QUEUE_CAPACITY)
    }

    /// Creates a new command scheduler with a ring buffer of `capacity` slots.
    ///
    /// Used by tests to exercise saturation/atomicity guarantees at minimal
    /// ring sizes.
    pub fn with_capacity(capacity: usize) -> Self {
        let (tx, rx) = rtrb::RingBuffer::new(capacity);
        Self {
            cmd_tx: Mutex::new(Some(tx)),
            cmd_rx: Mutex::new(Some(rx)),
            cmd_next_seq: AtomicU64::new(0),
            cmd_last_ack: AtomicU64::new(0),
        }
    }

    /// Extracts the SPSC channel ends for exclusive ownership by the
    /// main thread and audio thread respectively. Returns `None` if
    /// already extracted.
    pub fn extract_producer_consumer(&self) -> Option<CommandSchedulerChannels> {
        let tx = lock_cold(&self.cmd_tx, "cmd_tx_extract").take()?;
        let rx = lock_cold(&self.cmd_rx, "cmd_rx_extract").take()?;
        Some(CommandSchedulerChannels {
            cmd_tx: tx,
            cmd_rx: rx,
        })
    }

    /// Returns previously extracted channel ends to the cold storage
    /// (used during deactivate / rollback).
    pub fn restore_channels(
        &self,
        tx: Producer<Box<ClapParamPayload>>,
        rx: Consumer<Box<ClapParamPayload>>,
    ) {
        *lock_cold(&self.cmd_tx, "cmd_tx_restore") = Some(tx);
        *lock_cold(&self.cmd_rx, "cmd_rx_restore") = Some(rx);
    }
}

impl Default for CommandScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> CommandProducer<'a> {
    /// Creates a new producer wrapping the given SPSC endpoint and
    /// ack atomics without external GC backpressure tracking.
    pub fn new(
        tx: Producer<Box<ClapParamPayload>>,
        next_seq: &'a AtomicU64,
        last_ack: &'a AtomicU64,
    ) -> Self {
        Self {
            tx,
            next_seq,
            last_ack,
            coalescing: CoalesceBuffer::default(),
            gc_overflow: None,
            box_overflow: None,
            cmd_in_flight_gc: None,
            slimmable_in_flight: None,
            in_flight_gc: VecDeque::new(),
            in_flight_gc_sum: 0,
            in_flight_box_cmds: VecDeque::new(),
            last_cab_clear_seq: None,
        }
    }

    /// Creates a new producer with GC and retired-box backpressure checks
    /// against `gc_overflow`, `box_overflow`, and shared cross-ring counters.
    pub(crate) fn with_backpressure(
        tx: Producer<Box<ClapParamPayload>>,
        next_seq: &'a AtomicU64,
        last_ack: &'a AtomicU64,
        gc_overflow: &'a GcOverflowBuffer,
        box_overflow: &'a RetiredBoxOverflow,
        cmd_in_flight_gc: &'a AtomicUsize,
        slimmable_in_flight: &'a AtomicUsize,
    ) -> Self {
        Self {
            tx,
            next_seq,
            last_ack,
            coalescing: CoalesceBuffer::default(),
            gc_overflow: Some(gc_overflow),
            box_overflow: Some(box_overflow),
            cmd_in_flight_gc: Some(cmd_in_flight_gc),
            slimmable_in_flight: Some(slimmable_in_flight),
            in_flight_gc: VecDeque::new(),
            in_flight_gc_sum: 0,
            in_flight_box_cmds: VecDeque::new(),
            last_cab_clear_seq: None,
        }
    }

    /// Returns `(minimum_gc_headroom, queued_payload_gc_cost)`:
    /// - `minimum_gc_headroom` is the worst-case GC slots retired when this
    ///   command replaces active RT state (up to `3` for `CabNamSlot`:
    ///   `model_l`, `model_r`, `stream`).
    /// - `queued_payload_gc_cost` is the worst-case GC slots reserved in flight
    ///   until the audio thread resolves and retires the command (including
    ///   the first un-acked `LoadCabIr { pair: None }`, which retires the active
    ///   cab slot; consecutive redundant clears behind it retire `0`).
    fn payload_gc_costs(&self, cmd: &ClapParamPayload) -> (usize, usize) {
        match cmd {
            ClapParamPayload::Params(_)
            | ClapParamPayload::Calibration(_)
            | ClapParamPayload::GateMode(_)
            | ClapParamPayload::CabBypass(_) => (0, 0),
            #[cfg(test)]
            ClapParamPayload::TestDrop(_) => (0, 0),
            ClapParamPayload::LoadModel { .. } => (4, 4),
            ClapParamPayload::LoadCabIr { pair: None } => {
                if self.last_cab_clear_seq.is_some() {
                    (0, 0)
                } else {
                    (3, 3)
                }
            }
            ClapParamPayload::LoadCabIr { pair: Some(_) }
            | ClapParamPayload::RebuildCabNam { .. } => (3, 3),
            ClapParamPayload::SetOversample { .. } => (2, 2),
            ClapParamPayload::RestoreTxn(txn) => {
                let cost = (if txn.model.is_some() { 4 } else { 0 })
                    + (if txn.ir.is_some() { 3 } else { 0 });
                (cost, cost)
            }
        }
    }

    fn prune_acked(&mut self) {
        let acked = self.last_ack.load(Ordering::Acquire);
        if self.last_cab_clear_seq.is_some_and(|seq| seq <= acked) {
            self.last_cab_clear_seq = None;
        }
        let mut changed = false;
        while let Some(&(seq, cost)) = self.in_flight_gc.front() {
            if seq <= acked {
                self.in_flight_gc.pop_front();
                self.in_flight_gc_sum = self.in_flight_gc_sum.saturating_sub(cost as usize);
                changed = true;
            } else {
                break;
            }
        }
        if changed && let Some(counter) = self.cmd_in_flight_gc {
            counter.store(self.in_flight_gc_sum, Ordering::Release);
        }
        while let Some(&seq) = self.in_flight_box_cmds.front() {
            if seq <= acked {
                self.in_flight_box_cmds.pop_front();
            } else {
                break;
            }
        }
    }

    fn check_box_headroom(&self, extra_boxes: usize) -> Result<(), PushError> {
        if self.tx.slots() == 0 {
            return Err(PushError::Full);
        }
        if let Some(box_ov) = self.box_overflow {
            let needed = extra_boxes.saturating_add(self.in_flight_box_cmds.len());
            if box_ov.cmd_free_slots() < needed {
                return Err(PushError::GcSaturated);
            }
        }
        Ok(())
    }

    fn check_gc_headroom(&self, min_headroom: usize) -> Result<(), PushError> {
        if min_headroom > 0
            && let Some(gc_ov) = self.gc_overflow
        {
            let slim_gc = self
                .slimmable_in_flight
                .map_or(0, |a| a.load(Ordering::Acquire).saturating_mul(2));
            let needed = min_headroom
                .saturating_add(self.in_flight_gc_sum)
                .saturating_add(slim_gc);
            if check_gc_backpressure(gc_ov, needed).is_err() {
                return Err(PushError::GcSaturated);
            }
        }
        Ok(())
    }

    fn record_pushed(&mut self, seq: u64, gc_cost: usize) {
        if self.gc_overflow.is_some() && gc_cost > 0 {
            self.in_flight_gc.push_back((seq, gc_cost as u16));
            self.in_flight_gc_sum = self.in_flight_gc_sum.saturating_add(gc_cost);
            if let Some(counter) = self.cmd_in_flight_gc {
                counter.store(self.in_flight_gc_sum, Ordering::Release);
            }
        }
        if self.box_overflow.is_some() {
            self.in_flight_box_cmds.push_back(seq);
        }
    }

    /// Queues a parameter snapshot for delivery to the audio thread.
    ///
    /// Coalescing: if parameters have already been pushed since the
    /// last drain, the new snapshot overwrites the previous one
    /// (only the latest value per parameter is retained). No SPSC
    /// push occurs until [`force_flush`](Self::force_flush) or
    /// [`push_command`](Self::push_command) is called.
    ///
    /// Returns `true` if this is a new batch (not coalesced into an
    /// existing pending batch). Callers should call `force_flush()`
    /// after a batch of `push_params` to actually deliver the data.
    pub fn push_params(&mut self, params: RtProcessingParams) -> bool {
        let had_pending = self.coalescing.dirty_mask != 0;

        self.coalescing.set(0, params.input_gain_db as f64);
        self.coalescing.set(1, params.output_gain_db as f64);
        self.coalescing.set(2, params.gate_threshold_db as f64);
        self.coalescing
            .set(3, if params.bypass { 1.0 } else { 0.0 });
        self.coalescing
            .set(4, params.adaptive_compute as u32 as f64);
        self.coalescing.set(5, params.slim_override as u32 as f64);
        self.coalescing.set(6, params.oversample as u32 as f64);
        self.coalescing
            .set(7, params.activation_precision as u32 as f64);

        !had_pending
    }

    /// Queues a coalesced amp calibration configuration for delivery to RT.
    pub fn push_calibration(&mut self, cfg: CalibrationConfig) -> bool {
        let had_pending = self.coalescing.pending_calibration.is_some();
        self.coalescing.pending_calibration = Some(cfg.sanitized());
        !had_pending
    }

    /// Queues a coalesced noise gate mode update for delivery to RT.
    pub fn push_gate_mode(&mut self, mode: GateMode) -> bool {
        let had_pending = self.coalescing.pending_gate_mode.is_some();
        self.coalescing.pending_gate_mode = Some(mode);
        !had_pending
    }

    /// Queues a coalesced cabinet bypass update for delivery to RT.
    pub fn push_cab_bypass(&mut self, bypass: bool) -> bool {
        let had_pending = self.coalescing.pending_cab_bypass.is_some();
        self.coalescing.pending_cab_bypass = Some(bypass);
        !had_pending
    }

    /// Queues a non-coalescable command (model load, IR swap,
    /// oversampling engine hot-swap).
    ///
    /// Any pending coalesced parameters are flushed **before** the
    /// command is enqueued, preserving causal ordering.
    ///
    /// Returns the monotonic sequence number assigned to the command
    /// batch. On saturation the command is dropped (see
    /// [`try_push_command`](Self::try_push_command) for the fail-closed
    /// variant that returns the command back to the caller).
    pub fn push_command(&mut self, cmd: ClapParamPayload) -> Result<u64, PushError> {
        self.try_push_command(cmd).map_err(|err| err.0)
    }

    /// Queues a non-coalescable command, returning the command back to the
    /// caller on `Full` so it can be retained for retry (fail-closed).
    ///
    /// Any pending coalesced parameters are flushed first, preserving causal
    /// ordering. Sequence numbers are only consumed **after** a successful
    /// push, guaranteeing the FIFO item↔sequence mapping has no gaps.
    ///
    /// The error pair is boxed so the happy-path `Result` fits in 16 bytes
    /// without bloating stack frames or triggering `result_large_err`.
    pub fn try_push_command(
        &mut self,
        cmd: ClapParamPayload,
    ) -> Result<u64, Box<(PushError, ClapParamPayload)>> {
        self.prune_acked();
        let (min_gc_headroom, queued_gc_cost) = self.payload_gc_costs(&cmd);
        let cab_clear_transition = match &cmd {
            ClapParamPayload::LoadCabIr { pair: None } => Some(true),
            ClapParamPayload::LoadCabIr { pair: Some(_) }
            | ClapParamPayload::RebuildCabNam { .. } => Some(false),
            ClapParamPayload::RestoreTxn(txn) if txn.ir.is_some() => Some(false),
            _ => None,
        };
        if let Err(e) = self.check_gc_headroom(min_gc_headroom) {
            return Err(Box::new((e, cmd)));
        }
        if let Err(e) = self.check_box_headroom(1) {
            return Err(Box::new((e, cmd)));
        }
        if let Err(e) = self.force_flush() {
            return Err(Box::new((e, cmd)));
        }
        // Re-check box headroom after `force_flush` may have pushed scalar envelopes.
        if let Err(e) = self.check_box_headroom(1) {
            return Err(Box::new((e, cmd)));
        }
        // The box is created here on the main thread (allocation is legal
        // off-RT); the audio thread pops it already boxed — zero allocation
        // on the callback path.
        match self.tx.push(Box::new(cmd)) {
            Ok(()) => {
                let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                if let Some(is_clear) = cab_clear_transition {
                    if is_clear {
                        if self.last_cab_clear_seq.is_none() {
                            self.last_cab_clear_seq = Some(seq);
                        }
                    } else {
                        self.last_cab_clear_seq = None;
                    }
                }
                self.record_pushed(seq, queued_gc_cost);
                Ok(seq)
            }
            Err(rtrb::PushError::Full(value)) => Err(Box::new((PushError::Full, *value))),
        }
    }

    /// Immediately pushes any pending coalesced parameters to the
    /// SPSC channel. No-op if the coalescing buffer is empty.
    ///
    /// Returns `Ok(seq)` with the assigned sequence number if a push
    /// occurred, or `Ok(0)` if the buffer was empty. The sequence number
    /// is consumed only after a successful push so the FIFO mapping
    /// stays gapless.
    ///
    /// On `Full` (or `GcSaturated`) the snapshot is **retained** in the coalescing
    /// buffer so a subsequent `force_flush` retry delivers it —
    /// the caller must surface the `Err` and schedule a retry (e.g. via
    /// `host.request_callback()`), never discard it with `let _ =`.
    pub fn force_flush(&mut self) -> Result<u64, PushError> {
        self.prune_acked();
        let mut last_seq = 0u64;
        if let Some(snapshot) = self.coalescing.take_snapshot() {
            if let Err(e) = self.check_box_headroom(1) {
                self.coalescing.restore_snapshot(snapshot);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::Params(snapshot))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0);
                }
                Err(rtrb::PushError::Full(_)) => {
                    // Retain the snapshot so the retry does not lose the
                    // latest parameter values.
                    self.coalescing.restore_snapshot(snapshot);
                    return Err(PushError::Full);
                }
            }
        }
        if let Some(cal) = self.coalescing.pending_calibration.take() {
            if let Err(e) = self.check_box_headroom(1) {
                self.coalescing.pending_calibration = Some(cal);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::Calibration(cal))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0);
                }
                Err(rtrb::PushError::Full(_)) => {
                    self.coalescing.pending_calibration = Some(cal);
                    return Err(PushError::Full);
                }
            }
        }
        if let Some(mode) = self.coalescing.pending_gate_mode.take() {
            if let Err(e) = self.check_box_headroom(1) {
                self.coalescing.pending_gate_mode = Some(mode);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::GateMode(mode))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0);
                }
                Err(rtrb::PushError::Full(_)) => {
                    self.coalescing.pending_gate_mode = Some(mode);
                    return Err(PushError::Full);
                }
            }
        }
        if let Some(bypass) = self.coalescing.pending_cab_bypass.take() {
            if let Err(e) = self.check_box_headroom(1) {
                self.coalescing.pending_cab_bypass = Some(bypass);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::CabBypass(bypass))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0);
                }
                Err(rtrb::PushError::Full(_)) => {
                    self.coalescing.pending_cab_bypass = Some(bypass);
                    return Err(PushError::Full);
                }
            }
        }
        Ok(last_seq)
    }

    /// Returns the last sequence number acknowledged by the audio
    /// thread (non-blocking, Acquire load).
    pub fn last_acked_seq(&self) -> u64 {
        self.last_ack.load(Ordering::Acquire)
    }

    /// Spin-waits until the audio thread has acknowledged `seq`
    /// (or any higher sequence number), bounded by `timeout`.
    ///
    /// Returns `true` if the acknowledgment arrived within `timeout`,
    /// `false` if the deadline expired first.
    ///
    /// This is the **only** blocking-acknowledgment variant available in
    /// production builds: if the DAW pauses or tears down
    /// the audio engine, the main/UI thread returns `false` after the
    /// deadline instead of spinning forever at 100% CPU and freezing the
    /// interface.
    ///
    /// Call this only on the main thread when blocking is acceptable
    /// (e.g. synchronous API calls). Do **not** call on the audio
    /// thread.
    pub fn wait_for_ack_timeout(&self, seq: u64, timeout: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while self.last_ack.load(Ordering::Acquire) < seq {
            if start.elapsed() >= timeout {
                return false;
            }
            std::hint::spin_loop();
        }
        true
    }

    /// Unbounded spin-wait variant, restricted to `#[cfg(test)]`.
    ///
    /// Unit tests rely on the ack eventually arriving (cooperative consumer
    /// thread), so an infinite wait is acceptable there and the test either
    /// completes or deadlocks loudly. Production code must use
    /// [`wait_for_ack_timeout`](Self::wait_for_ack_timeout).
    #[cfg(test)]
    pub fn wait_for_ack(&self, seq: u64) {
        while self.last_ack.load(Ordering::Acquire) < seq {
            std::hint::spin_loop();
        }
    }

    /// Returns `true` if the audio thread has already acknowledged
    /// `seq` (non-blocking).
    pub fn is_acked(&self, seq: u64) -> bool {
        self.last_ack.load(Ordering::Acquire) >= seq
    }
}

impl<'a> CommandConsumer<'a> {
    /// Creates a new consumer wrapping the given SPSC endpoint and
    /// ack atomic. The internal processed-sequence counter is seeded from
    /// the current `last_ack` so sequence tracking survives deactivate /
    /// activate cycles (the ring and ack atomics persist across them).
    pub fn new(rx: Consumer<Box<ClapParamPayload>>, last_ack: &'a AtomicU64) -> Self {
        let processed_seq = last_ack.load(Ordering::Acquire);
        Self {
            rx,
            last_ack,
            processed_seq,
        }
    }

    /// Pops a single command from the SPSC channel (non-blocking).
    ///
    /// Test helper: production draining goes through the engine
    /// [`SwapRing`] `pop` (keeps the box). Both paths share
    /// [`Self::pop_boxed`] as the single sequence-advance point.
    #[cfg(test)]
    pub(crate) fn pop(&mut self) -> Option<ClapParamPayload> {
        self.pop_boxed().map(|boxed| *boxed)
    }

    /// Pops the next boxed command — the core of the engine [`SwapRing`]
    /// `pop` hook. The box arrives pre-allocated from the main-thread push,
    /// so this never allocates on the audio thread.
    fn pop_boxed(&mut self) -> Option<Box<ClapParamPayload>> {
        match self.rx.pop() {
            Ok(payload) => {
                self.processed_seq = self.processed_seq.wrapping_add(1);
                Some(payload)
            }
            Err(_) => None,
        }
    }

    /// Returns a shared reference to the next command in the ring without
    /// consuming it. The engine [`SwapRing`] drain uses this to decide
    /// whether a deferred structural command can be superseded by a newer
    /// same-kind head (latest-wins coalescing).
    pub(crate) fn peek(&self) -> Option<&ClapParamPayload> {
        self.rx.peek().ok().map(|boxed| &**boxed)
    }

    /// Unwinds the sequence advance of the most recent [`pop`](Self::pop).
    ///
    /// Used when a popped command is **deferred** (structural budget exhausted)
    /// instead of applied: the ack must never cover a command that was parked
    /// unapplied. The deferred command reoccupies its sequence slot when it is
    /// applied at the start of the next callback (see
    /// [`advance_pending`](Self::advance_pending)), keeping the ack gapless.
    ///
    /// Engine-contract alias: this is the `rollback_last_pop` hook of the
    /// generic scheduler's [`SwapRing`] surface — the most recent pop is
    /// parked unapplied and its slot is re-resolved by the next callback.
    pub(crate) fn rollback_last_pop(&mut self) {
        self.processed_seq = self.processed_seq.wrapping_sub(1);
    }

    /// Advances the processed-sequence counter by one **without** popping.
    ///
    /// Called when a command deferred in a previous callback (whose sequence
    /// was rolled back via [`rollback_last_pop`](Self::rollback_last_pop)) is
    /// resolved at the start of the current callback — either applied (the
    /// deferred command occupies exactly the next sequence slot) or superseded
    /// by a newer same-kind ring head and discarded (its slot is consumed by
    /// the discard; the superseding command reoccupies the following slot when
    /// popped). In both cases this keeps the item↔sequence mapping gapless.
    ///
    /// Engine-contract alias: this is the `advance_resolved` hook of the
    /// generic scheduler's [`SwapRing`] surface — a payload parked in the
    /// deferred slot was resolved (applied or discarded) without a ring pop
    /// and consumes its sequence slot.
    pub(crate) fn advance_pending(&mut self) {
        self.processed_seq = self.processed_seq.wrapping_add(1);
    }

    /// Drains up to `max` commands from the SPSC channel, calling
    /// `process` for each one. Returns the number of commands
    /// actually drained.
    ///
    /// Test helper: production draining goes through `RtSwapDrain`.
    #[cfg(test)]
    pub fn drain_and_process<F>(&mut self, max: usize, mut process: F) -> usize
    where
        F: FnMut(ClapParamPayload),
    {
        let mut count = 0;
        while count < max {
            if let Some(payload) = self.pop() {
                process(payload);
                count += 1;
            } else {
                break;
            }
        }
        count
    }

    /// Records that all commands up to sequence `seq` have been
    /// processed (monotonic `fetch_max`, AcqRel).
    #[cfg(test)]
    pub fn ack_up_to(&self, seq: u64) {
        ack_processed(self.last_ack, seq);
    }

    /// Acknowledges the exact sequence number of the last command popped
    /// by this consumer (monotonic `fetch_max`, AcqRel). Unlike the previous `ack_latest`,
    /// this never acks commands still queued in the ring — only those
    /// actually consumed.
    pub fn ack_processed(&self) {
        ack_processed(self.last_ack, self.processed_seq);
    }

    /// Returns the inner SPSC consumer for channel restoration
    /// during deactivation.
    pub(crate) fn into_inner(self) -> Consumer<Box<ClapParamPayload>> {
        self.rx
    }
}

/// Engine structural-swap scheduler surface for the command ring.
///
/// [`CommandConsumer`] is the single source of truth for commands: the drain
/// operates on this impl instead of a second adapter ring. The hook mapping
/// keeps the ack gapless across structural deferrals —
/// `advance_resolved` ≡ `CommandConsumer::advance_pending` (a parked
/// payload resolved without a pop consumes its sequence slot exactly once)
/// and `rollback_last_pop` ≡ `CommandConsumer::rollback_last_pop` (a
/// candidate parked unapplied rewinds its slot, so the ack never covers a
/// parked command).
impl SwapRing for CommandConsumer<'_> {
    type Payload = ClapParamPayload;

    #[inline(always)]
    fn pop(&mut self) -> Option<Box<ClapParamPayload>> {
        self.pop_boxed()
    }

    #[inline(always)]
    fn peek(&self) -> Option<&ClapParamPayload> {
        CommandConsumer::peek(self)
    }

    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.rx.is_empty()
    }

    #[inline(always)]
    fn occupied(&self) -> usize {
        self.rx.slots()
    }

    #[inline(always)]
    fn advance_resolved(&mut self) {
        self.advance_pending();
    }

    #[inline(always)]
    fn rollback_last_pop(&mut self) {
        CommandConsumer::rollback_last_pop(self);
    }
}

#[cfg(test)]
#[path = "command_scheduler_test.rs"]
mod tests;
