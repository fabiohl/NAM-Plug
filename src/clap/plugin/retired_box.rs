// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Off-RT deallocation channel for consumed command and slimmable `Box` shells.
//!
//! `RtSwapHandler::install`/`discard` receive owned `Box<Payload>` from the
//! engine's `RtSwapDrain`. Unboxing or dropping a `Box` directly on the audio
//! thread invokes `GlobalAlloc::dealloc`; instead, the handlers move the inner
//! payload out and push the inert `Box` shell here so deallocation runs on the
//! main thread.

use super::shared::{ClapParamPayload, SlimmableRebuild};
use neural_amp_modeler_rs::dsp::oversample::SriBankPair;
use rtrb::{Consumer, Producer};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

/// Heap-backed mono-downmix scratch buffer (`0.5 * (L + R)`) for `1 -> 2`
/// neural cabinet models.
///
/// Wrapped as a thin-pointer newtype so retired buffers can travel through the
/// lock-free `RetiredBox` SPSC/overflow channel and deallocate off-RT without
/// ever freeing on the audio thread.
#[repr(transparent)]
pub struct CabMixBuf(Vec<f32>);

impl CabMixBuf {
    /// Allocates a zero-initialized scratch buffer of `len` samples off-RT.
    pub(crate) fn try_new_zeroed(
        len: usize,
    ) -> Result<Box<Self>, std::collections::TryReserveError> {
        let mut buf = Vec::new();
        buf.try_reserve_exact(len)?;
        buf.resize(len, 0.0f32);
        Ok(Box::new(Self(buf)))
    }

    /// Number of addressable samples in this scratch buffer.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` if this scratch buffer has zero capacity.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Mutable view of the scratch samples.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [f32] {
        self.0.as_mut_slice()
    }

    /// Shared view of the scratch samples.
    #[inline]
    pub fn as_slice(&self) -> &[f32] {
        self.0.as_slice()
    }
}

/// Capacity of the primary RT → Main SPSC ring for retired `Box` shells.
pub(crate) const RETIRED_BOX_QUEUE_CAPACITY: usize = 1024;

/// Heap envelope moved off the audio thread so `GlobalAlloc::dealloc` runs off-RT.
pub(crate) enum RetiredBox {
    /// Inert `Box<ClapParamPayload>` whose inner resources were already installed or retired.
    Command(Box<ClapParamPayload>),
    /// Inert `Box<SlimmableRebuild>` whose `StaticModel` was already taken.
    Slimmable(Box<SlimmableRebuild>),
    /// Retired `1 -> 2` neural cabinet mono-downmix scratch buffer.
    CabMixBuf(Box<CabMixBuf>),
    /// Inert `Box<Option<SriBankPair>>` envelope whose banks were already taken or retired.
    SriEnvelope(Box<Option<SriBankPair>>),
}

/// Fixed-capacity lock-free atomic pointer table with an `O(1)` pending count.
///
/// `pending` is incremented (`AcqRel`) **before** publishing a slot pointer via
/// `compare_exchange` and decremented (`Release`) only **after** `drain()`
/// removes non-null pointers. That ordering guarantees:
/// - `drain()` never misses a freshly published pointer when it fast-paths on
///   `pending == 0` (zero `xchg` scans in steady state).
/// - `free_slots()` is `O(1)` and conservatively bounded (never over-reports
///   available capacity during a racing push).
struct OverflowTable<T, const N: usize> {
    slots: Box<[AtomicPtr<T>; N]>,
    cursor: AtomicUsize,
    pending: AtomicUsize,
}

impl<T, const N: usize> OverflowTable<T, N> {
    fn new() -> Self {
        Self {
            slots: Box::new(std::array::from_fn(|_| AtomicPtr::new(ptr::null_mut()))),
            cursor: AtomicUsize::new(0),
            pending: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn free_slots(&self) -> usize {
        N.saturating_sub(self.pending.load(Ordering::Acquire))
    }

    fn store(&self, raw: *mut T) -> Result<(), *mut T> {
        // Reserve before publishing so a concurrent `drain()` cannot observe
        // `pending == 0` after the CAS makes `raw` visible in `slots`.
        self.pending.fetch_add(1, Ordering::AcqRel);
        // Relaxed safe: cursor only distributes probe starts; happens-before with off-RT
        // drain is established by the AcqRel compare_exchange on the slot itself.
        let start = self.cursor.fetch_add(1, Ordering::Relaxed) % N;
        for offset in 0..N {
            let idx = (start + offset) % N;
            if self.slots[idx]
                .compare_exchange(ptr::null_mut(), raw, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(());
            }
        }
        self.pending.fetch_sub(1, Ordering::Release);
        Err(raw)
    }

    fn drain(&self) -> usize {
        if self.pending.load(Ordering::Acquire) == 0 {
            return 0;
        }
        let mut drained = 0;
        for slot in self.slots.iter() {
            let raw = slot.swap(ptr::null_mut(), Ordering::AcqRel);
            if !raw.is_null() {
                // SAFETY: `raw` was produced via `Box::into_raw` on a matching `Box<T>`
                // and published with `AcqRel` in `store`; `swap(null, AcqRel)` transfers
                // sole ownership here for off-RT deallocation.
                drop(unsafe { Box::from_raw(raw) });
                drained += 1;
            }
        }
        if drained > 0 {
            self.pending.fetch_sub(drained, Ordering::Release);
        }
        drained
    }
}

/// Lock-free atomic overflow storage used if both the SPSC ring and the RT
/// parking lot fill during an unbounded burst without main-thread housekeeping.
pub(crate) struct RetiredBoxOverflow {
    cmds: OverflowTable<ClapParamPayload, 256>,
    slims: OverflowTable<SlimmableRebuild, 32>,
    cab_mix: OverflowTable<CabMixBuf, 256>,
    sri_envelopes: OverflowTable<Option<SriBankPair>, 256>,
    /// Monotonic count of boxes discarded or rejected when overflow is full.
    discarded_total: AtomicUsize,
}

/// Test-only drop-counting probe verifying exact destruction counts and zero double frees.
#[cfg(test)]
#[derive(Debug)]
pub struct TestDropProbe {
    drops: std::sync::Arc<AtomicUsize>,
    dropped: bool,
}

#[cfg(test)]
impl TestDropProbe {
    /// Creates a new probe incrementing `drops` when dropped.
    pub fn new(drops: std::sync::Arc<AtomicUsize>) -> Self {
        Self {
            drops,
            dropped: false,
        }
    }
}

#[cfg(test)]
impl Drop for TestDropProbe {
    fn drop(&mut self) {
        assert!(!self.dropped, "double free detected in TestDropProbe");
        self.dropped = true;
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

impl RetiredBoxOverflow {
    /// Allocates empty atomic overflow tables off-RT (`ColdShared::new`).
    pub(crate) fn new() -> Self {
        Self {
            cmds: OverflowTable::new(),
            slims: OverflowTable::new(),
            cab_mix: OverflowTable::new(),
            sri_envelopes: OverflowTable::new(),
            discarded_total: AtomicUsize::new(0),
        }
    }

    /// Attempts to stash `item` into an empty atomic overflow slot without
    /// overwriting any existing pointer.
    ///
    /// Returns `Ok(())` on success, or `Err(item)` when every slot in the
    /// corresponding table is occupied (incrementing [`Self::discarded_total`]).
    pub(crate) fn try_push(&self, item: RetiredBox) -> Result<(), RetiredBox> {
        let res = match item {
            RetiredBox::Command(b) => {
                let raw = Box::into_raw(b);
                match self.cmds.store(raw) {
                    Ok(()) => Ok(()),
                    Err(raw) => {
                        // SAFETY: `raw` was produced by `Box::into_raw(b)` just above
                        // and was never published to `self.cmds`.
                        Err(RetiredBox::Command(unsafe { Box::from_raw(raw) }))
                    }
                }
            }
            RetiredBox::Slimmable(b) => {
                let raw = Box::into_raw(b);
                match self.slims.store(raw) {
                    Ok(()) => Ok(()),
                    Err(raw) => {
                        // SAFETY: `raw` was produced by `Box::into_raw(b)` just above
                        // and was never published to `self.slims`.
                        Err(RetiredBox::Slimmable(unsafe { Box::from_raw(raw) }))
                    }
                }
            }
            RetiredBox::CabMixBuf(b) => {
                let raw = Box::into_raw(b);
                match self.cab_mix.store(raw) {
                    Ok(()) => Ok(()),
                    Err(raw) => {
                        // SAFETY: `raw` was produced by `Box::into_raw(b)` just above
                        // and was never published to `self.cab_mix`.
                        Err(RetiredBox::CabMixBuf(unsafe { Box::from_raw(raw) }))
                    }
                }
            }
            RetiredBox::SriEnvelope(b) => {
                let raw = Box::into_raw(b);
                match self.sri_envelopes.store(raw) {
                    Ok(()) => Ok(()),
                    Err(raw) => {
                        // SAFETY: `raw` was produced by `Box::into_raw(b)` just above
                        // and was never published to `self.sri_envelopes`.
                        Err(RetiredBox::SriEnvelope(unsafe { Box::from_raw(raw) }))
                    }
                }
            }
        };
        if res.is_err() {
            self.discarded_total.fetch_add(1, Ordering::Relaxed);
        }
        res
    }

    /// Stashes `item` into an empty atomic overflow slot in O(N) bounded CAS
    /// without deallocating on the RT thread.
    ///
    /// Under control-thread backpressure, `try_push` always succeeds. If called
    /// directly on RT when full, the rejected item is intentionally leaked via
    /// `mem::forget` (`Zero-Heap-Drop`) rather than overwriting an existing slot
    /// or dropping on the audio thread.
    pub(crate) fn push(&self, item: RetiredBox) {
        if let Err(rejected) = self.try_push(item) {
            std::mem::forget(rejected);
        }
    }

    /// Returns total retired boxes discarded or rejected when full.
    #[inline]
    pub(crate) fn discarded_total(&self) -> usize {
        self.discarded_total.load(Ordering::Relaxed)
    }

    /// Returns the number of currently free slots in the command overflow table.
    #[inline]
    pub(crate) fn cmd_free_slots(&self) -> usize {
        self.cmds.free_slots()
    }

    /// Returns the number of currently free slots in the slimmable overflow table.
    #[inline]
    pub(crate) fn slim_free_slots(&self) -> usize {
        self.slims.free_slots()
    }

    /// Returns the number of currently free slots in the cabinet mix-buffer overflow table.
    #[inline]
    pub(crate) fn cab_mix_free_slots(&self) -> usize {
        self.cab_mix.free_slots()
    }

    /// Returns the number of currently free slots in the SRI envelope overflow table.
    #[inline]
    pub(crate) fn sri_free_slots(&self) -> usize {
        self.sri_envelopes.free_slots()
    }

    /// Reclaims and drops all queued boxes off-RT.
    pub(crate) fn drain(&self) -> usize {
        self.cmds.drain() + self.slims.drain() + self.cab_mix.drain() + self.sri_envelopes.drain()
    }
}

impl Drop for RetiredBoxOverflow {
    fn drop(&mut self) {
        let _ = self.drain();
    }
}

/// Borrowed RT sink given to split-view swap handlers alongside `GcSink`.
pub(crate) struct RetiredBoxSink<'p> {
    /// Primary SPSC producer for retired `Box` shells.
    pub(crate) producer: &'p mut Producer<RetiredBox>,
    /// Fixed 16-slot RT parking lot for transient SPSC backpressure.
    pub(crate) parking_lot: &'p mut [Option<RetiredBox>; 16],
    /// Dirty flag avoiding full scans of `parking_lot` in steady state.
    pub(crate) parking_lot_dirty: &'p AtomicBool,
    /// Atomic overflow table if both SPSC and parking lot saturate.
    pub(crate) overflow: &'p RetiredBoxOverflow,
}

impl RetiredBoxSink<'_> {
    /// Retires an inert `Box` shell through SPSC → RT parking lot → atomic overflow.
    #[inline]
    pub(crate) fn retire(&mut self, item: RetiredBox) {
        match self.producer.push(item) {
            Ok(()) => {}
            Err(rtrb::PushError::Full(item)) => {
                for slot in self.parking_lot.iter_mut() {
                    if slot.is_none() {
                        // Old value is guaranteed `None`; avoid emitting `RetiredBox`
                        // drop glue (`__rust_dealloc`) in the compiled RT path.
                        let prev = slot.replace(item);
                        std::mem::forget(prev);
                        self.parking_lot_dirty.store(true, Ordering::Release);
                        return;
                    }
                }
                self.overflow.push(item);
            }
        }
    }
}

/// Flushes RT-parked retired boxes back to the SPSC ring (zero allocation/drop).
#[inline]
pub(crate) fn drain_box_parking_lot(
    tx: &mut Producer<RetiredBox>,
    parking_lot: &mut [Option<RetiredBox>; 16],
    dirty: &AtomicBool,
) {
    if !dirty.load(Ordering::Acquire) {
        return;
    }
    let mut any_remaining = false;
    for slot in parking_lot.iter_mut() {
        let Some(item) = slot.take() else { continue };
        if let Err(rtrb::PushError::Full(returned)) = tx.push(item) {
            // `slot` was just emptied by `slot.take()`; avoid emitting
            // `RetiredBox` drop glue (`__rust_dealloc`) in the compiled RT path.
            let prev = slot.replace(returned);
            std::mem::forget(prev);
            any_remaining = true;
            break;
        }
    }
    if !any_remaining {
        dirty.store(false, Ordering::Release);
    }
}

/// Off-RT drain of the retired-box SPSC consumer, parking lot, and overflow array.
pub(crate) fn drain_retired_boxes(
    rx: &mut Consumer<RetiredBox>,
    overflow: &RetiredBoxOverflow,
    parking_lot: &mut [Option<RetiredBox>; 16],
) -> usize {
    let mut drained = 0;
    while let Ok(item) = rx.pop() {
        drop(item);
        drained += 1;
    }
    for slot in parking_lot.iter_mut() {
        if let Some(item) = slot.take() {
            drop(item);
            drained += 1;
        }
    }
    drained + overflow.drain()
}

#[cfg(test)]
#[path = "retired_box_test.rs"]
mod tests;
