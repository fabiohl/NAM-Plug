// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::ack_processed;
use crate::clap::plugin::shared::ClapParamPayload;
use neural_amp_modeler_rs::common::spsc::SwapRing;
use rtrb::Consumer;
use std::sync::atomic::{AtomicU64, Ordering};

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
