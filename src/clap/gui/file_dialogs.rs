// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use crate::clap::gui::GuiHostBridge;
use crate::clap::gui::dialog_state::{self, DialogSharedState, IrDialogSharedState};
use crate::clap::plugin::lock::lock_cold;
use crate::clap::plugin::quiescence::HostCallQuiescence;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Spawns a model file-picker dialog in a background thread.
///
/// The OS picker (`rfd::FileDialog::pick_file`) is blocking and exposes no
/// programmatic cancellation or deadline: this function does **not** enforce a
/// timeout. When the picker completes (selected or cancelled by the user), it
/// sets `pending_model` and calls `host_static.request_callback()` so
/// `housekeeping()` clears `ui_dialog_open`/`ui_loading`.
///
/// Teardown safety: if the plugin is destroyed while the picker is open (`alive_fence`
/// drops), the outcome is **discarded**: the path is never written to
/// `pending_model` and the host is never notified — `request_callback` on a
/// destroyed instance would be a use-after-free in the host event loop.
///
/// Returns the thread handle so the main thread can join it on teardown (or pin
/// the module with `RTLD_NODELETE` if an OS portal refuses to exit).
pub(crate) fn spawn_file_dialog(
    state: Arc<DialogSharedState>,
    host: GuiHostBridge,
    alive_fence: Arc<AtomicBool>,
    quiescence: Arc<HostCallQuiescence>,
) -> std::thread::JoinHandle<()> {
    spawn_file_dialog_inner(
        state,
        alive_fence,
        {
            || {
                rfd::FileDialog::new()
                    .add_filter("NAM Model", &["nam", "namb"])
                    .pick_file()
            }
        },
        move || {
            crate::clap::plugin::quiescence::host_call(&quiescence, || {
                // SAFETY: created inside the `host_call` window, which refuses
                // entry once `alive_fence` is lowered at plugin teardown.
                unsafe { host.as_static() }.request_callback();
            });
        },
    )
}

/// Testable core of [`spawn_file_dialog`]: the picker and the host
/// notification are injected so a fake picker can complete the dialog after
/// the fence is lowered (Teardown safety criterion: zero `request_callback` observed,
/// zero path written to `pending_model`).
fn spawn_file_dialog_inner(
    state: Arc<DialogSharedState>,
    alive_fence: Arc<AtomicBool>,
    picker: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    notify_host: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let path_opt = picker();

        complete_dialog(
            &state.pending_model,
            &state.active,
            &alive_fence,
            path_opt,
            dialog_state::dialog_cancelled_sentinel(),
            notify_host,
        );
    })
}

/// Spawns an IR file-picker dialog in a background thread.
///
/// Same outcome guarantees as `spawn_file_dialog` (including the teardown safety fence
/// discard: `pending_ir` is never written and the host is never notified
/// after the plugin is destroyed).
pub(crate) fn spawn_ir_file_dialog(
    state: Arc<IrDialogSharedState>,
    host: GuiHostBridge,
    alive_fence: Arc<AtomicBool>,
    quiescence: Arc<HostCallQuiescence>,
) -> std::thread::JoinHandle<()> {
    spawn_ir_file_dialog_inner(
        state,
        alive_fence,
        {
            || {
                rfd::FileDialog::new()
                    .add_filter("Cabinet (.wav IR / .nam / .namb)", &["wav", "nam", "namb"])
                    .pick_file()
            }
        },
        move || {
            crate::clap::plugin::quiescence::host_call(&quiescence, || {
                // SAFETY: created inside the `host_call` window, which refuses
                // entry once `alive_fence` is lowered at plugin teardown.
                unsafe { host.as_static() }.request_callback();
            });
        },
    )
}

/// Testable core of [`spawn_ir_file_dialog`]; see [`spawn_file_dialog_inner`].
fn spawn_ir_file_dialog_inner(
    state: Arc<IrDialogSharedState>,
    alive_fence: Arc<AtomicBool>,
    picker: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    notify_host: impl FnOnce() + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let path_opt = picker();

        complete_dialog(
            &state.pending_ir,
            &state.active,
            &alive_fence,
            path_opt,
            dialog_state::dialog_cancelled_sentinel(),
            notify_host,
        );
    })
}

/// Single source of truth for the dialog-completion protocol, shared by
/// the model and IR pickers (one copy of the teardown-safety logic — a fix
/// here applies to both dialogs).
///
/// While the alive fence is up, the outcome is written to the pending slot;
/// with the fence down (plugin destroyed while the picker was open) the
/// outcome is discarded entirely. The host is notified only if the fence is
/// STILL up immediately before the call — the re-check closes the
/// check-then-act window (the fence may drop between the outcome handling
/// and `request_callback`, which would dispatch to a destroyed instance).
fn complete_dialog(
    pending: &std::sync::Mutex<Option<PathBuf>>,
    active: &AtomicBool,
    alive_fence: &AtomicBool,
    outcome: Option<PathBuf>,
    sentinel_cancel: PathBuf,
    notify_host: impl FnOnce(),
) {
    // Teardown safety: the plugin instance may have been destroyed while the picker
    // was open. Lower the fence ⇒ discard the outcome entirely: no write to
    // the pending slot and no `request_callback`.
    if !alive_fence.load(Ordering::Acquire) {
        log::debug!("NAM-Plug: file dialog completed after teardown — outcome discarded");
        active.store(false, Ordering::Release);
        return;
    }

    match outcome {
        Some(path) => *lock_cold(pending, "dialog_pending_model") = Some(path),
        None => *lock_cold(pending, "dialog_pending_model") = Some(sentinel_cancel),
    }

    active.store(false, Ordering::Release);
    // Fence re-check immediately before the host call: the fence may have
    // dropped while the outcome was being written (TOCTOU closure).
    if alive_fence.load(Ordering::Acquire) {
        notify_host();
    }
}

#[cfg(test)]
#[path = "file_dialogs_test.rs"]
mod file_dialogs_test;
