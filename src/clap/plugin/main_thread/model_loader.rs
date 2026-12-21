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

use super::load::{AudioEpoch, PreparedModel};
use crate::clap::gui::GuiHostBridge;
use crate::clap::plugin::GuiSharedState;
use crate::clap::plugin::shared::{ColdShared, ModelRequestOrigin, SlimmableRebuild};
use neural_amp_modeler_rs::common::diagnostics::{NamDiagnostic, SystemSnapshot};
use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_OS_REBUILD;
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor, SriBankPair};
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
use neural_amp_modeler_rs::models::slimmable::slice_wavenet_model;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Poll window while the worker is idle and the processor is in processing state (10 ms):
/// armed in `start_processing()` and `apply_rt_thread_setup()`, preserving the flag→swap latency (< 60 ms).
pub(crate) const REBUILD_POLL_INTERVAL_ACTIVE: Duration = Duration::from_millis(10);

/// Poll window while the worker is idle and the plugin is NOT processing audio (250 ms):
/// disarmed in `stop_processing()`, reduces background thread wakeups by 25x while idle/deactivated.
pub(crate) const REBUILD_POLL_INTERVAL_IDLE: Duration = Duration::from_millis(250);

/// One model load dispatched to the loader worker.
///
/// Carries everything the pure `prepare_model` phase needs plus the monotonic
/// `generation` the main thread allocated for this request — the tag used to
/// discard a result that a newer request already superseded.
pub(crate) struct ModelLoaderJob {
    /// Validated model file path.
    pub(crate) path: PathBuf,
    /// Request origin (GUI vs. CLAP preset load) — drives the preset ack.
    pub(crate) origin: ModelRequestOrigin,
    /// Monotonic generation allocated for this request by the main thread.
    pub(crate) generation: u64,
    /// Audio configuration epoch captured at dispatch time.
    pub(crate) audio_epoch: AudioEpoch,
}

/// Result of an asynchronous load, published by the worker and consumed by the
/// main thread.
pub(crate) struct PreparedModelResult {
    /// Generation echoed from the [`ModelLoaderJob`].
    pub(crate) generation: u64,
    /// Request origin, propagated to the preset ack.
    pub(crate) origin: ModelRequestOrigin,
    /// Pure prepare outcome (still uncommitted).
    pub(crate) outcome: Result<PreparedModel, Box<NamDiagnostic>>,
}

/// Shared delivery slot for [`PreparedModelResult`]s.
///
/// The mutex is only ever touched off-RT (worker publishes, main thread
/// consumes) — the audio thread never sees it.
pub(crate) type ModelResultSlot = Arc<Mutex<Option<PreparedModelResult>>>;

/// Outcome of an off-thread WaveNet slimmable rebuild.
///
/// Every variant carries the request identity it was built for, so the main
/// thread only acknowledges the request whose result it actually consumed.
pub(crate) enum SlimmableRebuildOutcome {
    /// Built and ready to be pushed onto the slimmable SPSC.
    Ready(u64, Box<SlimmableRebuild>),
    /// `slice_wavenet_model` failed (`RT_STATUS_SLIMMABLE_SLICE_FAILED`).
    Failed(u64),
    /// Nothing to rebuild (target `< 4` channels, or no WaveNet installed):
    /// the request flag is simply cleared.
    Skipped(u64),
}

/// Outcome of an off-thread oversampling engine rebuild.
pub(crate) enum OversampleRebuildOutcome {
    /// Built and ready to be pushed onto the command ring.
    ///
    /// `sri` carries the polyphase banks (SRI) built for the same factor. It
    /// is `None` in the Zero-Touch / fallback state (`Off`, `Linear` model or
    /// coupled topology — D1), where the legacy half-band engines carry the
    /// oversampling alone.
    Ready(
        Box<OversampleEngine>,
        Box<OversampleEngine>,
        Option<Box<SriBankPair>>,
    ),
    /// `OversampleEngine::new` failed (OOM): the request flag is cleared and a
    /// diagnostic is emitted by the main thread.
    Failed,
}

/// Outcome of an off-thread neural cabinet (`CabNamSlot`) rebuild.
pub(crate) enum CabNamRebuildOutcome {
    /// Converged neural cabinet slot tagged with the requested generation.
    Ready(u64, crate::clap::extensions::cabinet::CabSlotDsp),
    /// Building the neural cabinet slot failed (error stored for diagnostics).
    Failed(String),
    /// No neural cabinet bytes active in `ColdShared` (nothing to rebuild).
    Skipped(u64),
}

/// Per-kind adaptive-rebuild delivery slots shared between the worker and the
/// main thread. Off-RT only; the audio thread never touches them.
#[derive(Clone)]
pub(crate) struct RebuildSlots {
    /// WaveNet slimmable rebuild payload.
    pub(crate) slimmable: Arc<Mutex<Option<SlimmableRebuildOutcome>>>,
    /// Oversampling engine rebuild payload.
    pub(crate) oversample: Arc<Mutex<Option<OversampleRebuildOutcome>>>,
    /// Neural cabinet prewarmed rebuild payload.
    pub(crate) cab_nam: Arc<Mutex<Option<CabNamRebuildOutcome>>>,
}

impl RebuildSlots {
    /// Creates the empty rebuild delivery slots.
    pub(crate) fn new() -> Self {
        Self {
            slimmable: Arc::new(Mutex::new(None)),
            oversample: Arc::new(Mutex::new(None)),
            cab_nam: Arc::new(Mutex::new(None)),
        }
    }
}

/// Creates the empty delivery slot shared between the main thread and the worker.
pub(crate) fn new_result_slot() -> ModelResultSlot {
    Arc::new(Mutex::new(None))
}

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

/// Builds a WaveNet slimmable rebuild payload off-thread.
///
/// Mirrors the historical main-thread `handle_slimmable_rebuild` body exactly:
/// `slice` → `prewarm` → `set_max_buffer_size`, boxed end-to-end. Returns
/// [`SlimmableRebuildOutcome::Skipped`] for the degenerate cases the inline path
/// resolves by merely clearing the flag.
pub(super) fn build_slimmable(
    shared: &GuiSharedState,
    request_id: u64,
    target_ch: u32,
    generation: u64,
    dual: bool,
) -> SlimmableRebuildOutcome {
    if target_ch < 4 {
        return SlimmableRebuildOutcome::Skipped(request_id);
    }
    let buffer_size = shared.cold.buffer_size.load(Ordering::Relaxed) as usize;
    let storage = shared
        .cold
        .full_wavenet_model
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(model) = storage.as_ref() else {
        return SlimmableRebuildOutcome::Skipped(request_id);
    };
    let StaticModel::WavenetDyn(w) = model.as_ref() else {
        return SlimmableRebuildOutcome::Skipped(request_id);
    };
    let applied_os = OversampleFactor::from_f32(
        shared
            .cold
            .applied_oversample_factor
            .load(Ordering::Relaxed) as f32,
    );
    let prepare_model = |mut slimmed: neural_amp_modeler_rs::models::wavenet::WaveNetModelDyn| {
        slimmed.prewarm();
        if buffer_size > 0 {
            let _ = slimmed.set_max_buffer_size(buffer_size);
        }
        StaticModel::WavenetDyn(Box::new(slimmed))
    };
    let build_sri_bank = |w: &neural_amp_modeler_rs::models::wavenet::WaveNetModelDyn,
                          factor: OversampleFactor|
     -> Result<neural_amp_modeler_rs::dsp::oversample::SriModelBank, ()> {
        let m = factor.multiplier().max(1);
        let mut phases = Vec::with_capacity(m);
        for _ in 0..m {
            let mut slimmed = slice_wavenet_model(w, target_ch as usize).map_err(|_| ())?;
            slimmed.prewarm();
            let _ = slimmed.set_max_buffer_size(MAX_RESAMP_BUF);
            phases.push(StaticModel::WavenetDyn(Box::new(slimmed)));
        }
        neural_amp_modeler_rs::dsp::oversample::SriModelBank::from_models(
            factor,
            MAX_RESAMP_BUF,
            phases,
        )
        .map_err(|_| ())
    };
    match slice_wavenet_model(w, target_ch as usize) {
        Ok(slimmed) => {
            // A dual-mono request needs an independent R slice; both are
            // allocated and prewarmed here, off-RT, so the install stays
            // allocation-free.
            let model_r = if dual {
                match slice_wavenet_model(w, target_ch as usize) {
                    Ok(right) => Some(Box::new(prepare_model(right))),
                    Err(_) => return SlimmableRebuildOutcome::Failed(request_id),
                }
            } else {
                None
            };
            // Only build polyphase banks when the applied oversampling factor
            // is active (Zero-Touch when `Off`).
            let (sri_l, sri_r) = if applied_os != OversampleFactor::Off {
                let bank_l = match build_sri_bank(w, applied_os) {
                    Ok(b) => Some(Box::new(b)),
                    Err(_) => return SlimmableRebuildOutcome::Failed(request_id),
                };
                let bank_r = if dual {
                    match build_sri_bank(w, applied_os) {
                        Ok(b) => Some(Box::new(b)),
                        Err(_) => return SlimmableRebuildOutcome::Failed(request_id),
                    }
                } else {
                    None
                };
                (bank_l, bank_r)
            } else {
                (None, None)
            };
            SlimmableRebuildOutcome::Ready(
                request_id,
                Box::new(SlimmableRebuild {
                    request_id,
                    generation,
                    model: Some(Box::new(prepare_model(slimmed))),
                    model_r,
                    sri_l,
                    sri_r,
                }),
            )
        }
        Err(_) => SlimmableRebuildOutcome::Failed(request_id),
    }
}

/// Builds the two oversampling engines off-thread, together with the polyphase
/// banks (SRI) for the same factor.
///
/// The banks are built from the retained parsed model data (Tarefa 3.1), so
/// the factor change never re-reads the model file from disk.
///
/// The effective factor is resolved *before* the half-band engines are built
/// (Tarefa 6.1): a coupled topology (D1), a `Linear` model or an OOM (D4)
/// degrades the factor to `Off`, so the engines carry no rate-shift and the
/// declared oversampling latency is `0 spl`. The engines are never built for
/// a factor that will not be in effect.
fn build_oversample(
    shared: &GuiSharedState,
    factor_val: u32,
    generation: u64,
) -> OversampleRebuildOutcome {
    let requested = OversampleFactor::from_f32(factor_val as f32);
    let resolution = resolve_rebuild_factor(&shared.cold, requested);
    let factor = resolution.factor;
    let engines = match (
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
    ) {
        (Ok(l), Ok(r)) => (l, r),
        _ => return OversampleRebuildOutcome::Failed,
    };

    let sri = match resolution.build {
        Some(build) => Some(Box::new(SriBankPair {
            generation,
            l: build.l,
            r: build.r,
        })),
        None => None,
    };
    OversampleRebuildOutcome::Ready(Box::new(engines.0), Box::new(engines.1), sri)
}

/// The resolution of the effective oversampling factor for a runtime rebuild.
struct RebuildFactorResolution {
    /// The factor the engines are built for.
    factor: OversampleFactor,
    /// The built banks, when the requested factor could be honored.
    build: Option<crate::clap::processor::activate::sri::SriBankBuild>,
}

/// Resolves the effective oversampling factor for a runtime rebuild.
///
/// Mirrors the activation-side resolution (`activate::sri::resolve_effective_factor`)
/// so both paths agree on the factor that ends up in effect — and therefore on
/// the declared latency:
///
/// * Coupled topology (D1), a `Linear` model or an OOM (D4) — the factor
///   degrades to `Off`: no rate-shift, no half-band filter in the hot-path
///   and `0 spl` of oversampling latency.
/// * Missing retained data — the factor is preserved and the legacy half-band
///   engines carry the oversampling, because the degradation is not caused by
///   the model itself.
fn resolve_rebuild_factor(
    cold: &ColdShared,
    requested: OversampleFactor,
) -> RebuildFactorResolution {
    if requested == OversampleFactor::Off {
        return RebuildFactorResolution {
            factor: OversampleFactor::Off,
            build: None,
        };
    }
    let model_data = cold
        .model_data
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(model_data) = model_data else {
        if cold.model_is_coupled.load(Ordering::Relaxed) {
            log::warn!(
                "NAM-Plug: oversampling factor {} requested for a coupled model with no retained \
                 data; degrading to Off",
                requested.to_f32()
            );
            return RebuildFactorResolution {
                factor: OversampleFactor::Off,
                build: None,
            };
        }
        log::warn!(
            "NAM-Plug: SRI oversampling bank skipped — no retained model data; \
             falling back to the half-band oversampler"
        );
        return RebuildFactorResolution {
            factor: requested,
            build: None,
        };
    };
    // A `Linear` model is an identity under oversampling: the factor degrades
    // to `Off` before any bank is built, so no half-band filter can end up in
    // the hot-path.
    if crate::clap::processor::activate::sri::is_linear_model(Some(model_data.as_ref())) {
        log::warn!(
            "NAM-Plug: oversampling factor {} requested but the model is Linear \
             (oversampling is an identity); degrading to Off (0 spl)",
            requested.to_f32()
        );
        return RebuildFactorResolution {
            factor: OversampleFactor::Off,
            build: None,
        };
    }
    // True Dual-Mono: the right-channel bank is only built when the loaded
    // model pair actually has two independent channels.
    let is_dual_mono = cold.model_is_dual_mono.load(Ordering::Relaxed);
    let resolution = crate::clap::processor::activate::sri::resolve_effective_factor(
        Some(model_data.as_ref()),
        requested,
        MAX_RESAMP_BUF,
        is_dual_mono,
    );
    if let Some(skip) = resolution.degraded {
        log::warn!(
            "NAM-Plug: SRI oversampling bank skipped ({}); the applied factor degrades to Off \
             (zero rate-shift, 0 spl of oversampling latency)",
            skip.reason()
        );
    } else if let Some(build) = resolution.build.as_ref() {
        log::info!(
            "NAM-Plug: SRI oversampling bank built (factor {}, footprint {} bytes)",
            requested.to_f32(),
            crate::clap::processor::activate::sri::sri_memory_bytes(build),
        );
    }
    RebuildFactorResolution {
        factor: resolution.factor,
        build: resolution.build,
    }
}

/// Inline-fallback variant of the runtime rebuild, used when the loader worker
/// is unavailable and the main thread has to build the envelope itself.
///
/// It resolves the effective factor exactly like the worker path (Tarefa 6.1):
/// a coupled topology (D1), a `Linear` model or an OOM (D4) degrades the
/// factor to `Off`, so the engines carry no rate-shift and the declared
/// oversampling latency is `0 spl`.
pub(crate) fn build_oversample_inline(
    cold: &ColdShared,
    requested: OversampleFactor,
    generation: u64,
) -> OversampleRebuildOutcome {
    let resolution = resolve_rebuild_factor(cold, requested);
    let factor = resolution.factor;
    let sri = match resolution.build {
        Some(build) => Some(Box::new(SriBankPair {
            generation,
            l: build.l,
            r: build.r,
        })),
        None => None,
    };
    match (
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
    ) {
        (Ok(l), Ok(r)) => OversampleRebuildOutcome::Ready(Box::new(l), Box::new(r), sri),
        _ => OversampleRebuildOutcome::Failed,
    }
}

/// Builds a freshly prewarmed neural cabinet slot off-thread for `generation`.
pub(crate) fn build_cab_nam_rebuild(
    shared: &GuiSharedState,
    generation: u64,
) -> CabNamRebuildOutcome {
    let raw_rate = shared.cold.sample_rate.load(Ordering::Relaxed);
    let host_rate = if raw_rate == 0 { 48_000 } else { raw_rate };
    let max_block = shared.cold.buffer_size.load(Ordering::Relaxed) as usize;
    let partition_size = if max_block == 0 { 512 } else { max_block };
    match crate::clap::extensions::cabinet::build_cab_nam_from_cold(
        &shared.cold,
        partition_size,
        host_rate,
    ) {
        Ok(Some(slot)) => CabNamRebuildOutcome::Ready(generation, slot),
        Ok(None) => CabNamRebuildOutcome::Skipped(generation),
        Err(err) => CabNamRebuildOutcome::Failed(format!("{err:?}")),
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
