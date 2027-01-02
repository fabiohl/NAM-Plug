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
//! [`SwapRing`](neural_amp_modeler_rs::common::spsc::SwapRing) directly and
//! can be owned by an `RtSwapDrain` without any adapter ring: the drain
//! operates on the single source of truth for commands, and the sequence
//! bookkeeping stays in one place.

use super::shared::ClapParamPayload;
use crate::clap::plugin::lock::lock_cold;
use rtrb::{Consumer, Producer};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

mod coalesce;
mod consumer;
mod producer;

pub use consumer::CommandConsumer;
pub use producer::CommandProducer;

#[inline]
pub(crate) fn ack_processed(last_ack: &AtomicU64, processed_seq: u64) {
    last_ack.fetch_max(processed_seq, Ordering::AcqRel);
}

/// Default capacity for the command SPSC ring buffer.
/// 256 was chosen to safely handle parameter automation bursts
/// while keeping memory footprint minimal (~8 KiB for pointers).
pub const CMD_QUEUE_CAPACITY: usize = 256;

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

#[cfg(test)]
#[path = "command_scheduler_test.rs"]
mod tests;
