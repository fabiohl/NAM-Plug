// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Processor poisoning containment test suite (F-NP-02, F-NP-09).
//!
//! Validates:
//! * Single panic per activation: Injected panics in `process()` or `reset()` are caught
//!   and latch `poisoned = true` without crashing the host or triggering panic cascades.
//! * Zero-alloc O(1) containment path: Once poisoned, subsequent `process()` calls return
//!   `Ok(ProcessStatus::Continue)` with zeroed output audio ports and zero heap allocations.
//! * Error catalog & zero `Box::leak`: `panic_to_error` uses static catalog string
//!   `errors::processor::AUDIO_CALLBACK_PANICKED`.
//! * Atomic RT status flag `RT_STATUS_PROCESSOR_POISONED` is raised on panic.
//! * Main thread detects status flag during `housekeeping()` and requests host restart once.
//! * Clean reactivation: `deactivate()` discards corrupted DSP state, and a subsequent
//!   `activate()` clears the poisoned flag, allowing clean audio resumption.

use crate::clap::host_harness::{
    CompleteHostState, HostEvent, extract_plugin_main_thread, extract_plugin_shared,
    make_harness_audio_processor, make_test_plugin_with_custom_state,
    make_test_plugin_with_harness, perform_restart,
};
use crate::clap::plugin::errors;
use crate::clap::test_util::assert_zero_alloc;
use clack_host::prelude::*;
use clack_plugin::plugin::PluginError;
use neural_amp_modeler_rs::common::spsc::RT_STATUS_PROCESSOR_POISONED;
use std::sync::atomic::{AtomicU64, Ordering};

const BLOCK: usize = 64;
/// Serializes every panic-injection test in this binary. The injection latch
/// is a one-shot global flag: two concurrent tests both arming it would let
/// one callback consume the other's expectation. `pub(crate)` so sibling
/// test modules that arm the same latch lock against this suite too.
pub(crate) static TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

static NEXT_THREAD_TAG: AtomicU64 = AtomicU64::new(1);
static EXCLUSIVE_DEFERRED_FLUSH_OWNER: AtomicU64 = AtomicU64::new(0);
static DEFERRED_FLUSH_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn current_thread_tag() -> u64 {
    std::thread_local! {
        static TAG: u64 = NEXT_THREAD_TAG.fetch_add(1, Ordering::Relaxed);
    }
    TAG.with(|&tag| tag)
}

/// Flushes deferred RT panic reports from main-thread `housekeeping()` in test
/// builds without racing against `test_rt_panic_report_is_persisted_only_by_main_thread_housekeeping`.
pub(crate) fn flush_deferred_panic_reports_for_housekeeping() {
    if EXCLUSIVE_DEFERRED_FLUSH_OWNER.load(Ordering::Acquire) == current_thread_tag() {
        neural_amp_modeler_rs::common::panic_hook::flush_deferred_panic_reports();
        return;
    }
    let Ok(_guard) = DEFERRED_FLUSH_GATE.try_read() else {
        return;
    };
    if EXCLUSIVE_DEFERRED_FLUSH_OWNER.load(Ordering::Acquire) == 0 {
        neural_amp_modeler_rs::common::panic_hook::flush_deferred_panic_reports();
    }
}

struct DeferredFlushExclusiveGuard {
    _write_guard: std::sync::RwLockWriteGuard<'static, ()>,
}

impl DeferredFlushExclusiveGuard {
    fn acquire() -> Self {
        let write_guard = DEFERRED_FLUSH_GATE
            .write()
            .unwrap_or_else(|e| e.into_inner());
        EXCLUSIVE_DEFERRED_FLUSH_OWNER.store(current_thread_tag(), Ordering::Release);
        Self {
            _write_guard: write_guard,
        }
    }
}

impl Drop for DeferredFlushExclusiveGuard {
    fn drop(&mut self) {
        EXCLUSIVE_DEFERRED_FLUSH_OWNER.store(0, Ordering::Release);
    }
}

fn audio_config() -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: BLOCK as u32,
        max_frames_count: BLOCK as u32,
    }
}

fn process_block(
    started: &mut StartedPluginAudioProcessor<crate::clap::host_harness::CompleteHost>,
    in_l: &mut [f32],
    in_r: &mut [f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
) -> Result<ProcessStatus, PluginInstanceError> {
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);

    let mut in_ch = [in_l, in_r];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(in_ch.iter_mut().map(InputChannel::constant)),
    }]);
    let out_ch = [out_l, out_r];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
    }]);
    let mut output_events_buffer = EventBuffer::new();
    let mut out_ev = OutputEvents::from_buffer(&mut output_events_buffer);

    started.process(
        &input_audio,
        &mut output_audio,
        &InputEvents::empty(),
        &mut out_ev,
        None,
        None,
    )
}

fn process_block_prealloc(
    started: &mut StartedPluginAudioProcessor<crate::clap::host_harness::CompleteHost>,
    bufs: &mut crate::clap::test_util::StereoTestBuffers,
) -> Result<ProcessStatus, PluginInstanceError> {
    let mut input_channels = [bufs.in_l.as_mut_slice(), bufs.in_r.as_mut_slice()];
    let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.iter_mut().map(InputChannel::constant),
        ),
    }]);
    let output_channels = [bufs.out_l.as_mut_slice(), bufs.out_r.as_mut_slice()];
    let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);
    let mut out_ev = OutputEvents::from_buffer(&mut bufs.output_events_buffer);

    started.process(
        &input_audio,
        &mut output_audio,
        &InputEvents::empty(),
        &mut out_ev,
        None,
        None,
    )
}

pub(crate) fn ensure_isolated_crash_dir() {
    if std::env::var_os("NAM_CRASH_DIR").is_none() {
        let temp_dir = std::env::temp_dir().join("nam_plug_test_crashes");
        let _ = std::fs::create_dir_all(&temp_dir);
        // SAFETY: this test-only crash-directory variable is set before any worker/audio thread is spawned and is only read by the process panic hook; the mutation is confined to this test.
        unsafe {
            std::env::set_var("NAM_CRASH_DIR", temp_dir.as_os_str());
        }
    }
}

#[test]
fn test_panic_to_error_uses_static_catalog_message() {
    let panic_payload: Box<dyn std::any::Any + Send> = Box::new("something unexpected");
    let err = super::panic_to_error(panic_payload);
    match err {
        PluginError::Message(msg) => {
            assert_eq!(msg, errors::processor::AUDIO_CALLBACK_PANICKED);
        }
        other => panic!("Expected PluginError::Message, got: {:?}", other),
    }
}

#[test]
fn test_crash_isolation_does_not_pollute_user_cache() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let prev_crash_dir = std::env::var_os("NAM_CRASH_DIR");
    let temp_dir = std::env::temp_dir().join(format!(
        "nam_plug_crash_isolation_check_{}",
        std::process::id()
    ));
    struct CrashDirRestore {
        prev: Option<std::ffi::OsString>,
        temp_dir: std::path::PathBuf,
    }
    impl Drop for CrashDirRestore {
        fn drop(&mut self) {
            // SAFETY: this test-only crash-directory variable is set before any worker/audio thread is spawned and is only read by the process panic hook; the mutation is confined to this test.
            unsafe {
                match &self.prev {
                    Some(v) => std::env::set_var("NAM_CRASH_DIR", v),
                    None => std::env::remove_var("NAM_CRASH_DIR"),
                }
            }
            let _ = std::fs::remove_dir_all(&self.temp_dir);
        }
    }
    let _guard = CrashDirRestore {
        prev: prev_crash_dir,
        temp_dir: temp_dir.clone(),
    };
    let _ = std::fs::create_dir_all(&temp_dir);
    // SAFETY: this test-only crash-directory variable is set before any worker/audio thread is spawned and is only read by the process panic hook; the mutation is confined to this test.
    unsafe {
        std::env::set_var("NAM_CRASH_DIR", temp_dir.as_os_str());
    }

    assert_eq!(
        neural_amp_modeler_rs::common::panic_hook::crash_directory(),
        Some(temp_dir)
    );
}

#[test]
fn test_process_panic_poisons_processor_silences_audio_and_limits_panics() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    ensure_isolated_crash_dir();
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let config = audio_config();
    let state_ap = state.clone();

    let stopped = instance
        .activate(move |_, _| make_harness_audio_processor(&state_ap), config)
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let main_thread = unsafe { &*extract_plugin_main_thread(&mut instance) };

    // Initially, processor is healthy and bit is not set.
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_PROCESSOR_POISONED)
    );

    let mut bufs = crate::clap::test_util::StereoTestBuffers::new(BLOCK, 0.7f32, 0.7f32);
    bufs.out_l.fill(999.0f32);
    bufs.out_r.fill(999.0f32);

    // Inject panic on next process callback
    shared
        .cold
        .test_panic_injection
        .store(true, Ordering::Relaxed);

    // 1. First process call encounters injected panic.
    let first_res = process_block_prealloc(&mut started, &mut bufs);

    // Verify:
    // - Err(PluginInstanceError::ProcessingFailed) returned on panic
    assert!(first_res.is_err(), "First call must return error on panic");
    match first_res {
        Err(PluginInstanceError::ProcessingFailed) => {}
        other => panic!(
            "Expected PluginInstanceError::ProcessingFailed, got: {:?}",
            other
        ),
    }

    // - Audio output ports silenced (all zeros) immediately
    for (i, &s) in bufs.out_l.iter().enumerate() {
        assert_eq!(s, 0.0, "out_l[{i}] must be silenced to 0.0 on panic");
    }
    for (i, &s) in bufs.out_r.iter().enumerate() {
        assert_eq!(s, 0.0, "out_r[{i}] must be silenced to 0.0 on panic");
    }

    // - Status flag RT_STATUS_PROCESSOR_POISONED set
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_PROCESSOR_POISONED),
        "RT_STATUS_PROCESSOR_POISONED bit must be set on panic"
    );

    // 2. Subsequent process calls: Fast O(1) containment path
    // They must succeed with Ok(ProcessStatus::Continue), silence output, and trigger zero panics.
    for block_idx in 0..10 {
        bufs.out_l.fill(123.45);
        bufs.out_r.fill(123.45);

        let res = process_block_prealloc(&mut started, &mut bufs);
        assert!(
            res.is_ok(),
            "Block {block_idx} after poisoning must return Ok(ProcessStatus::Continue)"
        );
        assert_eq!(res.unwrap(), ProcessStatus::Continue);

        for (i, &s) in bufs.out_l.iter().enumerate() {
            assert_eq!(
                s, 0.0,
                "out_l[{i}] in block {block_idx} must remain silence"
            );
        }
        for (i, &s) in bufs.out_r.iter().enumerate() {
            assert_eq!(
                s, 0.0,
                "out_r[{i}] in block {block_idx} must remain silence"
            );
        }
    }

    // 3. Zero-alloc check in poisoned state
    assert_zero_alloc("poisoned process() block", || {
        let _ = process_block_prealloc(&mut started, &mut bufs);
    });

    // 4. Off-RT main thread detects poisoning in housekeeping and requests restart
    assert!(!state.restart_requested.load(Ordering::SeqCst));
    main_thread.housekeeping();
    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "Main thread must request host restart when processor is poisoned"
    );

    // A second housekeeping call does not spuriously re-request while already requested
    state.restart_requested.store(false, Ordering::SeqCst);
    main_thread.housekeeping();
    assert!(
        !state.restart_requested.load(Ordering::SeqCst),
        "Main thread must not re-trigger restart request while already requested"
    );

    // 5. Host restarts plugin (deactivate -> activate)
    let mut restarted = perform_restart(&mut instance, started, &state, config);

    // After reactivation, status flag is cleared
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_PROCESSOR_POISONED),
        "Reactivation must clear RT_STATUS_PROCESSOR_POISONED flag"
    );

    // Main thread resets poison_restart_requested latch
    main_thread.housekeeping();

    // Clean processing resumes normally
    bufs.out_l.fill(0.0);
    bufs.out_r.fill(0.0);
    let post_restart_res = process_block_prealloc(&mut restarted, &mut bufs);
    assert!(
        post_restart_res.is_ok(),
        "Processing after clean restart must succeed"
    );
}

#[test]
fn test_reset_panic_poisons_processor_and_silences_subsequent_blocks() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    ensure_isolated_crash_dir();
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let config = audio_config();
    let state_ap = state.clone();

    let stopped = instance
        .activate(move |_, _| make_harness_audio_processor(&state_ap), config)
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    // Inject panic on reset
    shared
        .cold
        .test_reset_panic_injection
        .store(true, Ordering::Relaxed);

    // Reset encounters panic, catches it, sets poisoned = true
    started.reset();

    // Verify flag was set
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_PROCESSOR_POISONED),
        "RT_STATUS_PROCESSOR_POISONED bit must be set on reset panic"
    );

    // Subsequent process calls are contained and silenced
    let mut in_l = vec![0.5f32; BLOCK];
    let mut in_r = vec![0.5f32; BLOCK];
    let mut out_l = vec![1.0f32; BLOCK];
    let mut out_r = vec![1.0f32; BLOCK];

    let res = process_block(&mut started, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
    assert_eq!(res.unwrap(), ProcessStatus::Continue);

    for &s in &out_l {
        assert_eq!(s, 0.0, "Output L must be silenced after reset panic");
    }
    for &s in &out_r {
        assert_eq!(s, 0.0, "Output R must be silenced after reset panic");
    }

    // Calling reset again when poisoned is a no-op
    started.reset();
}

#[test]
fn test_deactivate_discards_dsp_pipeline_when_poisoned() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    ensure_isolated_crash_dir();
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let config = audio_config();
    let state_ap = state.clone();

    let stopped = instance
        .activate(move |_, _| make_harness_audio_processor(&state_ap), config)
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    // Inject panic to poison processor
    shared
        .cold
        .test_panic_injection
        .store(true, Ordering::Relaxed);

    let mut in_l = vec![0.0f32; BLOCK];
    let mut in_r = vec![0.0f32; BLOCK];
    let mut out_l = vec![0.0f32; BLOCK];
    let mut out_r = vec![0.0f32; BLOCK];
    let _ = process_block(&mut started, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_PROCESSOR_POISONED)
    );

    // Stop and deactivate
    let stopped_proc = started.stop_processing();
    instance.deactivate(stopped_proc);

    // Invariant: deactivated_dsp MUST be None when deactivated while poisoned!
    let saved_dsp = shared.cold.deactivated_dsp.lock().unwrap();
    assert!(
        saved_dsp.is_none(),
        "Deactivating a poisoned processor must discard the DSP pipeline (deactivated_dsp must be None)"
    );
}

#[test]
fn test_f64_audio_ports_silenced_on_poisoning() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    ensure_isolated_crash_dir();
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let config = audio_config();
    let state_ap = state.clone();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    let stopped = instance
        .activate(move |_, _| make_harness_audio_processor(&state_ap), config)
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    // Poison processor via injected panic
    shared
        .cold
        .test_panic_injection
        .store(true, Ordering::Relaxed);

    let mut in_l = vec![0.0f32; BLOCK];
    let mut in_r = vec![0.0f32; BLOCK];
    let mut out_l = vec![0.0f32; BLOCK];
    let mut out_r = vec![0.0f32; BLOCK];
    let _ = process_block(&mut started, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    // Setup an f64 output audio port filled with non-zero values (F-NP-R4)
    let mut out_l_f64 = vec![123.456f64; BLOCK];
    let mut out_r_f64 = vec![789.012f64; BLOCK];

    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut in_ch = [&mut in_l[..], &mut in_r[..]];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(in_ch.iter_mut().map(InputChannel::constant)),
    }]);
    let mut out_ch = [&mut out_l_f64[..], &mut out_r_f64[..]];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f64_output_only(out_ch.iter_mut().map(|s| &mut **s)),
    }]);
    let mut output_events_buffer = EventBuffer::new();
    let mut out_ev = OutputEvents::from_buffer(&mut output_events_buffer);

    let res = started.process(
        &input_audio,
        &mut output_audio,
        &InputEvents::empty(),
        &mut out_ev,
        None,
        None,
    );
    assert!(
        res.is_ok(),
        "Process must succeed with Ok in poisoned state"
    );

    // Verify f64 output buffers are completely silenced to 0.0f64
    for (i, &s) in out_l_f64.iter().enumerate() {
        assert_eq!(
            s, 0.0f64,
            "out_l_f64[{i}] must be silenced to 0.0f64 on poisoning"
        );
    }
    for (i, &s) in out_r_f64.iter().enumerate() {
        assert_eq!(
            s, 0.0f64,
            "out_r_f64[{i}] must be silenced to 0.0f64 on poisoning"
        );
    }
}

/// T-R5.1 / F-RA-05: Validates that on a host without timer-support and with GUI closed,
/// an audio processing panic triggers a single `request_callback()`, subsequent blocks remain
/// silenced with zero-alloc containment and do NOT repeat the callback request, and the
/// host's subsequent `call_on_main_thread_callback()` triggers `request_restart()` within <= 1 callback.
#[test]
fn test_poisoning_triggers_single_request_callback_and_restart_without_timer_support() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    ensure_isolated_crash_dir();

    // 1. Host harness configured with timer support disabled (no HostTimer extension)
    let state = CompleteHostState::new();
    state.enable_timer_support.store(false, Ordering::SeqCst);
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_custom_state(state);
    let config = audio_config();
    let state_ap = state.clone();

    // GUI is closed by default in headless harness (no timer, no GUI tick driving housekeeping)
    let stopped = instance
        .activate(move |_, _| make_harness_audio_processor(&state_ap), config)
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    assert!(
        shared.cold.is_processing.load(Ordering::Relaxed),
        "is_processing must be true after start_processing"
    );
    assert!(
        !state.callback_requested.load(Ordering::SeqCst),
        "callback_requested must be false initially"
    );
    assert!(
        !state.restart_requested.load(Ordering::SeqCst),
        "restart_requested must be false initially"
    );

    // 2. Inject audio processing panic
    shared
        .cold
        .test_panic_injection
        .store(true, Ordering::Relaxed);
    let mut bufs = crate::clap::test_util::StereoTestBuffers::new(BLOCK, 0.5f32, 0.5f32);
    bufs.out_l.fill(1.0f32);
    bufs.out_r.fill(1.0f32);

    let panic_res = process_block_prealloc(&mut started, &mut bufs);
    assert!(
        panic_res.is_err(),
        "First block must catch injected panic and return Err"
    );

    // Latch must be poisoned and callback must be requested exactly once
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_PROCESSOR_POISONED),
        "RT_STATUS_PROCESSOR_POISONED must be set"
    );
    assert!(
        state.callback_requested.load(Ordering::SeqCst),
        "host.request_callback() must be invoked on poisoning latch"
    );

    let callback_events_count = state
        .snapshot()
        .into_iter()
        .filter(|e| matches!(e, HostEvent::CallbackRequested))
        .count();
    assert_eq!(
        callback_events_count, 1,
        "request_callback() must be called exactly once upon poisoning"
    );

    // 3. Subsequent blocks while poisoned: zero-alloc containment, silence policy,
    // and MUST NOT call request_callback() again.
    bufs.out_l.fill(1.0);
    bufs.out_r.fill(1.0);
    assert_zero_alloc("poisoned containment block", || {
        let res = process_block_prealloc(&mut started, &mut bufs);
        assert_eq!(res.unwrap(), ProcessStatus::Continue);
    });

    for &s in bufs.out_l.iter().chain(bufs.out_r.iter()) {
        assert_eq!(s, 0.0, "Subsequent block must be silenced");
    }

    let callback_events_count_after = state
        .snapshot()
        .into_iter()
        .filter(|e| matches!(e, HostEvent::CallbackRequested))
        .count();
    assert_eq!(
        callback_events_count_after, 1,
        "Subsequent process() calls must NOT re-trigger request_callback()"
    );

    // 4. Host processes the callback request on the main thread:
    // With timer-support disabled and GUI closed, housekeeping() is executed via on_main_thread.
    assert!(
        !state.restart_requested.load(Ordering::SeqCst),
        "restart_requested must remain false before host callback executes"
    );

    instance.call_on_main_thread_callback();

    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "housekeeping via on_main_thread must request host restart within <= 1 callback"
    );

    let restart_events_count = state
        .snapshot()
        .into_iter()
        .filter(|e| matches!(e, HostEvent::RestartRequested))
        .count();
    assert_eq!(
        restart_events_count, 1,
        "request_restart() must be triggered exactly once"
    );

    // 5. Teardown / stop processing sets is_processing back to false
    let stopped_proc = started.stop_processing();
    assert!(
        !shared.cold.is_processing.load(Ordering::Relaxed),
        "is_processing must be false after stop_processing"
    );
    instance.deactivate(stopped_proc);
}

fn count_injected_panic_reports(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .map(|iter| {
            iter.filter_map(|e| e.ok())
                .filter(|e| {
                    std::fs::read_to_string(e.path())
                        .is_ok_and(|s| s.contains("Test injected audio processing panic"))
                })
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn test_rt_panic_report_is_persisted_only_by_main_thread_housekeeping() {
    let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    let _flush_guard = DeferredFlushExclusiveGuard::acquire();
    let dir = std::env::temp_dir().join(format!(
        "nam_plug_rt_defer_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let prev_crash_dir = std::env::var_os("NAM_CRASH_DIR");
    // SAFETY: test-only crash-directory override; serialized by TEST_MUTEX and restored by `CrashDirRestore` on drop.
    unsafe { std::env::set_var("NAM_CRASH_DIR", &dir) };
    struct CrashDirRestore(Option<std::ffi::OsString>);
    impl Drop for CrashDirRestore {
        fn drop(&mut self) {
            match self.0.take() {
                // SAFETY: restores the ambient crash-directory value under TEST_MUTEX.
                Some(prev) => unsafe { std::env::set_var("NAM_CRASH_DIR", prev) },
                // SAFETY: restores the ambient absence of the crash-directory override under TEST_MUTEX.
                None => unsafe { std::env::remove_var("NAM_CRASH_DIR") },
            }
        }
    }
    let _restore = CrashDirRestore(prev_crash_dir);
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let config = audio_config();
    let state_ap = state.clone();

    let stopped = instance
        .activate(move |_, _| make_harness_audio_processor(&state_ap), config)
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    // SAFETY: the pointers reference the live plugin instance owned by this test, which outlives both borrows; access is through atomics and interior mutability only.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: see above; the main-thread wrapper is reached through `&self` interior mutability.
    let main_thread = unsafe { &*extract_plugin_main_thread(&mut instance) };

    let mut bufs = crate::clap::test_util::StereoTestBuffers::new(BLOCK, 0.7f32, 0.7f32);
    neural_amp_modeler_rs::common::panic_hook::flush_deferred_panic_reports();
    let before = count_injected_panic_reports(&dir);

    shared
        .cold
        .test_panic_injection
        .store(true, Ordering::Relaxed);
    let res = process_block_prealloc(&mut started, &mut bufs);
    assert!(
        res.is_err(),
        "injected panic must surface as processing failure"
    );
    assert_eq!(
        count_injected_panic_reports(&dir),
        before,
        "the audio thread must not write the crash report synchronously"
    );

    main_thread.housekeeping();
    let after = count_injected_panic_reports(&dir);
    if after != before + 1 {
        let diag = format!(
            "before={before} after={after} dropped={} shutdown={} latch_armed={} res_err={}",
            neural_amp_modeler_rs::common::panic_hook::deferred_panic_reports_dropped(),
            neural_amp_modeler_rs::common::panic_hook::is_shutdown_in_progress(),
            shared.cold.test_panic_injection.load(Ordering::Relaxed),
            res.is_err(),
        );
        eprintln!("[DIAG] rt_panic_report {diag}");
        let _ = std::fs::create_dir_all("target/logs");
        let _ = std::fs::write("target/logs/poisoning-diag.log", format!("{diag}\n"));
    }
    assert_eq!(
        after,
        before + 1,
        "main-thread housekeeping must persist the deferred RT report exactly once (dropped={})",
        neural_amp_modeler_rs::common::panic_hook::deferred_panic_reports_dropped()
    );
}
