// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Garbage collection: safe disposal of heap-allocated resources from the audio thread.
//! Must remain alloc/lock-free (array parking-lot + overflow buffer).

use super::NamClapProcessor;
use neural_amp_modeler_rs::common::spsc::flush_gc_parking_lot;

impl<'a> NamClapProcessor<'a> {
    /// Attempts to drain items parked in the parking lot back to the SPSC GC channel.
    /// Called at the start of each process() block so that items parked during a previous
    /// swap (when the GC channel was full) are retried every audio cycle.
    /// Capacity of 16 is safe: 3 slots per swap (2 channels + 1 resampler), and draining
    /// happens on every block (~0.3–1.5ms @ 48kHz), yielding >96 slots/s throughput.
    ///
    /// Fast path via the `parking_lot_dirty` Acquire latch. The latch is set
    /// with `Release` before every cascade retirement, even when an item enters
    /// the SPSC directly, so one bounded empty sweep may be conservative.
    #[inline]
    pub(super) fn drain_parking_lot(&mut self) {
        flush_gc_parking_lot(
            &mut self.gc_tx,
            &mut self.parking_lot,
            &self.parking_lot_dirty,
        );
    }

    /// Flushes retired `Box` shells from the RT parking lot back into `box_gc_tx`.
    #[inline]
    pub(super) fn drain_box_parking_lot(&mut self) {
        crate::clap::plugin::retired_box::drain_box_parking_lot(
            &mut self.box_gc_tx,
            &mut self.box_parking_lot,
            &self.box_parking_lot_dirty,
        );
    }
}
