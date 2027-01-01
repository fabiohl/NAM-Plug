// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::gui::x11_embed;
use crate::clap::gui::{MainWindow, SlintViewModel};
use crate::clap::plugin::GuiSharedState;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use super::thread::drain_jobs_on_gui_thread;

/// Bounded wait for the backend to confirm window creation.
///
/// Kept at 5 s as a bounded safety net so cold software OpenGL (`llvmpipe`)
/// initialization under Xvfb does not prematurely fail `open_window()`, while
/// pre-warmed hosts (`warm_up`) still stay well below the 50 ms criterion
/// documented in `docs/testing.md`.
pub(crate) const OPEN_WINDOW_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded wait for `CloseWindow` acknowledgement on the single GUI worker
/// thread, matching `OPEN_WINDOW_TIMEOUT` so a teardown queued right behind a
/// first FemtoVG/GL draw does not time out prematurely under heavy load.
pub(crate) const CLOSE_WINDOW_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded wait for worker shutdown join on plugin unload.
#[cfg(not(test))]
pub(crate) const TEARDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Monotonic identifier assigned to each window generation across the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WindowGenId(pub(crate) u64);

pub(crate) static NEXT_WINDOW_GEN_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) static ACTIVE_ENTRIES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static OPEN_WINDOW_COUNT: AtomicUsize = AtomicUsize::new(0);
pub(crate) static EVENT_LOOP_EVER_EXITED: AtomicBool = AtomicBool::new(false);

/// Process-global shared worker handle.
pub(crate) static SHARED_GUI_WORKER: Mutex<Option<SharedGuiWorkerState>> = Mutex::new(None);

/// Allocates a fresh process-unique [`WindowGenId`].
#[inline]
pub(crate) fn next_window_gen_id() -> WindowGenId {
    WindowGenId(NEXT_WINDOW_GEN_ID.fetch_add(1, Ordering::Relaxed))
}

/// Active window entry stored exclusively on the `nam-slint-gui` thread.
pub(crate) struct ActiveWindow {
    pub(crate) window: MainWindow,
    pub(crate) view_model: Option<SlintViewModel>,
}

/// Non-`Send` window registry owned exclusively by the single GUI thread.
pub(crate) struct GuiThreadState {
    pub(crate) queue: Option<Arc<JobQueue>>,
    pub(crate) windows: HashMap<WindowGenId, ActiveWindow>,
    pub(crate) platform_ready: bool,
    pub(crate) shutdown_requested: bool,
}

impl GuiThreadState {
    pub(crate) fn new() -> Self {
        Self {
            queue: None,
            windows: HashMap::new(),
            platform_ready: false,
            shutdown_requested: false,
        }
    }
}

thread_local! {
    pub(crate) static GUI_THREAD_STATE: RefCell<GuiThreadState> = RefCell::new(GuiThreadState::new());
}

/// RAII guard that always resets the process-global XEmbed parent id to `0`
/// once `MainWindow::new()` returns or unwinds on the GUI thread.
pub(crate) struct EmbedTargetResetGuard;

impl Drop for EmbedTargetResetGuard {
    fn drop(&mut self) {
        x11_embed::set_embed_target_for_creation(0);
    }
}

/// Job payload for opening one window generation on the shared GUI thread.
pub(crate) struct GuiWindowJob {
    /// Unique identifier for this window generation.
    pub(crate) gen_id: WindowGenId,
    /// X11 parent window id (`0` = floating, non-zero = embedded XEmbed).
    pub(crate) embed_parent: u32,
    /// Whether the winit event loop must be forced to X11.
    pub(crate) force_x11: bool,
    /// Status-bar backend label for this generation.
    pub(crate) backend_text: String,
    /// Shared GUI state for this plugin instance (fence-gated callbacks).
    pub(crate) shared_arc: Arc<GuiSharedState>,
    /// Host bridge for this plugin instance (fence-gated host calls).
    pub(crate) host: crate::clap::gui::GuiHostBridge,
    /// Caller cancellation flag set if `open_window()` times out before taking
    /// ownership of the created window generation.
    pub(crate) cancelled: Arc<AtomicBool>,
}

/// Command sent from any host main thread to the shared GUI worker.
pub(crate) enum GuiWorkerJob {
    /// Pre-warm the Slint/winit platform without creating a window.
    WarmUp { force_x11: bool },
    /// Create, show, and register one window generation.
    OpenWindow {
        job: GuiWindowJob,
        reply: mpsc::Sender<Result<slint::Weak<MainWindow>, &'static str>>,
    },
    /// Tear down only the window belonging to `gen_id`, keeping the event loop alive.
    CloseWindow {
        gen_id: WindowGenId,
        ack: mpsc::Sender<()>,
    },
    /// Shut down the shared event loop and worker thread (called only when the
    /// last `NamEntry` drops with zero active windows).
    #[cfg(not(test))]
    Shutdown,
    /// Test-only probe that panics inside the worker dispatch barrier.
    #[cfg(test)]
    PanicProbe { gen_id: WindowGenId },
    /// Test-only liveness probe: replies once the worker loop processes it.
    #[cfg(test)]
    LivenessProbe { reply: mpsc::Sender<()> },
}

pub(crate) struct QueueState {
    jobs: VecDeque<GuiWorkerJob>,
    event_loop_active: bool,
    shutdown: bool,
}

pub(crate) struct JobQueue {
    state: Mutex<QueueState>,
    wake: Condvar,
}

impl JobQueue {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(QueueState {
                jobs: VecDeque::new(),
                event_loop_active: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
        }
    }

    pub(crate) fn enqueue(&self, job: GuiWorkerJob) -> Result<(), &'static str> {
        let notify_slint = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.shutdown {
                return Err("the shared GUI worker is shutting down");
            }
            #[cfg(not(test))]
            if matches!(job, GuiWorkerJob::Shutdown) {
                state.shutdown = true;
            }
            state.jobs.push_back(job);
            state.event_loop_active
        };
        if notify_slint {
            let _ = slint::invoke_from_event_loop(drain_jobs_on_gui_thread);
        }
        self.wake.notify_one();
        Ok(())
    }

    pub(crate) fn pop_next_blocking(&self) -> Option<GuiWorkerJob> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(job) = state.jobs.pop_front() {
                return Some(job);
            }
            if state.shutdown {
                return None;
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(crate) fn drain_all(&self) -> Vec<GuiWorkerJob> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.jobs.drain(..).collect()
    }

    pub(crate) fn set_event_loop_active(&self, active: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.event_loop_active = active;
    }

    pub(crate) fn mark_shutdown_and_clear_event_loop(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.event_loop_active = false;
        state.shutdown = true;
    }

    pub(crate) fn has_pending(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.jobs.is_empty()
    }
}

pub(crate) struct SharedGuiWorkerState {
    pub(crate) queue: Arc<JobQueue>,
    pub(crate) handle: Option<std::thread::JoinHandle<()>>,
}
