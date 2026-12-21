// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Process-shared GUI worker thread (`SharedGuiWorker`).
//!
//! Slint 1.19 pins the platform — and with it the winit event loop and the
//! X11 XEmbed hook — to the **thread that first initializes it**. A
//! per-generation or per-instance GUI thread therefore breaks in-process CLAP
//! hosts loading multiple or recreated instances: a second thread has no
//! platform and the process-global event-loop proxy forbids a second one
//! ("The Slint platform was initialized in another thread").
//!
//! This module solves that by running **one** process-shared `nam-slint-gui`
//! thread while `NamEntry` is loaded (even with zero open instances):
//!
//! - The Slint/winit platform is initialized on that single thread exactly once
//!   and stays alive inside `slint::run_event_loop_until_quit()`.
//! - Every window generation receives a monotonic [`WindowGenId`]; the
//!   non-`Send` `MainWindow` and `SlintViewModel` live strictly inside a
//!   `thread_local!` map on the GUI thread.
//! - `OpenWindow` runs serially on the GUI thread, writes the embed parent id
//!   to `x11_embed`, calls `MainWindow::new()` inside `catch_unwind`, and
//!   immediately restores `EMBED_TARGET = 0` via an RAII guard — eliminating
//!   races on the process-global XEmbed hook.
//! - `CloseWindow` removes only its own `WindowGenId`, drops its view-model and
//!   window inside `catch_unwind`, and **never** calls
//!   `slint::quit_event_loop()`, so other open windows keep running.
//! - `Shutdown` runs only when the last loaded `NamEntry` drops with zero open
//!   windows, calling `slint::quit_event_loop()` and joining with a bounded
//!   timeout (`nam-gui-reaper` fallback).
//!
//! Known Slint 1.19 limitation: once the process-global event loop has been
//! torn down on `deinit()`, re-initializing the platform in the same process
//! without an intervening `dlclose()` is not supported by Slint. In that case
//! `open_window()` returns an honest error instead of panicking or hanging.

use crate::clap::gui::x11_embed;
use crate::clap::gui::{MainWindow, SlintViewModel};
use crate::clap::plugin::GuiSharedState;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Bounded wait for the backend to confirm window creation.
///
/// Kept at 5 s as a bounded safety net so cold software OpenGL (`llvmpipe`)
/// initialization under Xvfb does not prematurely fail `open_window()`, while
/// pre-warmed hosts (`warm_up`) still stay well below the 50 ms criterion
/// documented in `docs/testing.md`.
const OPEN_WINDOW_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded wait for `CloseWindow` acknowledgement or worker shutdown join.
pub(crate) const TEARDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Monotonic identifier assigned to each window generation across the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WindowGenId(pub(crate) u64);

static NEXT_WINDOW_GEN_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_ENTRIES: AtomicUsize = AtomicUsize::new(0);
static OPEN_WINDOW_COUNT: AtomicUsize = AtomicUsize::new(0);
static EVENT_LOOP_EVER_EXITED: AtomicBool = AtomicBool::new(false);

/// Process-global shared worker handle.
static SHARED_GUI_WORKER: Mutex<Option<SharedGuiWorkerState>> = Mutex::new(None);

/// Allocates a fresh process-unique [`WindowGenId`].
#[inline]
pub(crate) fn next_window_gen_id() -> WindowGenId {
    WindowGenId(NEXT_WINDOW_GEN_ID.fetch_add(1, Ordering::Relaxed))
}

/// Active window entry stored exclusively on the `nam-slint-gui` thread.
struct ActiveWindow {
    window: MainWindow,
    view_model: Option<SlintViewModel>,
}

/// Non-`Send` window registry owned exclusively by the single GUI thread.
struct GuiThreadState {
    queue: Option<Arc<JobQueue>>,
    windows: HashMap<WindowGenId, ActiveWindow>,
    platform_ready: bool,
    shutdown_requested: bool,
}

impl GuiThreadState {
    fn new() -> Self {
        Self {
            queue: None,
            windows: HashMap::new(),
            platform_ready: false,
            shutdown_requested: false,
        }
    }
}

thread_local! {
    static GUI_THREAD_STATE: RefCell<GuiThreadState> = RefCell::new(GuiThreadState::new());
}

/// RAII guard that always resets the process-global XEmbed parent id to `0`
/// once `MainWindow::new()` returns or unwinds on the GUI thread.
struct EmbedTargetResetGuard;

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

struct QueueState {
    jobs: VecDeque<GuiWorkerJob>,
    event_loop_active: bool,
    shutdown: bool,
}

struct JobQueue {
    state: Mutex<QueueState>,
    wake: Condvar,
}

impl JobQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState {
                jobs: VecDeque::new(),
                event_loop_active: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn enqueue(&self, job: GuiWorkerJob) -> Result<(), &'static str> {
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

    fn pop_next_blocking(&self) -> Option<GuiWorkerJob> {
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

    fn drain_all(&self) -> Vec<GuiWorkerJob> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.jobs.drain(..).collect()
    }

    fn set_event_loop_active(&self, active: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.event_loop_active = active;
    }

    fn mark_shutdown_and_clear_event_loop(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.event_loop_active = false;
        state.shutdown = true;
    }

    fn has_pending(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.jobs.is_empty()
    }
}

struct SharedGuiWorkerState {
    queue: Arc<JobQueue>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Records that a `NamEntry` has been loaded in this process.
pub(crate) fn entry_loaded() {
    ACTIVE_ENTRIES.fetch_add(1, Ordering::AcqRel);
}

/// Records that a `NamEntry` is being dropped; shuts down the shared GUI
/// worker when the last entry unloads.
pub(crate) fn entry_unloaded() {
    let prev = ACTIVE_ENTRIES.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
        Some(n.saturating_sub(1))
    });
    // In production, dropping the last entry always shuts down the shared
    // worker (closing any open windows before leaving the loop) so no
    // `nam-slint-gui` thread outlives `dlclose()`.
    #[cfg(not(test))]
    if prev == Ok(1) {
        shutdown_shared_worker();
    }
    // In unit test binaries, every test shares one process and Slint 1.19
    // forbids re-initializing its event loop after exit. Shutting down the
    // shared worker when an unrelated test drops its last `NamEntry` would
    // permanently break later GUI worker tests in the same process.
    #[cfg(test)]
    let _ = prev;
}

/// Ensures the process-shared `nam-slint-gui` thread is running and returns
/// its job queue.
fn ensure_shared_worker() -> Result<Arc<JobQueue>, &'static str> {
    let mut guard = SHARED_GUI_WORKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if EVENT_LOOP_EVER_EXITED.load(Ordering::Acquire) {
        return Err(
            "the Slint GUI event loop was already shut down in this process \
             (re-init without dlclose is not supported by Slint 1.19)",
        );
    }
    if let Some(worker) = guard.as_ref() {
        if worker.handle.as_ref().is_none_or(|h| !h.is_finished()) {
            return Ok(Arc::clone(&worker.queue));
        }
        return Err("the shared GUI worker thread has exited unexpectedly");
    }
    let queue = Arc::new(JobQueue::new());
    let worker_queue = Arc::clone(&queue);
    let handle = std::thread::Builder::new()
        .name("nam-slint-gui".to_string())
        .spawn(move || worker_main(worker_queue))
        .map_err(|_| "failed to spawn the shared GUI worker thread")?;
    *guard = Some(SharedGuiWorkerState {
        queue: Arc::clone(&queue),
        handle: Some(handle),
    });
    Ok(queue)
}

/// Shuts down the shared worker if it is currently running, using a bounded
/// join with a `nam-gui-reaper` fallback so teardown can never hang.
#[cfg(not(test))]
fn shutdown_shared_worker() {
    let worker = {
        let mut guard = SHARED_GUI_WORKER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.take()
    };
    let Some(mut worker) = worker else {
        return;
    };
    let _ = worker.queue.enqueue(GuiWorkerJob::Shutdown);
    if let Some(handle) = worker.handle.take() {
        let deadline = Instant::now() + TEARDOWN_JOIN_TIMEOUT;
        while Instant::now() < deadline {
            if handle.is_finished() {
                let _ = handle.join();
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        log::warn!(
            "NAM-Plug: shared GUI worker thread did not exit within {:?} — \
             handing it to the reaper",
            TEARDOWN_JOIN_TIMEOUT
        );
        let _ = std::thread::Builder::new()
            .name("nam-gui-reaper".to_string())
            .spawn(move || {
                let _ = handle.join();
            });
    }
}

/// Pre-warms the Slint/winit platform on the shared GUI worker thread without
/// creating a window (fire-and-forget).
pub(crate) fn warm_up(force_x11: bool) {
    match ensure_shared_worker() {
        Ok(queue) => {
            let _ = queue.enqueue(GuiWorkerJob::WarmUp { force_x11 });
        }
        Err(msg) => {
            log::debug!("NAM-Plug: shared GUI worker pre-warm skipped: {msg}");
        }
    }
}

/// Queues a window generation on the shared GUI worker and waits (bounded) for
/// creation feedback.
pub(crate) fn open_window(job: GuiWindowJob) -> Result<slint::Weak<MainWindow>, &'static str> {
    let started = Instant::now();
    let queue = ensure_shared_worker()?;
    let (reply, rx) = mpsc::channel();
    queue.enqueue(GuiWorkerJob::OpenWindow { job, reply })?;
    let outcome = rx.recv_timeout(OPEN_WINDOW_TIMEOUT);
    let elapsed_ms = started.elapsed().as_millis();
    match outcome {
        Ok(result) => {
            log::info!("NAM-Plug: GUI open_window completed in {elapsed_ms} ms");
            result
        }
        Err(_) => {
            log::warn!(
                "NAM-Plug: GUI open_window timed out after {elapsed_ms} ms \
                 (host main thread was blocked for this long)"
            );
            Err("GUI window creation timed out")
        }
    }
}

/// Closes a single window generation on the shared GUI worker (bounded wait).
///
/// Never calls `slint::quit_event_loop()`, so other open windows keep running.
pub(crate) fn close_window(gen_id: WindowGenId) {
    let queue = {
        let guard = SHARED_GUI_WORKER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map(|w| Arc::clone(&w.queue))
    };
    let Some(queue) = queue else {
        return;
    };
    let (ack, rx) = mpsc::channel();
    if queue
        .enqueue(GuiWorkerJob::CloseWindow { gen_id, ack })
        .is_err()
    {
        return;
    }
    if rx.recv_timeout(TEARDOWN_JOIN_TIMEOUT).is_err() {
        log::warn!(
            "NAM-Plug: CloseWindow({gen_id:?}) timed out after {:?} \
             (alive_fence guards any residual callbacks)",
            TEARDOWN_JOIN_TIMEOUT
        );
    }
}

/// Returns whether the shared GUI worker currently has a live handle.
#[cfg(test)]
pub(crate) fn is_worker_running_for_test() -> bool {
    let guard = SHARED_GUI_WORKER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.is_some()
}

/// Returns the number of currently registered windows across the process.
#[cfg(test)]
pub(crate) fn open_window_count() -> usize {
    OPEN_WINDOW_COUNT.load(Ordering::Acquire)
}

/// Enqueues a job directly (used by unit tests).
#[cfg(test)]
pub(crate) fn enqueue_for_test(job: GuiWorkerJob) -> Result<(), &'static str> {
    let queue = ensure_shared_worker()?;
    queue.enqueue(job)
}

/// RAII guard that runs when `worker_main` exits (normally or via unwind).
///
/// Marks the queue shut down so future `enqueue()` calls fail immediately
/// instead of blocking until timeout, clears `SHARED_GUI_WORKER` when it still
/// points to this queue, and records `EVENT_LOOP_EVER_EXITED` once Slint's
/// event loop has been entered.
struct WorkerExitGuard {
    queue: Arc<JobQueue>,
    event_loop_entered: bool,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.queue.mark_shutdown_and_clear_event_loop();
        if self.event_loop_entered {
            EVENT_LOOP_EVER_EXITED.store(true, Ordering::Release);
        }
        let mut guard = SHARED_GUI_WORKER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .as_ref()
            .is_some_and(|w| Arc::ptr_eq(&w.queue, &self.queue))
        {
            *guard = None;
        }
    }
}

/// Entry point of the single process-shared `nam-slint-gui` thread.
fn worker_main(queue: Arc<JobQueue>) {
    let mut exit_guard = WorkerExitGuard {
        queue: Arc::clone(&queue),
        event_loop_entered: false,
    };
    GUI_THREAD_STATE.with(|cell| {
        cell.borrow_mut().queue = Some(Arc::clone(&queue));
    });

    // Phase 1: process jobs until either the Slint platform initializes (we
    // then transition into `run_event_loop_until_quit()`) or `Shutdown` arrives
    // (e.g., headless CI without a display server).
    while let Some(job) = queue.pop_next_blocking() {
        dispatch_contained(job);

        let (platform_ready, shutdown_requested) = GUI_THREAD_STATE.with(|cell| {
            let state = cell.borrow();
            (state.platform_ready, state.shutdown_requested)
        });
        if shutdown_requested {
            break;
        }
        if platform_ready {
            // Drain any jobs queued before flipping `event_loop_active`.
            drain_jobs_on_gui_thread();
            let shutdown_after_drain =
                GUI_THREAD_STATE.with(|cell| cell.borrow().shutdown_requested);
            if shutdown_after_drain {
                break;
            }

            queue.set_event_loop_active(true);
            exit_guard.event_loop_entered = true;
            if queue.has_pending() {
                drain_jobs_on_gui_thread();
            }
            let shutdown_now = GUI_THREAD_STATE.with(|cell| cell.borrow().shutdown_requested);
            if !shutdown_now {
                let loop_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _suppress =
                        neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
                    let _ = slint::run_event_loop_until_quit();
                }));
                if loop_result.is_err() {
                    log::warn!("NAM-Plug: contained GUI backend panic in shared event loop");
                }
            }
            queue.set_event_loop_active(false);
            EVENT_LOOP_EVER_EXITED.store(true, Ordering::Release);
            break;
        }
    }

    // Final safety cleanup: ensure no windows remain in thread-local storage.
    close_all_windows_on_gui_thread();
    GUI_THREAD_STATE.with(|cell| {
        cell.borrow_mut().queue = None;
    });
    log::debug!("NAM-Plug: shared GUI worker exiting");
}

/// Drains all queued jobs on the `nam-slint-gui` thread.
fn drain_jobs_on_gui_thread() {
    let queue = GUI_THREAD_STATE.with(|cell| cell.borrow().queue.clone());
    let Some(queue) = queue else {
        return;
    };
    for job in queue.drain_all() {
        dispatch_contained(job);
    }
}

/// Dispatches a single job under a `catch_unwind` containment barrier so one
/// generation's backend panic never kills the shared worker or sibling windows.
fn dispatch_contained(job: GuiWorkerJob) {
    let contained = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        process_worker_job(job);
    }));
    if contained.is_err() {
        log::warn!("NAM-Plug: contained GUI backend panic in shared worker dispatch");
    }
}

/// Executes one command on the `nam-slint-gui` thread.
fn process_worker_job(job: GuiWorkerJob) {
    match job {
        GuiWorkerJob::WarmUp { force_x11 } => {
            warm_up_backend(force_x11);
        }
        GuiWorkerJob::OpenWindow { job, reply } => {
            open_window_on_gui_thread(job, reply);
        }
        GuiWorkerJob::CloseWindow { gen_id, ack } => {
            close_window_on_gui_thread(gen_id);
            let _ = ack.send(());
        }
        #[cfg(not(test))]
        GuiWorkerJob::Shutdown => {
            shutdown_on_gui_thread();
        }
        #[cfg(test)]
        GuiWorkerJob::PanicProbe { gen_id } => {
            let _suppress =
                neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread(
                );
            panic!("test panic inside shared GUI worker for {gen_id:?}");
        }
        #[cfg(test)]
        GuiWorkerJob::LivenessProbe { reply } => {
            let _ = reply.send(());
        }
    }
}

/// Initializes the Slint/winit platform on the shared worker thread without
/// creating a window and records `platform_ready`.
fn warm_up_backend(force_x11: bool) {
    let started = Instant::now();
    match x11_embed::ensure_backend_on_gui_thread(force_x11) {
        Ok(()) => {
            GUI_THREAD_STATE.with(|cell| cell.borrow_mut().platform_ready = true);
            log::info!(
                "NAM-Plug: Slint platform pre-warmed in {} ms (force_x11={force_x11})",
                started.elapsed().as_millis()
            );
        }
        Err(msg) => log::debug!(
            "NAM-Plug: Slint platform pre-warm unavailable after {} ms: {msg}",
            started.elapsed().as_millis()
        ),
    }
}

/// Creates, registers, and shows one window generation serially on the shared
/// GUI thread.
fn open_window_on_gui_thread(
    job: GuiWindowJob,
    reply: mpsc::Sender<Result<slint::Weak<MainWindow>, &'static str>>,
) {
    if let Err(msg) = x11_embed::ensure_backend_on_gui_thread(job.force_x11) {
        log::warn!("NAM-Plug: GUI backend unavailable: {msg}");
        let _ = reply.send(Err(msg));
        return;
    }
    GUI_THREAD_STATE.with(|cell| cell.borrow_mut().platform_ready = true);

    if job.embed_parent != 0
        && let Err(msg) = x11_embed::check_embedded_allowed()
    {
        log::warn!("NAM-Plug: embedded X11 rejected on shared worker: {msg}");
        let _ = reply.send(Err(msg));
        return;
    }

    // Set the embed target serially on this single thread and always restore
    // it to `0` immediately after `MainWindow::new()` returns or unwinds.
    x11_embed::set_embed_target_for_creation(job.embed_parent);
    let _reset_guard = EmbedTargetResetGuard;
    let window = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(MainWindow::new)) {
        Ok(Ok(w)) => w,
        Ok(Err(err)) => {
            log::error!("NAM-Plug: failed to create Slint MainWindow: {err}");
            let _ = reply.send(Err("Failed to create Slint MainWindow"));
            return;
        }
        Err(_) => {
            log::error!("NAM-Plug: panic while creating Slint MainWindow");
            let _ = reply.send(Err("Panic while creating Slint MainWindow"));
            return;
        }
    };
    drop(_reset_guard);

    let weak = window.as_weak();
    let shared_close_notify = Arc::clone(&job.shared_arc);
    let host_close = job.host;
    window.window().on_close_requested(move || {
        shared_close_notify
            .cold
            .gui_user_closed
            .store(true, Ordering::Release);
        log::debug!("NAM-Plug: GUI user closed");
        shared_close_notify.cold.host_call_quiescence.host_call(|| {
            // SAFETY: executed inside the `host_call` window, which refuses
            // entry once `alive_fence` is lowered.
            let host_static = unsafe { host_close.as_static() };
            if let Some(gui_host) = host_static.get_extension::<clack_extensions::gui::HostGui>() {
                gui_host.closed(&host_static, false);
            }
            host_static.request_callback();
        });
        slint::CloseRequestResponse::HideWindow
    });

    let view_model = SlintViewModel::new(
        window.clone_strong(),
        job.shared_arc,
        Some(job.host),
        &job.backend_text,
    );

    // Register the window *before* `show()` and *before* replying to the
    // caller so a re-entrant `CloseWindow` pumped during `show()` or issued
    // immediately after `open_window()` returns can never miss this entry.
    GUI_THREAD_STATE.with(|cell| {
        let prev = cell.borrow_mut().windows.insert(
            job.gen_id,
            ActiveWindow {
                window: window.clone_strong(),
                view_model: Some(view_model),
            },
        );
        if let Some(replaced) = prev {
            teardown_active_window(replaced);
        } else {
            OPEN_WINDOW_COUNT.fetch_add(1, Ordering::AcqRel);
        }
    });

    let show_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _suppress =
            neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
        if let Err(e) = window.show() {
            log::error!("NAM-Plug: failed to show Slint window: {e}");
        }
    }));
    if show_result.is_err() {
        log::warn!("NAM-Plug: contained GUI backend panic during window show");
    }

    if reply.send(Ok(weak)).is_err() {
        log::warn!("NAM-Plug: GUI open request dropped before window ready");
        close_window_on_gui_thread(job.gen_id);
    }
}

/// Removes and tears down a single window generation without quitting the
/// shared event loop.
fn close_window_on_gui_thread(gen_id: WindowGenId) {
    let entry = GUI_THREAD_STATE.with(|cell| cell.borrow_mut().windows.remove(&gen_id));
    if let Some(active) = entry {
        OPEN_WINDOW_COUNT.fetch_sub(1, Ordering::AcqRel);
        teardown_active_window(active);
    }
}

/// Drops a window's view-model, hides the native window, and drops the window
/// inside `catch_unwind` with panic-report suppression (guards against X11
/// `BadWindow` teardown panics when a host already destroyed the parent).
fn teardown_active_window(mut active: ActiveWindow) {
    let teardown_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _suppress =
            neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
        drop(active.view_model.take());
        let _ = active.window.window().hide();
        drop(active.window);
    }));
    if teardown_result.is_err() {
        log::warn!("NAM-Plug: contained GUI backend panic during window teardown");
    }
}

/// Tears down every window still registered on the GUI thread.
fn close_all_windows_on_gui_thread() {
    let entries: Vec<ActiveWindow> = GUI_THREAD_STATE.with(|cell| {
        cell.borrow_mut()
            .windows
            .drain()
            .map(|(_, active)| active)
            .collect()
    });
    if !entries.is_empty() {
        OPEN_WINDOW_COUNT.fetch_sub(
            entries.len().min(OPEN_WINDOW_COUNT.load(Ordering::Acquire)),
            Ordering::AcqRel,
        );
    }
    for active in entries {
        teardown_active_window(active);
    }
}

/// Handles `Shutdown`: tears down all remaining windows and quits the shared
/// Slint event loop.
#[cfg(not(test))]
fn shutdown_on_gui_thread() {
    let platform_ready = GUI_THREAD_STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.shutdown_requested = true;
        state.platform_ready
    });
    close_all_windows_on_gui_thread();
    if platform_ready {
        let _ = slint::quit_event_loop();
    }
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;
