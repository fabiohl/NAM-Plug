// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::super::load::{AudioEpoch, PreparedModel};
use crate::clap::plugin::shared::{ModelRequestOrigin, SlimmableRebuild};
use neural_amp_modeler_rs::common::diagnostics::NamDiagnostic;
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, SriBankPair};
use std::path::PathBuf;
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
        Option<Box<Option<SriBankPair>>>,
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
