// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::gui::MainWindow;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Instant;

use super::jobs::*;
use super::thread::worker_main;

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
pub(crate) fn ensure_shared_worker() -> Result<Arc<JobQueue>, &'static str> {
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
pub(crate) fn shutdown_shared_worker() {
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
            std::thread::sleep(std::time::Duration::from_millis(5));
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
