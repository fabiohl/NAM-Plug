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
//!   windows, calling `slint::quit_event_loop()` and joining the worker thread
//!   before returning (logging a warning if it exceeds `TEARDOWN_JOIN_TIMEOUT`)
//!   so no plugin thread outlives `dlclose()`.
//!
//! Known Slint 1.19 limitation: once the process-global event loop has been
//! torn down on `deinit()`, re-initializing the platform in the same process
//! without an intervening `dlclose()` is not supported by Slint. In that case
//! `open_window()` returns an honest error instead of panicking or hanging.

mod jobs;
mod lifecycle;
mod thread;

pub(crate) use jobs::*;
pub(crate) use lifecycle::*;

#[cfg(test)]
use crate::clap::gui::x11_embed;
#[cfg(test)]
use crate::clap::plugin::GuiSharedState;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::sync::{Arc, Mutex, mpsc};
#[cfg(test)]
use std::time::{Duration, Instant};
#[cfg(test)]
use thread::WorkerExitGuard;

#[cfg(test)]
#[path = "worker_test.rs"]
mod tests;

/// Serializes tests that open real windows or assert the process-global
/// `OPEN_WINDOW_COUNT` on the shared GUI worker thread.
#[cfg(test)]
static WORKER_WINDOW_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Acquires the process-global lock for tests that touch shared GUI windows.
#[cfg(test)]
pub(crate) fn lock_worker_window_test() -> std::sync::MutexGuard<'static, ()> {
    WORKER_WINDOW_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
