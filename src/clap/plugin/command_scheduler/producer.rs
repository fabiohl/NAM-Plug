// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::PushError;
use super::coalesce::CoalesceBuffer;
use crate::clap::extensions::calibration::CalibrationConfig;
use crate::clap::extensions::gate_mode::GateMode;
use crate::clap::plugin::retired_box::RetiredBoxOverflow;
use crate::clap::plugin::shared::ClapParamPayload;
use neural_amp_modeler_rs::common::params::RtProcessingParams;
use neural_amp_modeler_rs::common::spsc::{GcOverflowBuffer, check_gc_backpressure};
use rtrb::Producer;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Main-thread side of the command scheduler.
///
/// Wraps an SPSC producer with coalescing logic, GC/retired-box backpressure,
/// and acknowledgment tracking. Owned exclusively by [`NamClapMainThread`](crate::clap::plugin::main_thread::NamClapMainThread).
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
    in_flight_box_cmds: VecDeque<(u64, u8, u8)>,
    in_flight_cab_mix_sum: usize,
    in_flight_sri_sum: usize,
    /// Sequence of the most recent un-acked `LoadCabIr { pair: None }` when no
    /// subsequent command installs a new cabinet slot. Any consecutive
    /// `LoadCabIr { pair: None }` behind it can retire at most `0` additional
    /// items because only one active cabinet slot exists on RT.
    last_cab_clear_seq: Option<u64>,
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
            in_flight_cab_mix_sum: 0,
            in_flight_sri_sum: 0,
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
            in_flight_cab_mix_sum: 0,
            in_flight_sri_sum: 0,
            last_cab_clear_seq: None,
        }
    }

    /// Returns `(minimum_gc_headroom, queued_payload_gc_cost)`:
    /// - `minimum_gc_headroom` is the worst-case GC slots retired when this
    ///   command replaces active RT state (`6` for `LoadModel`, `4` for
    ///   `SetOversample` covering `os_l`, `os_r`, `sri_l`, `sri_r`, and `3` for
    ///   `CabNamSlot`: `model_l`, `model_r`, `stream`).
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
            ClapParamPayload::LoadModel { .. } => (6, 6),
            ClapParamPayload::LoadCabIr { pair: None } => {
                if self.last_cab_clear_seq.is_some() {
                    (0, 0)
                } else {
                    (3, 3)
                }
            }
            ClapParamPayload::LoadCabIr { pair: Some(_) }
            | ClapParamPayload::RebuildCabNam { .. } => (3, 3),
            // Worst-case: old_l + old_r (Oversample) + old_sri_l + old_sri_r (or stale l + r).
            ClapParamPayload::SetOversample { .. } => (4, 4),
            ClapParamPayload::RestoreTxn(txn) => {
                let cost = (if txn.model.is_some() { 6 } else { 0 })
                    + (if txn.ir.is_some() { 3 } else { 0 });
                (cost, cost)
            }
        }
    }

    /// Returns worst-case retired-box shell reservations `(cab_mix, sri_env)`
    /// beyond the always-present command envelope slot (`1`).
    fn payload_box_costs(&self, cmd: &ClapParamPayload) -> (usize, usize) {
        match cmd {
            ClapParamPayload::LoadCabIr { pair: None } => {
                if self.last_cab_clear_seq.is_some() {
                    (0, 0)
                } else {
                    (1, 0)
                }
            }
            ClapParamPayload::LoadCabIr { pair: Some(_) }
            | ClapParamPayload::RebuildCabNam { .. } => (1, 0),
            ClapParamPayload::SetOversample { sri, .. } => (0, usize::from(sri.is_some())),
            ClapParamPayload::RestoreTxn(txn) => (usize::from(txn.ir.is_some()), 0),
            _ => (0, 0),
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
        while let Some(&(seq, cab_mix, sri_env)) = self.in_flight_box_cmds.front() {
            if seq <= acked {
                self.in_flight_box_cmds.pop_front();
                self.in_flight_cab_mix_sum =
                    self.in_flight_cab_mix_sum.saturating_sub(cab_mix as usize);
                self.in_flight_sri_sum = self.in_flight_sri_sum.saturating_sub(sri_env as usize);
            } else {
                break;
            }
        }
    }

    fn check_box_headroom(
        &self,
        extra_boxes: usize,
        extra_cab_mix: usize,
        extra_sri: usize,
    ) -> Result<(), PushError> {
        if self.tx.slots() == 0 {
            return Err(PushError::Full);
        }
        if let Some(box_ov) = self.box_overflow {
            let needed = extra_boxes.saturating_add(self.in_flight_box_cmds.len());
            if box_ov.cmd_free_slots() < needed {
                return Err(PushError::GcSaturated);
            }
            if extra_cab_mix > 0 {
                let needed_mix = extra_cab_mix.saturating_add(self.in_flight_cab_mix_sum);
                if box_ov.cab_mix_free_slots() < needed_mix {
                    return Err(PushError::GcSaturated);
                }
            }
            if extra_sri > 0 {
                let needed_sri = extra_sri.saturating_add(self.in_flight_sri_sum);
                if box_ov.sri_free_slots() < needed_sri {
                    return Err(PushError::GcSaturated);
                }
            }
        }
        Ok(())
    }

    fn check_gc_headroom(&self, min_headroom: usize) -> Result<(), PushError> {
        if min_headroom > 0
            && let Some(gc_ov) = self.gc_overflow
        {
            // Worst-case GC items per slimmable swap: model_l, model_r, sri_l, sri_r.
            let slim_gc = self
                .slimmable_in_flight
                .map_or(0, |a| a.load(Ordering::Acquire).saturating_mul(4));
            let needed = min_headroom
                .saturating_add(self.in_flight_gc_sum)
                .saturating_add(slim_gc);
            if check_gc_backpressure(gc_ov, needed).is_err() {
                return Err(PushError::GcSaturated);
            }
        }
        Ok(())
    }

    fn record_pushed(&mut self, seq: u64, gc_cost: usize, cab_mix_cost: usize, sri_cost: usize) {
        if self.gc_overflow.is_some() && gc_cost > 0 {
            self.in_flight_gc.push_back((seq, gc_cost as u16));
            self.in_flight_gc_sum = self.in_flight_gc_sum.saturating_add(gc_cost);
            if let Some(counter) = self.cmd_in_flight_gc {
                counter.store(self.in_flight_gc_sum, Ordering::Release);
            }
        }
        if self.box_overflow.is_some() {
            self.in_flight_box_cmds.push_back((
                seq,
                cab_mix_cost.min(u8::MAX as usize) as u8,
                sri_cost.min(u8::MAX as usize) as u8,
            ));
            self.in_flight_cab_mix_sum = self.in_flight_cab_mix_sum.saturating_add(cab_mix_cost);
            self.in_flight_sri_sum = self.in_flight_sri_sum.saturating_add(sri_cost);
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
        let (cab_mix_cost, sri_cost) = self.payload_box_costs(&cmd);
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
        if let Err(e) = self.check_box_headroom(1, cab_mix_cost, sri_cost) {
            return Err(Box::new((e, cmd)));
        }
        if let Err(e) = self.force_flush() {
            return Err(Box::new((e, cmd)));
        }
        // Re-check box headroom after `force_flush` may have pushed scalar envelopes.
        if let Err(e) = self.check_box_headroom(1, cab_mix_cost, sri_cost) {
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
                self.record_pushed(seq, queued_gc_cost, cab_mix_cost, sri_cost);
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
            if let Err(e) = self.check_box_headroom(1, 0, 0) {
                self.coalescing.restore_snapshot(snapshot);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::Params(snapshot))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0, 0, 0);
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
            if let Err(e) = self.check_box_headroom(1, 0, 0) {
                self.coalescing.pending_calibration = Some(cal);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::Calibration(cal))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0, 0, 0);
                }
                Err(rtrb::PushError::Full(_)) => {
                    self.coalescing.pending_calibration = Some(cal);
                    return Err(PushError::Full);
                }
            }
        }
        if let Some(mode) = self.coalescing.pending_gate_mode.take() {
            if let Err(e) = self.check_box_headroom(1, 0, 0) {
                self.coalescing.pending_gate_mode = Some(mode);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::GateMode(mode))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0, 0, 0);
                }
                Err(rtrb::PushError::Full(_)) => {
                    self.coalescing.pending_gate_mode = Some(mode);
                    return Err(PushError::Full);
                }
            }
        }
        if let Some(bypass) = self.coalescing.pending_cab_bypass.take() {
            if let Err(e) = self.check_box_headroom(1, 0, 0) {
                self.coalescing.pending_cab_bypass = Some(bypass);
                return Err(e);
            }
            match self.tx.push(Box::new(ClapParamPayload::CabBypass(bypass))) {
                Ok(()) => {
                    last_seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                    self.record_pushed(last_seq, 0, 0, 0);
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
