// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

fn mock_host_bridge() -> (
    Box<clap_sys::host::clap_host>,
    crate::clap::gui::GuiHostBridge,
) {
    let mut mock_host = Box::new(clap_sys::host::clap_host {
        clap_version: clap_sys::version::CLAP_VERSION,
        host_data: std::ptr::null_mut(),
        name: c"Test Host".as_ptr(),
        vendor: std::ptr::null(),
        url: std::ptr::null(),
        version: std::ptr::null(),
        get_extension: None,
        request_restart: None,
        request_process: None,
        request_callback: None,
    });
    let raw = std::ptr::NonNull::new(mock_host.as_mut()).unwrap();
    let shared_handle =
        // SAFETY: `mock_host` is heap-allocated in a `Box`, so its address stays
        // stable when returned by value to the caller; callers keep it alive for
        // the duration of the test and `from_raw` only wraps that pointer.
        unsafe { clack_plugin::host::HostAudioProcessorHandle::from_raw(raw).shared() };
    let bridge = crate::clap::gui::GuiHostBridge::new(&shared_handle);
    (mock_host, bridge)
}

#[test]
fn test_shared_worker_contains_generation_panic_and_stays_alive() {
    let gen_a = next_window_gen_id();
    let gen_b = next_window_gen_id();
    assert!(gen_b.0 > gen_a.0, "WindowGenId must be strictly monotonic");

    enqueue_for_test(GuiWorkerJob::PanicProbe { gen_id: gen_a })
        .expect("panic probe must be queued");

    let (reply, rx) = mpsc::channel();
    enqueue_for_test(GuiWorkerJob::LivenessProbe { reply }).expect("liveness probe must be queued");

    rx.recv_timeout(Duration::from_secs(10))
        .expect("shared GUI worker must survive a contained job panic and stay responsive");
}

#[test]
fn test_shared_worker_close_window_is_idempotent_and_preserves_loop() {
    let gen_a = next_window_gen_id();
    let gen_b = next_window_gen_id();

    // Closing unknown/already-closed generations must never panic or quit the worker.
    close_window(gen_a);
    close_window(gen_b);

    let (reply, rx) = mpsc::channel();
    enqueue_for_test(GuiWorkerJob::LivenessProbe { reply })
        .expect("liveness probe must be queued after CloseWindow");
    rx.recv_timeout(Duration::from_secs(10))
        .expect("CloseWindow must never stop the shared GUI worker");
}

#[test]
fn test_embed_target_reset_guard_resets_even_on_panic() {
    let _serial = lock_worker_window_test();
    x11_embed::set_embed_target_for_creation(0xDEAD_BEEF);
    let result = std::panic::catch_unwind(|| {
        let _guard = EmbedTargetResetGuard;
        let _suppress =
            neural_amp_modeler_rs::common::panic_hook::suppress_panic_report_on_current_thread();
        panic!("simulated MainWindow::new() panic");
    });
    assert!(result.is_err());

    assert_eq!(
        x11_embed::embed_target_for_test(),
        0,
        "EmbedTargetResetGuard must restore EMBED_TARGET to 0 even after unwind"
    );
}

#[test]
fn test_alive_fence_drops_late_host_callback() {
    let (_mock_host, _bridge) = mock_host_bridge();
    let shared = GuiSharedState::new_test();
    shared.cold.alive_fence.store(false, Ordering::Release);

    let mut invoked = false;
    shared.cold.host_call_quiescence.host_call(|| {
        invoked = true;
    });
    assert!(
        !invoked,
        "late GUI callbacks must be suppressed once alive_fence is lowered"
    );
}

#[test]
fn test_shared_worker_sequential_open_attempt_and_close_never_hang() {
    let _serial = lock_worker_window_test();
    let (_mock_host, bridge) = mock_host_bridge();
    let shared_1 = GuiSharedState::new_test();
    let shared_2 = GuiSharedState::new_test();
    let gen_1 = next_window_gen_id();
    let gen_2 = next_window_gen_id();

    // In headless test environments without a display server, open_window
    // returns Err cleanly; in environments with a display server it returns Ok
    // and both generations share the same event loop.
    let res_1 = open_window(GuiWindowJob {
        gen_id: gen_1,
        embed_parent: 0,
        force_x11: false,
        backend_text: "Test-1".to_string(),
        shared_arc: shared_1,
        host: bridge,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    close_window(gen_1);

    let res_2 = open_window(GuiWindowJob {
        gen_id: gen_2,
        embed_parent: 0,
        force_x11: false,
        backend_text: "Test-2".to_string(),
        shared_arc: shared_2,
        host: bridge,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    close_window(gen_2);

    // Consistency contract: both attempts agree on whether a display exists.
    assert_eq!(
        res_1.is_ok(),
        res_2.is_ok(),
        "sequential generations on the shared worker must behave consistently: \
         res_1_err={:?}, res_2_err={:?}",
        res_1.err(),
        res_2.err()
    );
    if res_1.is_err() {
        eprintln!("TEST_RESULT[gui_sequential_open_close]=GAP:no_gui_backend_available");
    }
    assert_eq!(
        open_window_count(),
        0,
        "all closed generations must be removed from the worker registry"
    );
}

#[test]
fn test_shared_worker_concurrent_two_generations_open_and_close_independently() {
    let _serial = lock_worker_window_test();
    let (_mock_host, bridge) = mock_host_bridge();
    let shared_1 = GuiSharedState::new_test();
    let shared_2 = GuiSharedState::new_test();
    let gen_1 = next_window_gen_id();
    let gen_2 = next_window_gen_id();

    let res_1 = open_window(GuiWindowJob {
        gen_id: gen_1,
        embed_parent: 0,
        force_x11: false,
        backend_text: "Test-Concurrent-1".to_string(),
        shared_arc: shared_1,
        host: bridge,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    let res_2 = open_window(GuiWindowJob {
        gen_id: gen_2,
        embed_parent: 0,
        force_x11: false,
        backend_text: "Test-Concurrent-2".to_string(),
        shared_arc: shared_2,
        host: bridge,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });

    assert_eq!(
        res_1.is_ok(),
        res_2.is_ok(),
        "concurrent generations on the shared worker must behave consistently: \
         res_1_err={:?}, res_2_err={:?}",
        res_1.err(),
        res_2.err()
    );

    close_window(gen_1);
    if res_1.is_ok() {
        let (reply, rx) = mpsc::channel();
        enqueue_for_test(GuiWorkerJob::LivenessProbe { reply })
            .expect("worker must remain responsive after closing the first of two generations");
        rx.recv_timeout(Duration::from_secs(10))
            .expect("closing one generation must keep the shared worker alive for the sibling");
    } else {
        eprintln!("TEST_RESULT[gui_concurrent_open_close]=GAP:no_gui_backend_available");
    }

    close_window(gen_2);
    assert_eq!(
        open_window_count(),
        0,
        "both concurrent generations must be removed after closing"
    );
}

#[test]
fn test_worker_exit_guard_marks_queue_shutdown_without_blocking() {
    let queue = Arc::new(JobQueue::new());
    let guard = WorkerExitGuard {
        queue: Arc::clone(&queue),
        event_loop_entered: false,
    };
    drop(guard);

    let (reply, _rx) = mpsc::channel();
    let started = Instant::now();
    let err = queue
        .enqueue(GuiWorkerJob::LivenessProbe { reply })
        .expect_err("enqueue must fail fast once WorkerExitGuard has dropped");
    assert!(
        err.contains("shutting down"),
        "unexpected error message: {err}"
    );
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "post-exit enqueue must fail immediately without waiting for timeout"
    );
}

#[test]
fn test_show_failure_rolls_back_only_the_failed_generation() {
    use std::sync::atomic::Ordering as AtomicOrdering;

    let _serial = lock_worker_window_test();
    let (_mock_host, bridge) = mock_host_bridge();
    let sibling_gen = next_window_gen_id();
    let sibling = open_window(GuiWindowJob {
        gen_id: sibling_gen,
        embed_parent: 0,
        force_x11: false,
        backend_text: "Sibling".to_string(),
        shared_arc: GuiSharedState::new_test(),
        host: bridge,
        cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    });
    let Ok(_sibling_weak) = sibling else {
        eprintln!("TEST_RESULT[gui_show_rollback]=GAP:no_gui_backend_available");
        return;
    };
    let baseline = open_window_count();
    assert_eq!(
        baseline, 1,
        "sibling generation must be the only registered window"
    );

    struct ResetShowFault;
    impl Drop for ResetShowFault {
        fn drop(&mut self) {
            super::thread::TEST_SHOW_FAULT.store(0, AtomicOrdering::Release);
        }
    }

    for fault in [1u8, 2u8] {
        let _reset_fault = ResetShowFault;
        super::thread::TEST_SHOW_FAULT.store(fault, AtomicOrdering::Release);
        let failed_gen = next_window_gen_id();
        let outcome = open_window(GuiWindowJob {
            gen_id: failed_gen,
            embed_parent: 0,
            force_x11: false,
            backend_text: "Failed".to_string(),
            shared_arc: GuiSharedState::new_test(),
            host: bridge,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        assert_eq!(
            outcome.err(),
            Some("Failed to show Slint window"),
            "show fault {fault} must fail inside show_registered_window()"
        );
        assert_eq!(
            super::thread::TEST_SHOW_FAULT.load(AtomicOrdering::Acquire),
            0,
            "show fault {fault} must be consumed by the show attempt"
        );
        assert_eq!(
            open_window_count(),
            baseline,
            "show fault {fault} must roll back only the failed generation"
        );
    }

    close_window(sibling_gen);
    assert_eq!(
        open_window_count(),
        0,
        "closing the sibling must leave no registered window"
    );
}

#[test]
fn test_shutdown_worker_handle_joins_past_soft_timeout_without_reaper() {
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let exited_worker = Arc::clone(&exited);
    let handle = std::thread::Builder::new()
        .name("nam-test-slow-worker".to_string())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            exited_worker.store(true, Ordering::Release);
        })
        .expect("spawn slow worker");

    let within_timeout = shutdown_worker_handle(handle, Duration::from_millis(20));
    assert!(
        !within_timeout,
        "worker sleeping past soft_timeout must report post-timeout synchronous join"
    );
    assert!(
        exited.load(Ordering::Acquire),
        "worker must have completely exited before shutdown_worker_handle returns"
    );
}

#[test]
fn test_open_window_pre_cancelled_leaves_zero_windows() {
    let _serial = lock_worker_window_test();
    let (_mock_host, bridge) = mock_host_bridge();
    let gen_id = next_window_gen_id();
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (reply, rx) = mpsc::channel();
    enqueue_for_test(GuiWorkerJob::OpenWindow {
        job: GuiWindowJob {
            gen_id,
            embed_parent: 0,
            force_x11: false,
            backend_text: "Cancelled".to_string(),
            shared_arc: GuiSharedState::new_test(),
            host: bridge,
            cancelled,
        },
        reply,
    })
    .expect("enqueue cancelled OpenWindow");

    let (probe_tx, probe_rx) = mpsc::channel();
    enqueue_for_test(GuiWorkerJob::LivenessProbe { reply: probe_tx })
        .expect("enqueue liveness probe");
    probe_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("worker must process cancelled OpenWindow and stay responsive");
    assert!(
        rx.try_recv().is_err(),
        "pre-cancelled OpenWindow must abort without replying Ok"
    );
    assert_eq!(
        open_window_count(),
        0,
        "pre-cancelled OpenWindow must leave zero registered windows"
    );
}
