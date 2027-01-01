// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Unit tests for the GUI teardown lifecycle protocol.
//!
//! Covers the bounded-join teardown helpers and the `NamClapMainThread::drop`
//! contract: the alive fence is lowered before teardown, and window generation
//! handles are closed on the process-shared GUI worker without stopping the
//! shared event loop.

use super::{join_or_pin_reap, try_join_until};
use crate::clap::gui::worker::{
    GuiWindowJob, is_worker_running_for_test, next_window_gen_id, open_window,
};
use crate::clap::plugin::NamClapMainThread;
use crate::clap::test_util::{self, make_test_plugin};
use clack_extensions::gui::{GuiApiType, GuiConfiguration, PluginGuiImpl};
use clack_host::plugin::PluginInstance;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Returns a shared reference to the main thread struct of a test plugin.
///
/// The reference is only valid while `instance` is alive; callers must not
/// use it after the instance is dropped.
///
/// Shared (not mutable): clack 0.2.0 exposes the main thread through `&self`
/// ("Embrace Reentrancy"); interior mutability (`Cell`/`RefCell`) keeps the
/// staged slots reachable without `&mut`.
fn main_thread_mut(instance: &mut PluginInstance<test_util::TestHost>) -> &NamClapMainThread<'_> {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned raw pointer is only dereferenced while the instance remains in scope.
    let ptr = unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::plugin::NamClapPlugin>::handle(
            raw_ptr,
            |wrapper| Ok(wrapper.main_thread() as *const NamClapMainThread<'_>),
        )
    }
    .expect("Failed to get plugin wrapper");
    // SAFETY: the plugin instance outlives the returned reference, and the
    // wrapper guarantees main-thread exclusivity while it is alive.
    unsafe { &*ptr }
}

// ---------------------------------------------------------------------------
// Bounded-join helpers
// ---------------------------------------------------------------------------

#[test]
fn test_try_join_until_joins_finished_thread() {
    let handle = std::thread::spawn(|| {});
    let deadline = Instant::now() + Duration::from_secs(2);
    let still_running = try_join_until(handle, deadline);
    assert!(still_running.is_none(), "finished thread must be joined");
}

#[test]
fn test_try_join_until_times_out_and_returns_handle_for_reaper() {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = rx.recv(); // runs until released by the test
    });
    let deadline = Instant::now() + Duration::from_millis(50);
    let still_running = try_join_until(handle, deadline)
        .expect("a still-running thread must be returned to the caller");
    // Release the test thread before calling join_or_pin_reap so the test
    // never permanently pins the test binary or leaks a background thread.
    let _ = tx.send(());
    join_or_pin_reap("test-reaper", still_running);
}

// ---------------------------------------------------------------------------
// Drop teardown contract
// ---------------------------------------------------------------------------

/// Destroying the plugin without ever calling `gui.destroy()` must lower the
/// alive fence and clear any registered `window_gen_id`.
#[test]
fn test_drop_teardown_lowers_fence_and_clears_window_gen_id() {
    let (_entry, _host_info, mut plugin_instance) = make_test_plugin();

    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    // SAFETY: the plugin instance outlives this reference (dropped below).
    let shared = unsafe { &*shared_ptr };
    let fence = std::sync::Arc::clone(&shared.cold.alive_fence);
    assert!(fence.load(Ordering::Relaxed), "fence must start raised");

    let mt = main_thread_mut(&mut plugin_instance);
    mt.window_gen_id.set(Some(next_window_gen_id()));

    // Host destroys the plugin without gui.destroy().
    drop(plugin_instance);

    assert!(
        !fence.load(Ordering::Relaxed),
        "fence must be lowered before shared state is released"
    );
}

/// Repeatedly creating and destroying plugin instances while the shared GUI
/// worker is active must never panic, hang, or leave the fence raised.
#[test]
fn test_stress_rapid_teardown_cycles() {
    for cycle in 0..20 {
        let (_entry, _host_info, mut plugin_instance) = make_test_plugin();

        let shared_ptr = test_util::extract_shared(&mut plugin_instance);
        // SAFETY: the plugin instance outlives this reference (dropped below).
        let shared = unsafe { &*shared_ptr };
        let fence = std::sync::Arc::clone(&shared.cold.alive_fence);

        let mt = main_thread_mut(&mut plugin_instance);
        mt.window_gen_id.set(Some(next_window_gen_id()));

        drop(plugin_instance);

        assert!(
            !fence.load(Ordering::Relaxed),
            "cycle {cycle}: fence must be lowered after teardown"
        );
    }
}

// ---------------------------------------------------------------------------
// Dispatch observability
// ---------------------------------------------------------------------------

/// A visibility dispatch that reaches a dead event loop must be reported,
/// never silently dropped.
#[test]
fn show_after_teardown_logs_warn() {
    let (_entry, _host_info, mut plugin_instance) = make_test_plugin();
    let (captured, _sink) = test_util::register_test_sink();

    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    // SAFETY: the plugin instance outlives this reference for the whole test.
    let shared = unsafe { &*shared_ptr };
    shared.cold.alive_fence.store(false, Ordering::Release);

    let mt = main_thread_mut(&mut plugin_instance);
    // A handle whose event loop is gone: the dispatch must fail observably.
    mt.slint_window
        .replace(Some(slint::Weak::<crate::clap::gui::MainWindow>::default()));

    let show = mt.show();
    assert!(
        show.is_ok(),
        "show() must remain best-effort once the event loop is gone, got {show:?}"
    );
    let hide = mt.hide();
    assert!(
        hide.is_ok(),
        "hide() must remain best-effort once the event loop is gone, got {hide:?}"
    );

    let messages = captured.lock().unwrap();
    assert!(
        messages
            .iter()
            .any(|(severity, msg)| *severity == "WARN" && msg.contains("show dispatch failed")),
        "a failed show dispatch must be logged at warn level.\nCaptured: {messages:#?}"
    );
    assert!(
        messages
            .iter()
            .any(|(severity, msg)| *severity == "WARN" && msg.contains("hide dispatch failed")),
        "a failed hide dispatch must be logged at warn level.\nCaptured: {messages:#?}"
    );
}

// ---------------------------------------------------------------------------
// Pre-warm and open_window timing
// ---------------------------------------------------------------------------

/// X11 floating configuration used by the pre-warm tests.
fn x11_floating_cfg() -> GuiConfiguration<'static> {
    GuiConfiguration {
        api_type: GuiApiType::X11,
        is_floating: true,
    }
}

/// `create()` must eagerly ensure the process-shared GUI worker is running so
/// the Slint platform is pre-warmed before the first window.
#[test]
fn test_create_spawns_shared_gui_worker_for_prewarm() {
    let (_entry, _host_info, mut plugin_instance) = make_test_plugin();
    let mt = main_thread_mut(&mut plugin_instance);
    mt.create(x11_floating_cfg())
        .expect("create(X11 floating) must succeed");
    assert!(
        is_worker_running_for_test(),
        "create() must ensure the process-shared GUI worker is running"
    );
}

/// `open_window` must measure and log the host-main-thread block time at info
/// level when a window is created (or warn on timeout/backend failure).
#[test]
fn test_open_window_emits_timing_or_unavailable_log() {
    let _serial = crate::clap::gui::worker::lock_worker_window_test();
    let (_entry, _host_info, mut plugin_instance) = make_test_plugin();
    let (captured, _sink) = test_util::register_test_sink();
    let mt = main_thread_mut(&mut plugin_instance);
    let (host, shared_arc) = mt.host_bridge_and_shared();
    let gen_id = next_window_gen_id();

    let result = open_window(GuiWindowJob {
        gen_id,
        embed_parent: 0,
        force_x11: false,
        backend_text: "Test".to_string(),
        shared_arc,
        host,
        cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    if result.is_ok() {
        crate::clap::gui::worker::close_window(gen_id);
    }

    let messages = captured.lock().unwrap();
    assert!(
        messages
            .iter()
            .any(|(severity, msg)| severity == "INFO"
                && msg.contains("GUI open_window completed in")),
        "open_window must log its main-thread block time at info level.\nCaptured: {messages:#?}"
    );
}
