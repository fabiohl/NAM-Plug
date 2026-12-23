// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Per-instance asynchronous model loader worker and adaptive-rebuild offload.
//!
//! The heavy, side-effect-free half of a model load
//! ([`NamClapMainThread::prepare_model`](super::NamClapMainThread::prepare_model))
//! runs on a dedicated **non-RT** thread (normal scheduling priority, never
//! `SCHED_FIFO`) so the CLAP main thread — and therefore `housekeeping()` — is
//! never blocked by file I/O, hashing or model construction. The short commit
//! ([`commit_prepared_model`](super::NamClapMainThread::commit_prepared_model))
//! stays on the main thread.
//!
//! # Adaptive rebuild offload
//!
//! The same worker also builds the two allocation-heavy structural refreshes
//! requested by the audio thread — the WaveNet *slimmable* slice (`slice` +
//! `prewarm` + `set_max_buffer_size`) and the *oversampling* engine pair — so
//! the latency of a flag→swap response no longer depends on the 250 ms
//! housekeeping watchdog. The worker polls the `RT_STATUS_NEEDS_*` flags with a
//! short `park_timeout` window, builds the payload off the main thread, and
//! publishes it into a per-kind slot; it then issues a host callback so the main
//! thread runs one `housekeeping()` tick that pushes the payload onto the SPSC
//! and clears the flag.
//!
//! The SPSC *push* and the *flag clear* stay on the main thread (the producers
//! are main-thread owned), so the existing fail-closed retry logic is preserved
//! verbatim: a full ring retains the flag and the built payload and retries on
//! the next tick. The worker never clears a flag and never rebuilds while a
//! payload it already published is still waiting to be consumed.
//!
//! # Lifetime protocol
//!
//! - [`ModelLoader::spawn`] starts the `nam-model-loader` thread lazily on the
//!   first asynchronous load (or the first adaptive rebuild request).
//! - [`ModelLoader::dispatch`] queues one [`ModelLoaderJob`]; the worker
//!   publishes a [`PreparedModelResult`] into the shared slot and calls
//!   `HostSharedHandle::request_callback()` so the main thread polls it on the
//!   next `housekeeping()` tick.
//! - [`ModelLoader::shutdown`] drops the job channel and returns the join
//!   handle for a bounded join / reaper fallback (same bounded protocol as
//!   the shared GUI worker shutdown).
//!
//! The worker owns an `Arc<GuiSharedState>`, so no raw pointer can dangle: the
//! state outlives every load even if the instance is destroyed mid-`prepare`.
//! It is also fence-gated — once `alive_fence` is lowered no result is
//! published and no host callback is issued.

mod rebuild;
mod types;

use rebuild::build_oversample;
pub(crate) use rebuild::build_slimmable;
pub(crate) use rebuild::{build_cab_nam_rebuild, build_oversample_inline};
pub(crate) use types::*;

use crate::clap::gui::GuiHostBridge;
use crate::clap::plugin::GuiSharedState;
use crate::clap::plugin::shared::ModelRequestOrigin;
use neural_amp_modeler_rs::common::diagnostics::{NamDiagnostic, SystemSnapshot};
use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_OS_REBUILD;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};

/// Persistent per-instance asynchronous model loader.
pub(crate) struct ModelLoader {
    tx: mpsc::Sender<ModelLoaderJob>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ModelLoader {
    /// Spawns the `nam-model-loader` thread.
    ///
    /// `shared` keeps the plugin state alive for the worker's lifetime and
    /// provides the `alive_fence`; `host` is used only to request the
    /// main-thread callback that drains the result slots. `rebuilds` enables the
    /// adaptive-rebuild polling (`None` disables it for the synchronous rollback
    /// mode, where the main thread keeps the legacy inline path).
    pub(crate) fn spawn(
        instance_id: u64,
        sys: SystemSnapshot,
        shared: Arc<GuiSharedState>,
        host: GuiHostBridge,
        slot: ModelResultSlot,
        rebuilds: Option<RebuildSlots>,
    ) -> Result<Self, &'static str> {
        let (tx, rx) = mpsc::channel::<ModelLoaderJob>();
        let handle = std::thread::Builder::new()
            .name("nam-model-loader".to_string())
            .spawn(move || worker_main(rx, instance_id, sys, shared, host, slot, rebuilds))
            .map_err(|_| "failed to spawn the model loader worker thread")?;
        Ok(Self {
            tx,
            handle: Some(handle),
        })
    }

    /// Queues one job. On failure the job is returned so the caller can fall
    /// back to the synchronous path (fail-closed).
    pub(crate) fn dispatch(&self, job: ModelLoaderJob) -> Result<(), ModelLoaderJob> {
        self.tx.send(job).map_err(|e| e.0)
    }

    /// Stops the worker: the channel is closed so the thread exits as soon as
    /// its current work ends. Returns the join handle for a bounded join.
    pub(crate) fn shutdown(mut self) -> Option<std::thread::JoinHandle<()>> {
        drop(self.tx);
        self.handle.take()
    }

    /// Returns `true` if the worker thread has already terminated.
    ///
    /// A finished handle means the loop exited (only expected after
    /// `shutdown`, since worker panics are contained); callers treat it as a
    /// dead worker and respawn on demand.
    pub(crate) fn is_finished(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
    }
}

/// Polls the `RT_STATUS_NEEDS_*` flags, building each pending payload at most
/// once until the corresponding flag is lowered by the main thread.
///
/// `slimmable_built` remembers the request identity already published, so a
/// payload still awaiting consumption is not rebuilt every poll; a *distinct*
/// request supersedes it immediately. The identity (not the flag) is the
/// authority: a request published between a worker capture and the main-thread
/// acknowledgment is never silently dropped.
fn poll_rebuilds(
    shared: &GuiSharedState,
    host: GuiHostBridge,
    rebuilds: &RebuildSlots,
    slimmable_built: &mut Option<u64>,
    os_built: &mut Option<u32>,
    cab_nam_built: &mut Option<u64>,
) {
    let rt = &shared.cold.rt_status;

    match shared.cold.snapshot_slimmable_request() {
        Some((request_id, target_ch, generation, dual)) => {
            if *slimmable_built != Some(request_id) {
                let outcome = build_slimmable(shared, request_id, target_ch, generation, dual);
                *rebuilds.slimmable.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
                *slimmable_built = Some(request_id);
                shared.cold.host_call_quiescence.host_call(|| {
                    // SAFETY: created inside the `host_call` window, which refuses
                    // entry once `alive_fence` is lowered; the handle never outlives the host.
                    unsafe { host.as_static() }.request_callback();
                });
            }
        }
        None => {
            *slimmable_built = None;
        }
    }

    if rt.check_flag_acquire(RT_STATUS_NEEDS_OS_REBUILD) {
        let factor = rt.requested_os_factor.load(Ordering::Relaxed);
        if *os_built != Some(factor) {
            // Each envelope gets its own generation, so the audio thread can
            // reject a superseded rebuild without touching the installed banks.
            let generation = shared
                .cold
                .os_rebuild_generation
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            let outcome = build_oversample(shared, factor, generation);
            *rebuilds
                .oversample
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(outcome);
            *os_built = Some(factor);
            shared.cold.host_call_quiescence.host_call(|| {
                // SAFETY: created inside the `host_call` window, which refuses
                // entry once `alive_fence` is lowered; the handle never outlives the host.
                unsafe { host.as_static() }.request_callback();
            });
        }
    } else {
        *os_built = None;
    }

    if let Some(generation) = shared.cold.pending_cab_nam_generation() {
        if *cab_nam_built != Some(generation) {
            let outcome = build_cab_nam_rebuild(shared, generation);
            *rebuilds.cab_nam.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
            *cab_nam_built = Some(generation);
            shared.cold.host_call_quiescence.host_call(|| {
                // SAFETY: created inside the `host_call` window, which refuses
                // entry once `alive_fence` is lowered; the handle never outlives the host.
                unsafe { host.as_static() }.request_callback();
            });
        }
    } else {
        *cab_nam_built = None;
    }
}

/// The worker loop: one serial `prepare_model` at a time, plus adaptive-rebuild
/// polling between jobs.
fn worker_main(
    rx: mpsc::Receiver<ModelLoaderJob>,
    instance_id: u64,
    sys: SystemSnapshot,
    shared: Arc<GuiSharedState>,
    host: GuiHostBridge,
    slot: ModelResultSlot,
    rebuilds: Option<RebuildSlots>,
) {
    let _scope = neural_amp_modeler_rs::common::diagnostics::scope_instance(instance_id);
    let mut slimmable_built: Option<u64> = None;
    let mut os_built: Option<u32> = None;
    let mut cab_nam_built: Option<u64> = None;

    loop {
        let is_processing = shared.cold.is_processing.load(Ordering::Relaxed);
        let poll_interval = if is_processing {
            REBUILD_POLL_INTERVAL_ACTIVE
        } else {
            REBUILD_POLL_INTERVAL_IDLE
        };

        // Park for an adaptive window so the rebuild flags are polled even when
        // no load job arrives; `Disconnected` (channel dropped) ends the worker.
        let recv_res = rx.recv_timeout(poll_interval);
        shared
            .cold
            .loader_worker_wakeups
            .fetch_add(1, Ordering::Relaxed);

        match recv_res {
            Ok(job) => {
                // Fence down: the instance is being destroyed; abandon the queue.
                if !shared.cold.alive_fence.load(Ordering::Acquire) {
                    break;
                }

                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    super::load::prepare_model_offthread(
                        &job.path,
                        job.audio_epoch.sample_rate,
                        job.audio_epoch.buffer_size,
                        &sys,
                    )
                }))
                .unwrap_or_else(|_| {
                    log::error!(
                        "NAM-Plug: model loader worker panicked while preparing model '{}'",
                        job.path.display()
                    );
                    Err(Box::new(
                        NamDiagnostic::new(
                            neural_amp_modeler_rs::common::diagnostics::NamErrorCode::ModelBuildFailed,
                            &sys,
                        )
                        .message(crate::clap::plugin::errors::model_loader::WORKER_PANIC),
                    ))
                });

                {
                    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = Some(PreparedModelResult {
                        generation: job.generation,
                        origin: job.origin,
                        outcome,
                    });
                }

                // Publish the wake-up through the quiescence barrier so after the
                // fence drops no host callback is issued into a freed instance.
                shared.cold.host_call_quiescence.host_call(|| {
                    // SAFETY: created inside the `host_call` window, which refuses
                    // entry once `alive_fence` is lowered; the handle never outlives the host.
                    unsafe { host.as_static() }.request_callback();
                });
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if !shared.cold.alive_fence.load(Ordering::Acquire) {
            break;
        }

        if let Some(rebuilds) = &rebuilds {
            let poll_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                poll_rebuilds(
                    &shared,
                    host,
                    rebuilds,
                    &mut slimmable_built,
                    &mut os_built,
                    &mut cab_nam_built,
                );
            }));
            if poll_res.is_err() {
                // Recover the publication state so the main thread clears
                // `model_worker_busy` and surfaces the failure on the next tick.
                log::error!(
                    "NAM-Plug: model loader worker panicked during adaptive rebuild polling"
                );
                slimmable_built = None;
                os_built = None;
                cab_nam_built = None;
                {
                    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = Some(PreparedModelResult {
                        // Generation 0 is discarded after the busy flag is cleared.
                        generation: 0,
                        origin: ModelRequestOrigin::Gui,
                        outcome: Err(Box::new(
                            NamDiagnostic::new(
                                neural_amp_modeler_rs::common::diagnostics::NamErrorCode::ModelBuildFailed,
                                &sys,
                            )
                            .message(crate::clap::plugin::errors::model_loader::WORKER_PANIC),
                        )),
                    });
                }
                {
                    let mut msg = shared
                        .cold
                        .ui_load_error_msg
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    *msg = crate::clap::plugin::errors::model_loader::WORKER_PANIC.to_string();
                }
                shared
                    .cold
                    .rt_status
                    .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED);
                shared.cold.ui_load_error.store(true, Ordering::Relaxed);
                shared.cold.ui_loading.store(false, Ordering::Relaxed);
                shared.cold.host_call_quiescence.host_call(|| {
                    // SAFETY: created inside the `host_call` window, which refuses
                    // entry once `alive_fence` is lowered; the handle never outlives the host.
                    unsafe { host.as_static() }.request_callback();
                });
            }
        }
    }
    log::debug!("NAM-Plug: model loader worker exiting");
}

/// Test-only polling memory for the adaptive rebuild state machine, allowing a
/// test to run one worker poll deterministically on the test thread instead of
/// racing the real worker thread.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestRebuildPollState {
    slimmable_built: Option<u64>,
    os_built: Option<u32>,
    cab_nam_built: Option<u64>,
}

#[cfg(test)]
impl<'a> super::NamClapMainThread<'a> {
    /// Runs exactly one adaptive-rebuild worker poll on the calling thread.
    pub(crate) fn test_poll_rebuilds_once(&self, mem: &mut TestRebuildPollState) {
        let host_shared = self.host.shared();
        poll_rebuilds(
            self.shared,
            crate::clap::gui::GuiHostBridge::new(&host_shared),
            &self.rebuild_slots,
            &mut mem.slimmable_built,
            &mut mem.os_built,
            &mut mem.cab_nam_built,
        );
    }
}
