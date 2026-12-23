// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::state::ColdShared;
use std::sync::atomic::{Ordering, fence};

impl ColdShared {
    /// Publishes a new slimmable rebuild request from the audio thread.
    ///
    /// Allocates a fresh identity, then publishes the channel/generation/dual
    /// snapshot inside a seqlock write window. No allocation, no locks, bounded work.
    pub(crate) fn publish_slimmable_request(
        &self,
        target_ch: u32,
        generation: u64,
        dual: bool,
    ) -> u64 {
        let counter = self
            .slimmable_request_counter
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let id = if counter == 0 {
            self.slimmable_request_counter
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1)
        } else {
            counter
        };
        self.slimmable_request_seq.fetch_add(1, Ordering::AcqRel);
        self.rt_status
            .requested_slimmable_ch
            .store(target_ch, Ordering::Relaxed);
        self.requested_slimmable_generation
            .store(generation, Ordering::Relaxed);
        self.requested_slimmable_dual.store(dual, Ordering::Relaxed);
        self.slimmable_request_id.store(id, Ordering::Relaxed);
        self.latest_slimmable_request_id
            .store(id, Ordering::Release);
        self.slimmable_request_seq.fetch_add(1, Ordering::Release);
        self.rt_status.set_flag_release(
            neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD,
        );
        id
    }

    /// Reads a consistent `(identity, channel, generation, dual)` snapshot of
    /// the pending request, or `None` when no request is outstanding or the
    /// seqlock window could not be validated within the bounded retries.
    pub(crate) fn snapshot_slimmable_request(&self) -> Option<(u64, u32, u64, bool)> {
        self.snapshot_slimmable_request_with(|| {})
    }

    /// Shared seqlock reader; `between_loads` exists only so tests can force a
    /// writer to begin publishing after the reader has sampled the payload.
    fn snapshot_slimmable_request_with<F: FnOnce()>(
        &self,
        between_loads: F,
    ) -> Option<(u64, u32, u64, bool)> {
        let mut seq = self.slimmable_request_seq.load(Ordering::Acquire);
        let mut hook = Some(between_loads);
        for _ in 0..8 {
            if seq & 1 != 0 {
                seq = self.slimmable_request_seq.load(Ordering::Acquire);
                continue;
            }
            let id = self.slimmable_request_id.load(Ordering::Relaxed);
            let ch = self
                .rt_status
                .requested_slimmable_ch
                .load(Ordering::Relaxed);
            let generation = self.requested_slimmable_generation.load(Ordering::Relaxed);
            let dual = self.requested_slimmable_dual.load(Ordering::Relaxed);
            if let Some(hook) = hook.take() {
                hook();
            }
            fence(Ordering::Acquire);
            let after = self.slimmable_request_seq.load(Ordering::Acquire);
            if after == seq {
                if id == 0 {
                    return None;
                }
                return Some((id, ch, generation, dual));
            }
            seq = after;
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn snapshot_slimmable_request_with_test_hook<F: FnOnce()>(
        &self,
        hook: F,
    ) -> Option<(u64, u32, u64, bool)> {
        self.snapshot_slimmable_request_with(hook)
    }

    /// Returns the pending request identity (`0` = none).
    #[inline(always)]
    pub(crate) fn pending_slimmable_request(&self) -> u64 {
        self.slimmable_request_id.load(Ordering::Acquire)
    }

    /// Acknowledges the request `id` after its result was consumed.
    pub(crate) fn complete_slimmable_request(&self, id: u64) -> bool {
        self.rt_status.clear_flag_release(
            neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD,
        );
        if self
            .slimmable_request_id
            .compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            true
        } else {
            self.rt_status.set_flag_release(
                neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD,
            );
            false
        }
    }

    /// Returns the newest published request identity (`0` = none/cancelled).
    #[inline(always)]
    pub(crate) fn latest_slimmable_request(&self) -> u64 {
        self.latest_slimmable_request_id.load(Ordering::Acquire)
    }

    /// Cancels any pending slimmable request (model swap / teardown).
    pub(crate) fn cancel_slimmable_request(&self) {
        self.slimmable_request_seq.fetch_add(1, Ordering::AcqRel);
        self.slimmable_request_id.store(0, Ordering::Relaxed);
        self.latest_slimmable_request_id.store(0, Ordering::Release);
        self.slimmable_request_seq.fetch_add(1, Ordering::Release);
        self.rt_status.clear_flag_release(
            neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD,
        );
    }
}
