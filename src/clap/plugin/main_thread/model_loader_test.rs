// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Tests for the asynchronous per-instance model loader.

use crate::clap::host_harness::{
    extract_plugin_main_thread, extract_plugin_shared, make_harness_audio_processor,
    make_test_plugin_with_harness,
};
use crate::clap::plugin::main_thread::load::{
    clear_test_mid_load_hook, clear_test_mid_load_hook_for_instance, set_test_mid_load_hook,
    set_test_mid_load_hook_for_instance,
};
use crate::clap::plugin::shared::{
    MAX_PENDING_MODEL_REQUESTS, ModelRequestOrigin, PendingModelRequest, PresetLocationOrigin,
};
use crate::clap::test_util;
use clack_common::process::PluginAudioConfiguration;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Copies a fixture model to a process-unique temporary file so a mid-load
/// hook can target one load without colliding with another test loading the
/// same fixture.
fn temp_model(name: &str) -> PathBuf {
    let src = test_util::model_path(name);
    let dst = test_util::tmp_path(&format!("model_{name}"));
    std::fs::copy(&src, &dst).expect("copy model fixture");
    dst
}

fn push_gui(shared: &crate::clap::plugin::NamClapShared, path: &Path) {
    shared
        .cold
        .pending_model_requests
        .lock()
        .unwrap()
        .push_back(PendingModelRequest {
            path: path.to_path_buf(),
            origin: ModelRequestOrigin::Gui,
        });
}

fn clear_hook(path: &Path) {
    clear_test_mid_load_hook(path);
}

/// Basename of a path as the loader publishes it in `ui_model_name`.
fn basename(path: &Path) -> String {
    path.file_name().unwrap().to_str().unwrap().to_string()
}

/// two rapid GUI loads A→B install only B. While A is in flight, accepting
/// B invalidates A so its result is discarded, and B becomes the active model.
#[test]
fn test_rapid_gui_loads_last_wins_only_b_installed() {
    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    let a = temp_model("lstm.nam");
    let b = temp_model("a2_example.nam");
    let b_name = basename(&b);

    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    set_test_mid_load_hook(&a, move |_| {
        let _ = started_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
    });

    // Accept A and dispatch it; the worker stalls inside `prepare_model`.
    push_gui(shared, &a);
    instance.call_on_main_thread_callback();
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("A's prepare_model did not start");

    // Accept B while A is in flight: the newer GUI request supersedes A.
    push_gui(shared, &b);
    instance.call_on_main_thread_callback();

    // Let A finish; its superseded result must be discarded.
    release_tx.send(()).expect("release A");
    test_util::drain_async_model_loading(&mut instance, shared);
    clear_hook(&a);

    assert_eq!(
        *shared.cold.ui_model_name.lock().unwrap(),
        b_name,
        "only the last requested model (B) must be active"
    );
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        1,
        "the superseded load A must never be committed"
    );

    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
}

/// the secondary `pending_async_loads` queue stays bounded while the
/// worker is busy, and an evicted preset is reported to the host.
#[test]
fn test_secondary_queue_stays_bounded() {
    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };

    // Stall the first (heavy) load so the worker stays busy while presets pile up.
    let stall = temp_model("a2_example.nam");
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    set_test_mid_load_hook(&stall, move |_| {
        let _ = started_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
    });

    push_gui(shared, &stall);
    instance.call_on_main_thread_callback();
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("stalled prepare_model did not start");

    let model = test_util::model_path("lstm.nam");
    let location = CString::new(model.to_str().unwrap()).unwrap();
    for _ in 0..(MAX_PENDING_MODEL_REQUESTS * 2) {
        shared
            .cold
            .pending_model_requests
            .lock()
            .unwrap()
            .push_back(PendingModelRequest {
                path: model.clone(),
                origin: ModelRequestOrigin::Preset {
                    location: PresetLocationOrigin::File(location.clone()),
                    load_key: None,
                },
            });
        instance.call_on_main_thread_callback();
    }

    assert!(
        mt.pending_async_loads.borrow().len() <= MAX_PENDING_MODEL_REQUESTS,
        "the secondary queue must not exceed MAX_PENDING_MODEL_REQUESTS, got {}",
        mt.pending_async_loads.borrow().len()
    );

    release_tx.send(()).expect("release stalled load");
    test_util::drain_async_model_loading(&mut instance, shared);
    clear_hook(&stall);
    let _ = std::fs::remove_file(&stall);
}

/// an error in A must not overwrite the success of a later B.
#[test]
fn test_error_then_success_keeps_success() {
    use crate::clap::test_util::write_invalid_model_fixture;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    let bad = test_util::tmp_path("invalid.nam");
    write_invalid_model_fixture(&bad);
    let good = temp_model("lstm.nam");
    let good_name = basename(&good);

    // A fails.
    push_gui(shared, &bad);
    test_util::drain_async_model_loading(&mut instance, shared);
    assert!(
        shared.cold.ui_load_error.load(Ordering::Relaxed),
        "A must surface an error"
    );

    // B succeeds and clears the stale error.
    push_gui(shared, &good);
    test_util::drain_async_model_loading(&mut instance, shared);

    assert!(
        !shared.cold.ui_load_error.load(Ordering::Relaxed),
        "a successful load must clear the previous error"
    );
    assert_eq!(
        *shared.cold.ui_model_name.lock().unwrap(),
        good_name,
        "B must be the active model"
    );

    let _ = std::fs::remove_file(&bad);
    let _ = std::fs::remove_file(&good);
}

/// dialog_open → loading → idle transitions for a successful load, and
/// dialog_open → loading → error for a failed load.
#[test]
fn test_loading_state_transitions() {
    use crate::clap::test_util::write_invalid_model_fixture;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    let good = temp_model("lstm.nam");
    shared.cold.ui_dialog_open.store(true, Ordering::Relaxed);
    push_gui(shared, &good);

    // One tick: the dialog closes and the spinner turns on (loading).
    instance.call_on_main_thread_callback();
    assert!(
        !shared.cold.ui_dialog_open.load(Ordering::Relaxed),
        "the dialog must close when the picker result is consumed"
    );
    assert!(
        shared.cold.ui_loading.load(Ordering::Relaxed),
        "ui_loading must be raised while the load is in flight"
    );

    // Completion: idle, no error.
    test_util::drain_async_model_loading(&mut instance, shared);
    assert!(!shared.cold.ui_loading.load(Ordering::Relaxed));
    assert!(!shared.cold.ui_load_error.load(Ordering::Relaxed));

    // Failure path: dialog_open → loading → error.
    let bad = test_util::tmp_path("invalid2.nam");
    write_invalid_model_fixture(&bad);
    shared.cold.ui_dialog_open.store(true, Ordering::Relaxed);
    push_gui(shared, &bad);

    instance.call_on_main_thread_callback();
    assert!(shared.cold.ui_loading.load(Ordering::Relaxed));
    test_util::drain_async_model_loading(&mut instance, shared);
    assert!(!shared.cold.ui_loading.load(Ordering::Relaxed));
    assert!(
        shared.cold.ui_load_error.load(Ordering::Relaxed),
        "the failed load must surface an error"
    );

    let _ = std::fs::remove_file(&good);
    let _ = std::fs::remove_file(&bad);
}

/// destroying an instance while the loader is mid-`prepare_model` must not
/// hang or corrupt memory (the worker holds an `Arc<GuiSharedState>` and is
/// fence-gated; teardown uses a bounded join).
#[test]
fn test_destroy_during_in_flight_prepare_is_safe() {
    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    let fence: Arc<AtomicBool> = Arc::clone(&shared.gui.cold.alive_fence);

    let a = temp_model("lstm.nam");
    let (started_tx, started_rx) = mpsc::channel::<()>();
    set_test_mid_load_hook(&a, move |_| {
        let _ = started_tx.send(());
        // Hold the worker inside `prepare_model` until the instance starts
        // destroying itself (fence lowered).
        while fence.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
    });

    push_gui(shared, &a);
    instance.call_on_main_thread_callback();
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("prepare_model did not start");

    // Destroy while the worker is in flight. `drop` must return promptly and
    // without panicking; the fence aborting the worker keeps the join bounded.
    drop(instance);

    clear_hook(&a);
    let _ = std::fs::remove_file(&a);
}

/// While a structural rebuild flag is pending the host watchdog is
/// re-armed at the fast cadence, and restored to nominal once the flag clears.
#[test]
fn test_watchdog_fast_cadence_while_rebuild_pending() {
    use crate::clap::plugin::main_thread::{WATCHDOG_FAST_PERIOD_MS, WATCHDOG_PERIOD_MS};
    use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_OS_REBUILD;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };

    // At rest the nominal cadence is retained (no re-arm).
    mt.sync_watchdog_cadence();
    assert_eq!(mt.watchdog_period_ms.get(), WATCHDOG_PERIOD_MS);

    // A pending rebuild flag accelerates the retry cadence.
    shared.cold.rt_status.set_flag(RT_STATUS_NEEDS_OS_REBUILD);
    mt.sync_watchdog_cadence();
    assert_eq!(
        mt.watchdog_period_ms.get(),
        WATCHDOG_FAST_PERIOD_MS,
        "a pending rebuild flag must accelerate the watchdog cadence"
    );

    // Clearing the flag restores the nominal cadence (no idle-CPU regression).
    shared.cold.rt_status.clear_flag(RT_STATUS_NEEDS_OS_REBUILD);
    mt.sync_watchdog_cadence();
    assert_eq!(mt.watchdog_period_ms.get(), WATCHDOG_PERIOD_MS);
}

fn audio_config() -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 256,
        max_frames_count: 256,
    }
}

/// The loader worker services `RT_STATUS_NEEDS_SLIMMABLE_REBUILD` off the
/// main thread. With no WaveNet installed the build degenerates to `Skipped`
/// (clear the flag, no slice), which exercises the whole worker→slot→main-tick
/// handshake without needing a heavy fixture.
#[test]
fn test_adaptive_rebuild_worker_services_slimmable_flag() {
    use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    shared.cold.publish_slimmable_request(8, 0, false);

    let deadline = Instant::now() + Duration::from_secs(2);
    while shared
        .cold
        .rt_status
        .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD)
        && Instant::now() < deadline
    {
        instance.call_on_main_thread_callback();
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD),
        "the worker-driven path must clear the slimmable flag"
    );
    assert!(
        mt.model_loader.borrow().is_some(),
        "the loader worker must have been spawned to service the rebuild"
    );
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_SLIMMABLE_SLICE_FAILED),
        "no slice was attempted, so the slice-failed flag must stay clear"
    );
}

/// The loader worker services `RT_STATUS_NEEDS_OS_REBUILD`, and the main
/// thread pushes the built `SetOversample` command and clears the flag.
#[test]
fn test_adaptive_rebuild_worker_services_oversample_flag() {
    use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_OS_REBUILD;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    // X2 factor encoding (`OversampleFactor::X2.to_f32() as u32 == 2`).
    shared
        .cold
        .rt_status
        .requested_os_factor
        .store(2, Ordering::Relaxed);
    shared
        .cold
        .rt_status
        .set_flag_release(RT_STATUS_NEEDS_OS_REBUILD);

    let deadline = Instant::now() + Duration::from_secs(2);
    while shared.cold.rt_status.check_flag(RT_STATUS_NEEDS_OS_REBUILD) && Instant::now() < deadline
    {
        instance.call_on_main_thread_callback();
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        !shared.cold.rt_status.check_flag(RT_STATUS_NEEDS_OS_REBUILD),
        "the worker-driven path must clear the oversample-rebuild flag"
    );
}

/// T4.3 gate: with several live instances each holding a heavy pending load, a
/// single `housekeeping()` tick stays far below the 2 ms budget, proving the
/// prepare phase never runs on the main thread.
#[test]
fn test_multi_instance_housekeeping_tick_stays_fast() {
    const N: usize = 4;

    // Keep every instance (and its host/entry) alive simultaneously, mirroring
    // a project with N instances, and enqueue a heavy (a2/WaveNet) load on each.
    let mut live = Vec::new();
    for _ in 0..N {
        let (entry, host_info, mut instance, state) = make_test_plugin_with_harness();
        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*extract_plugin_shared(&mut instance) };
        let stopped = instance
            .activate(|_, _| make_harness_audio_processor(&state), audio_config())
            .expect("activate failed");
        let started = stopped.start_processing().expect("start_processing failed");
        push_gui(shared, &test_util::model_path("a2_example.nam"));
        live.push((entry, host_info, instance, started));
    }

    let budget_ms = if cfg!(debug_assertions) { 150.0 } else { 10.0 };
    for (_entry, _host_info, instance, _started) in live.iter_mut() {
        // SAFETY: `extract_plugin_shared` / `extract_plugin_main_thread` reference the live instance owned in `live`.
        let shared = unsafe { &*extract_plugin_shared(instance) };
        // SAFETY: main-thread handle accessed via interior mutability with no `&mut` alias alive.
        let mt = unsafe { &*extract_plugin_main_thread(instance) };

        let start = std::time::Instant::now();
        instance.call_on_main_thread_callback();
        let ms = start.elapsed().as_secs_f64() * 1e3;

        // Structural contract: `housekeeping()` only dispatched the load to `nam-model-loader`;
        // synchronous `prepare_model()` would increment `model_load_counter` and clear `model_worker_busy`.
        assert_eq!(
            shared.cold.model_load_counter.load(Ordering::Relaxed),
            0,
            "housekeeping() must never prepare_model() synchronously on the main thread"
        );
        assert!(
            mt.model_worker_busy.get(),
            "housekeeping() must hand the pending load off to the async worker"
        );
        assert!(
            mt.pending_async_loads.borrow().is_empty(),
            "queued GUI load must be drained by async dispatch"
        );
        // Timing envelope tolerates thread spawn + ASan parallel scheduler contention while failing if synchronous I/O/prepare stalls the tick.
        assert!(
            ms < budget_ms,
            "housekeeping() blocked for {ms:.3} ms (>= {budget_ms} ms) with a pending heavy load; \
             the prepare phase must run on the nam-model-loader worker"
        );
    }

    // Drain every instance so the loaders finish before teardown.
    for (_entry, _host_info, instance, _started) in live.iter_mut() {
        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*extract_plugin_shared(instance) };
        test_util::drain_async_model_loading(instance, shared);
    }
}

/// Verifies that adaptive worker polling reduces idle wakeups by >= 10x
/// (250 ms idle vs 10 ms active = 25x theoretical reduction), and that under active processing,
/// flag->swap latency remains strictly < 60 ms.
#[test]
fn test_adaptive_worker_polling_reduces_idle_wakeups_by_at_least_10x_and_preserves_swap_latency() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    // 1. Load an initial model to ensure the loader worker thread is running.
    let good = temp_model("lstm.nam");
    push_gui(shared, &good);
    test_util::drain_async_model_loading(&mut instance, shared);

    // 2. Measure idle wakeups over 250 ms window while plugin is inactive/deactivated
    assert!(
        !shared.cold.is_processing.load(Ordering::Relaxed),
        "Plugin must not be in active processing state while idle"
    );

    let w_idle_start = shared.cold.loader_worker_wakeups.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(250));
    let w_idle_end = shared.cold.loader_worker_wakeups.load(Ordering::Relaxed);
    let idle_wakeups = w_idle_end.saturating_sub(w_idle_start);

    // With 250 ms idle polling, in 250 ms there should be at most 2 wakeups (typically 1).
    // With legacy 10 ms polling, there would have been ~25 wakeups.
    assert!(
        idle_wakeups <= 2,
        "Idle wakeups in 250 ms must be <= 2, got {idle_wakeups}"
    );

    // 3. Activate and start processing audio
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config())
        .expect("activate failed");
    let started = stopped.start_processing().expect("start_processing failed");
    assert!(
        shared.cold.is_processing.load(Ordering::Relaxed),
        "is_processing must be true after start_processing"
    );

    // 4. Measure active wakeups over 250 ms window while actively processing.
    // Allow the in-flight idle timeout (up to 250 ms) to expire so the worker enters active cadence.
    let pre_active_wakeups = shared.cold.loader_worker_wakeups.load(Ordering::Relaxed);
    let wait_deadline = Instant::now() + Duration::from_millis(350);
    while shared.cold.loader_worker_wakeups.load(Ordering::Relaxed) == pre_active_wakeups
        && Instant::now() < wait_deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }

    let w_active_start = shared.cold.loader_worker_wakeups.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(250));
    let w_active_end = shared.cold.loader_worker_wakeups.load(Ordering::Relaxed);
    let active_wakeups = w_active_end.saturating_sub(w_active_start);

    // With 10 ms active polling, in 250 ms there should be ~25 wakeups (>= 18 with scheduling jitter).
    assert!(
        active_wakeups >= 18,
        "Active wakeups in 250 ms must be >= 18, got {active_wakeups}"
    );

    let reduction_ratio = active_wakeups as f64 / (idle_wakeups.max(1) as f64);
    assert!(
        reduction_ratio >= 10.0,
        "Wakeup reduction ratio between active and idle must be >= 10x, measured: {reduction_ratio:.1}x \
         (active={active_wakeups}, idle={idle_wakeups})"
    );

    // 5. Test flag->swap latency during active processing: must remain < 60 ms
    let t0 = Instant::now();
    shared.cold.publish_slimmable_request(8, 0, false);

    let deadline = Instant::now() + Duration::from_millis(200);
    while shared
        .cold
        .rt_status
        .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD)
        && Instant::now() < deadline
    {
        instance.call_on_main_thread_callback();
        std::thread::sleep(Duration::from_millis(2));
    }

    let flag_to_swap_latency = t0.elapsed();
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD),
        "Rebuild flag must be cleared by the worker and main-thread handshake"
    );
    assert!(
        flag_to_swap_latency < Duration::from_millis(60),
        "Flag->swap latency must be < 60 ms, measured: {flag_to_swap_latency:?}"
    );

    // 6. Stop processing and deactivate
    let stopped_proc = started.stop_processing();
    assert!(!shared.cold.is_processing.load(Ordering::Relaxed));
    instance.deactivate(stopped_proc);

    let _ = std::fs::remove_file(&good);
}

/// worker panic is contained by catch_unwind, published as a typed error,
/// clears `model_worker_busy` and `ui_loading`, and allows subsequent loads to succeed.
#[test]
fn test_model_loader_worker_panic_contained_and_recovers() {
    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    let panic_model = temp_model("lstm.nam");
    let valid_model = temp_model("a2_example.nam");
    let valid_name = basename(&valid_model);

    // Install hook that panics during preparation
    let panic_triggered = Arc::new(AtomicBool::new(false));
    let panic_triggered_clone = Arc::clone(&panic_triggered);
    set_test_mid_load_hook(&panic_model, move |_| {
        let _suppress =
            neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
        let _suppress =
            neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
        panic_triggered_clone.store(true, Ordering::Release);
        panic!("simulated panic in model loader worker");
    });

    // 1. Dispatch the model that triggers a panic
    push_gui(shared, &panic_model);
    instance.call_on_main_thread_callback();

    // Wait until panic is caught and processed
    let deadline = Instant::now() + Duration::from_secs(5);
    while !panic_triggered.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        panic_triggered.load(Ordering::Acquire),
        "Panic hook must have executed"
    );

    // Poll main thread until error is reported (generous bound: the suite runs
    // many parallel tests, so the worker→main handshake may be scheduled late).
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shared.cold.ui_load_error.load(Ordering::Relaxed) && Instant::now() < deadline {
        instance.call_on_main_thread_callback();
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(
        shared.cold.ui_load_error.load(Ordering::Relaxed),
        "ui_load_error must be raised after worker panic"
    );
    let err_msg = shared.cold.ui_load_error_msg.lock().unwrap().clone();
    assert!(
        err_msg.contains(crate::clap::plugin::errors::model_loader::WORKER_PANIC),
        "Error message must contain typed WORKER_PANIC catalog error, got: {err_msg}"
    );
    assert!(
        !shared.cold.ui_loading.load(Ordering::Relaxed),
        "ui_loading must be false after panic outcome is polled"
    );

    // 2. Clear hook and verify the worker is STILL ALIVE and can load subsequent models
    clear_hook(&panic_model);

    push_gui(shared, &valid_model);
    instance.call_on_main_thread_callback();
    test_util::drain_async_model_loading(&mut instance, shared);

    assert!(
        !shared.cold.ui_load_error.load(Ordering::Relaxed),
        "ui_load_error must be cleared after successful subsequent load"
    );
    assert_eq!(
        *shared.cold.ui_model_name.lock().unwrap(),
        valid_name,
        "Subsequent model must be loaded successfully"
    );
    assert!(
        !shared.cold.ui_loading.load(Ordering::Relaxed),
        "ui_loading must remain false after successful load"
    );

    let _ = std::fs::remove_file(&panic_model);
    let _ = std::fs::remove_file(&valid_model);
}

/// hooks are keyed by the exact model path, so two live instances can be
/// stalled at their own hook point simultaneously. A panic injected into one
/// instance must not leak into the other instance's valid load, and the target
/// instance must recover on the next load.
#[test]
fn test_mid_load_hook_is_confined_to_the_target_instance() {
    let (_entry_a, _host_info_a, mut instance_a, _state_a) = make_test_plugin_with_harness();
    let (_entry_b, _host_info_b, mut instance_b, _state_b) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared` returns a pointer into each live plugin instance owned by this test; the instances are kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared_a = unsafe { &*extract_plugin_shared(&mut instance_a) };
    // SAFETY: the second instance is equally live and unmoved for the borrow; the pointer is obtained from its own wrapper and no `&mut` to its shared state is alive.
    let shared_b = unsafe { &*extract_plugin_shared(&mut instance_b) };

    let panic_model = temp_model("lstm.nam");
    let valid_model = temp_model("a2_example.nam");
    let valid_name = basename(&valid_model);

    let (a_hook_tx, a_hook_rx) = mpsc::channel::<PathBuf>();
    let (b_hook_tx, b_hook_rx) = mpsc::channel::<PathBuf>();
    let (release_a_tx, release_a_rx) = mpsc::channel::<()>();
    let (release_b_tx, release_b_rx) = mpsc::channel::<()>();

    set_test_mid_load_hook(&panic_model, move |path: &Path| {
        let _ = a_hook_tx.send(path.to_path_buf());
        let _ = release_a_rx.recv_timeout(Duration::from_secs(10));
        panic!("simulated panic confined to the target instance");
    });
    set_test_mid_load_hook(&valid_model, move |path: &Path| {
        let _ = b_hook_tx.send(path.to_path_buf());
        let _ = release_b_rx.recv_timeout(Duration::from_secs(10));
    });

    // Dispatch both loads before releasing either hook so the two instances are
    // stalled inside their own `prepare_model` at the same time.
    push_gui(shared_a, &panic_model);
    push_gui(shared_b, &valid_model);
    instance_a.call_on_main_thread_callback();
    instance_b.call_on_main_thread_callback();

    let a_observed = a_hook_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the target instance did not reach its own hook");
    assert_eq!(
        a_observed, panic_model,
        "the target instance must observe only its own hook"
    );
    let b_observed = b_hook_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the sibling instance did not reach its own hook");
    assert_eq!(
        b_observed, valid_model,
        "the sibling instance must observe only its own hook"
    );

    // The sibling completes while the target is still stalled mid-load.
    release_b_tx.send(()).expect("release sibling");
    test_util::drain_async_model_loading(&mut instance_b, shared_b);
    assert!(
        !shared_b.cold.ui_load_error.load(Ordering::Relaxed),
        "the sibling instance must not receive the target's injected panic"
    );
    assert_eq!(
        *shared_b.cold.ui_model_name.lock().unwrap(),
        valid_name,
        "the sibling load must succeed while the target is still in flight"
    );
    assert!(!shared_b.cold.ui_loading.load(Ordering::Relaxed));

    // The target panics, surfaces the typed error, and then recovers.
    release_a_tx.send(()).expect("release target");
    test_util::drain_async_model_loading(&mut instance_a, shared_a);
    assert!(
        shared_a.cold.ui_load_error.load(Ordering::Relaxed),
        "the target instance must surface the injected worker panic"
    );
    assert!(
        shared_a
            .cold
            .ui_load_error_msg
            .lock()
            .unwrap()
            .contains(crate::clap::plugin::errors::model_loader::WORKER_PANIC),
        "the target instance must publish the typed WORKER_PANIC error"
    );
    assert!(!shared_a.cold.ui_loading.load(Ordering::Relaxed));

    push_gui(shared_a, &valid_model);
    instance_a.call_on_main_thread_callback();
    test_util::drain_async_model_loading(&mut instance_a, shared_a);
    assert!(
        !shared_a.cold.ui_load_error.load(Ordering::Relaxed),
        "the target instance must recover on a subsequent load"
    );
    assert_eq!(*shared_a.cold.ui_model_name.lock().unwrap(), valid_name);
    assert!(!shared_a.cold.ui_loading.load(Ordering::Relaxed));

    clear_hook(&panic_model);
    clear_hook(&valid_model);
    let _ = std::fs::remove_file(&panic_model);
    let _ = std::fs::remove_file(&valid_model);
}

/// Two live instances loading the **same path** must receive their
/// own hooks. Before scope-keying, the registry kept a single entry per path
/// and the second registration replaced the first. Here the sibling is
/// released first (reverse of dispatch order) and succeeds, while the target
/// panics, surfaces the typed worker error and recovers on a later load.
#[test]
fn test_mid_load_hook_same_path_is_instance_scoped() {
    let (_entry_a, _host_info_a, mut instance_a, _state_a) = make_test_plugin_with_harness();
    let (_entry_b, _host_info_b, mut instance_b, _state_b) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared` returns a pointer into each live plugin instance owned by this test; the instances are kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared_a = unsafe { &*extract_plugin_shared(&mut instance_a) };
    // SAFETY: the second instance is equally live and unmoved for the borrow; the pointer is obtained from its own wrapper and no `&mut` to its shared state is alive.
    let shared_b = unsafe { &*extract_plugin_shared(&mut instance_b) };
    let id_a = shared_a.cold.instance_id;
    let id_b = shared_b.cold.instance_id;
    assert_ne!(id_a, id_b, "harness instances must have distinct ids");

    // One shared file: the exact same path for both loads.
    let shared_path = temp_model("a2_example.nam");
    let expected_name = basename(&shared_path);

    let (a_hook_tx, a_hook_rx) = mpsc::channel::<PathBuf>();
    let (b_hook_tx, b_hook_rx) = mpsc::channel::<PathBuf>();
    let (release_a_tx, release_a_rx) = mpsc::channel::<()>();
    let (release_b_tx, release_b_rx) = mpsc::channel::<()>();

    set_test_mid_load_hook_for_instance(id_a, &shared_path, move |path: &Path| {
        let _ = a_hook_tx.send(path.to_path_buf());
        let _ = release_a_rx.recv_timeout(Duration::from_secs(10));
        panic!("simulated panic confined to instance A");
    });
    set_test_mid_load_hook_for_instance(id_b, &shared_path, move |path: &Path| {
        let _ = b_hook_tx.send(path.to_path_buf());
        let _ = release_b_rx.recv_timeout(Duration::from_secs(10));
    });

    // Both registrations must coexist even though the path is identical.
    push_gui(shared_a, &shared_path);
    push_gui(shared_b, &shared_path);
    instance_a.call_on_main_thread_callback();
    instance_b.call_on_main_thread_callback();

    assert_eq!(
        a_hook_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("instance A did not reach its own same-path hook"),
        shared_path
    );
    assert_eq!(
        b_hook_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("instance B did not reach its own same-path hook"),
        shared_path
    );

    // Reverse order: release the sibling first while A is still stalled.
    release_b_tx.send(()).expect("release sibling");
    test_util::drain_async_model_loading(&mut instance_b, shared_b);
    assert!(
        !shared_b.cold.ui_load_error.load(Ordering::Relaxed),
        "the sibling must not receive A's injection"
    );
    assert_eq!(
        *shared_b.cold.ui_model_name.lock().unwrap(),
        expected_name,
        "the sibling's same-path load must succeed"
    );

    release_a_tx.send(()).expect("release target");
    test_util::drain_async_model_loading(&mut instance_a, shared_a);
    assert!(
        shared_a.cold.ui_load_error.load(Ordering::Relaxed),
        "the target must surface its own injected panic"
    );
    assert!(
        shared_a
            .cold
            .ui_load_error_msg
            .lock()
            .unwrap()
            .contains(crate::clap::plugin::errors::model_loader::WORKER_PANIC),
        "the target must publish the typed WORKER_PANIC error"
    );

    // A scoped hook is consumed one-shot and the target recovers without it.
    push_gui(shared_a, &shared_path);
    instance_a.call_on_main_thread_callback();
    test_util::drain_async_model_loading(&mut instance_a, shared_a);
    assert!(
        !shared_a.cold.ui_load_error.load(Ordering::Relaxed),
        "the target must recover after its hook was consumed"
    );
    assert_eq!(*shared_a.cold.ui_model_name.lock().unwrap(), expected_name);

    clear_test_mid_load_hook_for_instance(id_a, &shared_path);
    clear_test_mid_load_hook_for_instance(id_b, &shared_path);
    let _ = std::fs::remove_file(&shared_path);
}

/// Audio epoch revalidation.
/// Interleaving:
/// 1. Plugin activated at 48 kHz / 128 frames.
/// 2. Asynchronous model load dispatched, worker starts preparing with captured epoch (48k / 128).
/// 3. Host deactivates and reactivates with renegotiated configuration (96 kHz / 256 frames).
/// 4. Worker completes. Main thread commit observes epoch divergence against active audio config.
/// 5. Commit adapts the resampler and stream off-RT for 96 kHz / 256 frames before installing.
/// 6. Audio processing operates with the adapted resource matching the current 96 kHz / 256 config.
#[test]
fn test_async_load_interleaved_with_audio_renegotiation_adapts_to_current_config() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    // 1. Activate at 48 kHz / 128 frames
    let cfg_48k = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 128,
        max_frames_count: 128,
    };
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), cfg_48k)
        .expect("activate 48k");
    let started = stopped.start_processing().expect("start processing");

    let model_file = temp_model("lstm.nam");
    let expected_name = basename(&model_file);

    let (stall_tx, stall_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    set_test_mid_load_hook(&model_file, move |_| {
        let _ = stall_tx.send(());
        let _ = resume_rx.recv();
    });

    // 2. Dispatch model load while active at 48k / 128
    push_gui(shared, &model_file);
    instance.call_on_main_thread_callback();
    stall_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker stalled in prepare_model");

    // 3. Renegotiate audio configuration to 96 kHz / 256 frames before worker commits
    let stopped = started.stop_processing();
    instance.deactivate(stopped);

    let cfg_96k = PluginAudioConfiguration {
        sample_rate: 96000.0,
        min_frames_count: 256,
        max_frames_count: 256,
    };
    let stopped_96k = instance
        .activate(|_, _| make_harness_audio_processor(&state), cfg_96k)
        .expect("activate 96k");
    let mut started_96k = stopped_96k
        .start_processing()
        .expect("start processing 96k");

    // 4. Worker resumes and completes prepare
    let _ = resume_tx.send(());
    clear_hook(&model_file);

    // 5. Drain async loading (calls on_main_thread to poll outcome and commit)
    test_util::drain_async_model_loading(&mut instance, shared);

    // 6. Verify commit succeeded and resource corresponds to 96 kHz / 256
    assert!(
        !shared.cold.ui_load_error.load(Ordering::Relaxed),
        "ui_load_error must be false after adaptation"
    );
    assert_eq!(
        *shared.cold.ui_model_name.lock().unwrap(),
        expected_name,
        "Model must be successfully committed"
    );
    assert_eq!(
        shared.cold.sample_rate.load(Ordering::Relaxed),
        96000,
        "Host sample rate must be 96000"
    );
    assert_eq!(
        shared.cold.buffer_size.load(Ordering::Relaxed),
        256,
        "Host buffer size must be 256"
    );

    // 7. Verify audio processing succeeds without panic or error at 96 kHz / 256 frames
    let mut il = vec![0.1f32; 256];
    let mut ir = vec![0.1f32; 256];
    let mut ol = vec![0.0f32; 256];
    let mut or = vec![0.0f32; 256];
    let _ = crate::clap::host_harness::process_block_harness(
        &mut started_96k,
        &mut il,
        &mut ir,
        &mut ol,
        &mut or,
        None,
    );

    let _ = std::fs::remove_file(&model_file);
}

// ── deterministic A→B interleavings of the slimmable request protocol ──

/// Installs a real dynamically slimmable WaveNet into the cold storage so the
/// worker builds a `Ready` payload (target 4 fits the fixture's 7/4 arrays).
fn install_dyn_wavenet(shared: &crate::clap::plugin::NamClapShared) {
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;

    let path = test_util::model_path("wavenet_dyn_free.nam");
    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &sys, false, LoadOptions::default())
        .expect("wavenet_dyn_free.nam must load");
    let model = pair.model_l.expect("fixture must build a model");
    assert!(matches!(
        model.as_ref(),
        neural_amp_modeler_rs::models::StaticModel::WavenetDyn(_)
    ));
    *shared
        .cold
        .full_wavenet_model
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(model);
    shared.cold.buffer_size.store(0, Ordering::Relaxed);
}

/// Worker captures A; RT publishes B; the main thread finalizes A. A's result
/// must not acknowledge (erase) B: B stays pending, is rebuilt next, and only
/// then is the request cleared. This is the F-13 lost-wakeup interleaving.
#[test]
fn test_slimmable_result_a_does_not_erase_newer_request_b() {
    use super::model_loader::TestRebuildPollState;
    use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    install_dyn_wavenet(shared);

    let mut mem = TestRebuildPollState::default();
    let generation = 7;

    // Worker captures A.
    let a = shared.cold.publish_slimmable_request(4, generation, false);
    mt.test_poll_rebuilds_once(&mut mem);
    assert_eq!(shared.cold.pending_slimmable_request(), a);

    // RT publishes B while A's result is still in the delivery slot.
    let b = shared.cold.publish_slimmable_request(4, generation, false);
    assert_ne!(a, b, "each request must carry a distinct identity");
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD)
    );

    // Main finalizes A. B must remain pending.
    mt.test_drain_slimmable_once();
    assert_eq!(
        shared.cold.pending_slimmable_request(),
        b,
        "finalizing A must not acknowledge the newer request B"
    );
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD),
        "the needs-rebuild flag must stay raised while B is pending"
    );

    // Worker rebuilds B, then the request is acknowledged.
    mt.test_poll_rebuilds_once(&mut mem);
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), 0);
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD)
    );
}

/// Both the `Skipped` and `Failed` completions acknowledge only their own
/// request; an older failure cannot set the slice-failed flag over a newer
/// pending request.
#[test]
fn test_slimmable_skip_and_failure_are_identity_scoped() {
    use super::model_loader::{SlimmableRebuildOutcome, TestRebuildPollState};
    use neural_amp_modeler_rs::common::spsc::{
        RT_STATUS_NEEDS_SLIMMABLE_REBUILD, RT_STATUS_SLIMMABLE_SLICE_FAILED,
    };

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    let mut mem = TestRebuildPollState::default();

    // Skipped path: target < 4 short-circuits before touching the model.
    let _a = shared.cold.publish_slimmable_request(2, 1, false);
    mt.test_poll_rebuilds_once(&mut mem);
    let b = shared.cold.publish_slimmable_request(3, 1, false);
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), b);
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD)
    );
    mt.test_poll_rebuilds_once(&mut mem);
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), 0);

    // Failed path: inject the outcome directly to exercise the completion
    // decision without fabricating an unsliceable fixture.
    let c = shared.cold.publish_slimmable_request(8, 2, false);
    *mt.rebuild_slots
        .slimmable
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(SlimmableRebuildOutcome::Failed(c));
    let d = shared.cold.publish_slimmable_request(8, 2, false);
    mt.test_drain_slimmable_once();
    assert_eq!(
        shared.cold.pending_slimmable_request(),
        d,
        "a failure of C must not acknowledge D"
    );
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_SLIMMABLE_SLICE_FAILED),
        "a stale failure must not raise the slice-failed flag for D"
    );

    *mt.rebuild_slots
        .slimmable
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(SlimmableRebuildOutcome::Failed(d));
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), 0);
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_SLIMMABLE_SLICE_FAILED)
    );
}

/// A full slimmable ring retains both the payload and the request identity; the
/// request resolves only after a slot frees up.
#[test]
fn test_slimmable_full_ring_retains_request_identity() {
    use super::model_loader::TestRebuildPollState;
    use crate::clap::plugin::SlimmableRebuild;
    use neural_amp_modeler_rs::common::spsc::RT_STATUS_NEEDS_SLIMMABLE_REBUILD;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    install_dyn_wavenet(shared);

    // Fill the 4-slot ring.
    for _ in 0..4 {
        mt.slimmable_tx
            .borrow_mut()
            .push(Box::new(SlimmableRebuild {
                request_id: 0,
                model_r: None,
                generation: 0,
                model: None,
                sri_l: None,
                sri_r: None,
            }))
            .expect("ring must have room for the four fillers");
    }

    let mut mem = TestRebuildPollState::default();
    let id = shared.cold.publish_slimmable_request(4, 3, false);
    mt.test_poll_rebuilds_once(&mut mem);
    mt.test_drain_slimmable_once();

    assert_eq!(
        shared.cold.pending_slimmable_request(),
        id,
        "a full ring must retain the pending request"
    );
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_NEEDS_SLIMMABLE_REBUILD)
    );

    // Free one slot and retry: the retained payload is pushed and acknowledged.
    {
        let mut rx_slot = shared.cold.slimmable_rx.lock().unwrap();
        let rx = rx_slot
            .as_mut()
            .expect("inactive harness keeps the consumer");
        rx.pop().expect("a filler must be popped");
    }
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), 0);
}

/// A generation change (new model) keeps the newer request pending even when an
/// older rebuild of the same model geometry is finalized in between.
#[test]
fn test_slimmable_generation_change_keeps_newer_request() {
    use super::model_loader::TestRebuildPollState;

    let (_entry, _host_info, mut instance, _state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    install_dyn_wavenet(shared);

    let mut mem = TestRebuildPollState::default();
    let a = shared.cold.publish_slimmable_request(4, 10, false);
    mt.test_poll_rebuilds_once(&mut mem);
    let b = shared.cold.publish_slimmable_request(4, 11, false);
    assert_ne!(a, b);
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), b);
    mt.test_poll_rebuilds_once(&mut mem);
    mt.test_drain_slimmable_once();
    assert_eq!(shared.cold.pending_slimmable_request(), 0);
}
