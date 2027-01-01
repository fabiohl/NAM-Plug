// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::gui::{MainWindow, SlintViewModel, x11_embed};
use slint::ComponentHandle;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Instant;

use super::jobs::*;

/// RAII guard that runs when `worker_main` exits (normally or via unwind).
///
/// Marks the queue shut down so future `enqueue()` calls fail immediately
/// instead of blocking until timeout, clears `SHARED_GUI_WORKER` when it still
/// points to this queue, and records `EVENT_LOOP_EVER_EXITED` once Slint's
/// event loop has been entered.
pub(crate) struct WorkerExitGuard {
    pub(crate) queue: Arc<JobQueue>,
    pub(crate) event_loop_entered: bool,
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
pub(crate) fn worker_main(queue: Arc<JobQueue>) {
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
pub(crate) fn drain_jobs_on_gui_thread() {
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
pub(crate) fn dispatch_contained(job: GuiWorkerJob) {
    let contained = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        process_worker_job(job);
    }));
    if contained.is_err() {
        log::warn!("NAM-Plug: contained GUI backend panic in shared worker dispatch");
    }
}

/// Executes one command on the `nam-slint-gui` thread.
pub(crate) fn process_worker_job(job: GuiWorkerJob) {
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
pub(crate) fn warm_up_backend(force_x11: bool) {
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
pub(crate) fn open_window_on_gui_thread(
    job: GuiWindowJob,
    reply: mpsc::Sender<Result<slint::Weak<MainWindow>, &'static str>>,
) {
    if job.cancelled.load(Ordering::Acquire) {
        log::debug!(
            "NAM-Plug: GUI open request {:?} cancelled before backend init",
            job.gen_id
        );
        return;
    }
    if let Err(msg) = x11_embed::ensure_backend_on_gui_thread(job.force_x11) {
        log::warn!("NAM-Plug: GUI backend unavailable: {msg}");
        let _ = reply.send(Err(msg));
        return;
    }
    GUI_THREAD_STATE.with(|cell| cell.borrow_mut().platform_ready = true);

    if job.cancelled.load(Ordering::Acquire) {
        log::debug!(
            "NAM-Plug: GUI open request {:?} cancelled before window creation",
            job.gen_id
        );
        return;
    }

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

    if !show_registered_window(&window) {
        // The generation is rolled back alone: siblings stay registered and the
        // shared event loop keeps running.
        close_window_on_gui_thread(job.gen_id);
        let _ = reply.send(Err("Failed to show Slint window"));
        return;
    }

    if job.cancelled.load(Ordering::Acquire) || reply.send(Ok(weak)).is_err() {
        log::warn!("NAM-Plug: GUI open request cancelled or dropped before window ready");
        close_window_on_gui_thread(job.gen_id);
    }
}

/// Shows an already registered window, containing both `show()` errors and
/// backend panics. Returns `false` when the window did not become visible.
fn show_registered_window(window: &MainWindow) -> bool {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _suppress =
            neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
        #[cfg(test)]
        match TEST_SHOW_FAULT.swap(0, Ordering::AcqRel) {
            1 => return Err(slint::PlatformError::Other("injected show failure".into())),
            2 => panic!("injected show panic"),
            _ => {}
        }
        window.show()
    }));
    match outcome {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            log::error!("NAM-Plug: failed to show Slint window: {e}");
            false
        }
        Err(_) => {
            log::warn!("NAM-Plug: contained GUI backend panic during window show");
            false
        }
    }
}

/// Test-only fault for the next `show()`: `1` returns an error, `2` panics,
/// `0` (default) runs the real `show()`. Consumed once.
#[cfg(test)]
pub(crate) static TEST_SHOW_FAULT: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// Removes and tears down a single window generation without quitting the
/// shared event loop.
pub(crate) fn close_window_on_gui_thread(gen_id: WindowGenId) {
    let entry = GUI_THREAD_STATE.with(|cell| cell.borrow_mut().windows.remove(&gen_id));
    if let Some(active) = entry {
        OPEN_WINDOW_COUNT.fetch_sub(1, Ordering::AcqRel);
        teardown_active_window(active);
    }
}

/// Drops a window's view-model, hides the native window, and drops the window
/// inside `catch_unwind` with panic-report suppression (guards against X11
/// `BadWindow` teardown panics when a host already destroyed the parent).
pub(crate) fn teardown_active_window(mut active: ActiveWindow) {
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
pub(crate) fn close_all_windows_on_gui_thread() {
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
pub(crate) fn shutdown_on_gui_thread() {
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
