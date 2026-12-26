// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use crate::clap::extensions::params::PARAM_OVERSAMPLE;
use crate::clap::plugin::PendingRestartOs;
use crate::clap::test_util::{model_path, write_model_with_rate};
use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use neural_amp_modeler_rs::dsp::oversample::{OversampleFactor, convert_os_latency_to_host};
use std::sync::atomic::Ordering;

fn default_audio_config() -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 256,
        max_frames_count: 256,
    }
}

#[test]
fn test_thread_check_main_thread() {
    let (_entry, _host_info, _instance, state) = make_test_plugin_with_harness();
    assert!(
        state
            .main_thread_id
            .lock()
            .unwrap()
            .is_none_or(|id| id == std::thread::current().id()),
        "Harness must report is_main_thread=true for the test thread"
    );
}

#[test]
fn test_thread_check_audio_thread() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    state.set_audio_thread();
    let _stopped = instance
        .activate(
            |_, _| make_harness_audio_processor(&state),
            default_audio_config(),
        )
        .expect("activate failed");
    assert!(
        state
            .audio_thread_id
            .lock()
            .unwrap()
            .is_none_or(|id| id == std::thread::current().id()),
        "Harness must report is_audio_thread=true after set_audio_thread()"
    );
}

#[test]
fn test_oversample_change_triggers_restart_protocol() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();

    let n = 256;
    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: n as u32,
        max_frames_count: n as u32,
    };

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    let event = ParamValueEvent::new(0u32, ClapId::new(PARAM_OVERSAMPLE), Pckn::match_all(), 1.0);
    let mut event_buffer = EventBuffer::new();
    event_buffer.push(&event);
    let input_events = InputEvents::from_buffer(&event_buffer);

    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];
    let _ = process_block_harness(
        &mut started,
        &mut il,
        &mut ir,
        &mut ol,
        &mut or,
        Some(&input_events),
    );

    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "Plugin must call request_restart() when oversampling changes during active processing"
    );

    state.assert_event_occurred("RestartRequested", |e| {
        matches!(e, HostEvent::RestartRequested)
    });

    drop(started);
}

#[test]
fn test_restart_cycle_clean() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let started = stopped.start_processing().expect("start_processing failed");

    let mut started_after = perform_restart(&mut instance, started, &state, audio_config);

    let n = 256;
    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];
    let _ = process_block_harness(&mut started_after, &mut il, &mut ir, &mut ol, &mut or, None);

    assert!(
        !state.restart_requested.load(Ordering::SeqCst),
        "restart_requested should be cleared after perform_restart()"
    );
}

/// Oversample engine group-delay contribution (host-rate samples): Off = 0,
/// X2 = 12 (one half-band stage), X4 = 18 (two cascaded stages: 12 + 6 at host rate).
const OS_LATENCY_2X: u32 = 12;
const OS_LATENCY_4X: u32 = 18;

/// Reads the latency the host would receive via `PluginLatency::get()`.
fn plugin_latency_get(instance: &mut PluginInstance<CompleteHost>) -> u32 {
    let handle = instance.plugin_handle();
    let ext = handle
        .get_extension::<clack_extensions::latency::PluginLatency>()
        .expect("PluginLatency extension must be registered");
    ext.get(&handle)
}

/// Sends an oversampling parameter event through one audio block (host-event
/// path), mirroring `test_oversample_change_triggers_restart_protocol`.
fn send_oversample_request(
    started: &mut StartedPluginAudioProcessor<CompleteHost>,
    factor: OversampleFactor,
) {
    let event = ParamValueEvent::new(
        0u32,
        ClapId::new(PARAM_OVERSAMPLE),
        Pckn::match_all(),
        factor.to_f32() as f64,
    );
    let mut event_buffer = EventBuffer::new();
    event_buffer.push(&event);
    let input_events = InputEvents::from_buffer(&event_buffer);
    let mut il = vec![0.3f32; 256];
    let mut ir = vec![0.3f32; 256];
    let mut ol = vec![0.0f32; 256];
    let mut or = vec![0.0f32; 256];
    let _ = process_block_harness(
        started,
        &mut il,
        &mut ir,
        &mut ol,
        &mut or,
        Some(&input_events),
    );
}

/// Processes one audio block with no input events (used to drain the SPSC).
fn process_block_silent(started: &mut StartedPluginAudioProcessor<CompleteHost>) {
    let mut il = vec![0.3f32; 256];
    let mut ir = vec![0.3f32; 256];
    let mut ol = vec![0.0f32; 256];
    let mut or = vec![0.0f32; 256];
    let _ = process_block_harness(started, &mut il, &mut ir, &mut ol, &mut or, None);
}

/// Asserts the value a host would read (`PluginLatency::get()`) equals the
/// physical latency of the active filter chain: stream + cabsim + OS delay.
/// A removed notification or a diverging announced value fails the test.
fn assert_reported_latency_matches_physical(
    shared: &crate::clap::plugin::NamClapShared,
    instance: &mut PluginInstance<CompleteHost>,
    expected_os_latency: u32,
) {
    let reported = plugin_latency_get(instance);
    let stream = shared.cold.current_stream_latency.load(Ordering::Relaxed);
    let cabsim = shared.cold.current_cabsim_latency.load(Ordering::Relaxed);
    assert_eq!(
        reported,
        stream + cabsim + expected_os_latency,
        "announced latency must equal the physical filter-chain latency \
         (stream={stream} + cabsim={cabsim} + os={expected_os_latency})"
    );
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        reported,
        "PluginLatency::get() must match the published current_latency"
    );
}

/// Deterministic CLAP latency notification harness.
///
/// Induces real structural transitions (OS Off→2x→4x, a same-latency model
/// swap, a latency-changing 44.1k model over a 48k host) and asserts:
///   - `HostLatency::changed()` fires exactly once per applied latency change;
///   - no notification fires while a restart is pending, for a same-latency
///     swap, for a coalesced round-trip, or for repeated housekeeping;
///   - the announced value (`PluginLatency::get()`) equals the physical
///     filter-chain latency after every transition.
#[test]
fn test_latency_changed_notification() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    // 48 kHz host, no model/IR, OS Off → 0 latency, no notification.
    instance.call_on_main_thread_callback();
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        0,
        "initial 0-sample latency must not notify"
    );
    assert_eq!(plugin_latency_get(&mut instance), 0);

    // ── Off → X2 ──────────────────────────────────────────────────────────
    send_oversample_request(&mut started, OversampleFactor::X2);
    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "OS change must request a host restart"
    );
    assert_eq!(
        PendingRestartOs::load(&shared.cold.pending_restart_os_factor, Ordering::Relaxed),
        PendingRestartOs::Pending(OversampleFactor::X2)
    );
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        0,
        "latency must not change while the restart is pending"
    );
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        0,
        "no notification while the restart is pending"
    );

    let mut started = perform_restart(&mut instance, started, &state, audio_config);
    instance.call_on_main_thread_callback();
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        OS_LATENCY_2X
    );
    assert_reported_latency_matches_physical(shared, &mut instance, OS_LATENCY_2X);
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        1,
        "exactly one LatencyChanged after the X2 restart"
    );

    // ── X2 → X4 ───────────────────────────────────────────────────────────
    send_oversample_request(&mut started, OversampleFactor::X4);
    assert!(state.restart_requested.load(Ordering::SeqCst));
    assert_eq!(
        PendingRestartOs::load(&shared.cold.pending_restart_os_factor, Ordering::Relaxed),
        PendingRestartOs::Pending(OversampleFactor::X4)
    );
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        OS_LATENCY_2X,
        "latency must stay at X2 while X4 is pending"
    );
    assert_eq!(state.latency_changed_count.load(Ordering::SeqCst), 1);

    let mut started = perform_restart(&mut instance, started, &state, audio_config);
    instance.call_on_main_thread_callback();
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        OS_LATENCY_4X
    );
    assert_reported_latency_matches_physical(shared, &mut instance, OS_LATENCY_4X);
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        2,
        "exactly two LatencyChanged after the X4 restart"
    );

    // ── Coalescing: a burst that ends at the current factor must not notify ──
    send_oversample_request(&mut started, OversampleFactor::X2);
    send_oversample_request(&mut started, OversampleFactor::X4);
    send_oversample_request(&mut started, OversampleFactor::X2);
    send_oversample_request(&mut started, OversampleFactor::X4);
    assert_eq!(
        PendingRestartOs::load(&shared.cold.pending_restart_os_factor, Ordering::Relaxed),
        PendingRestartOs::Pending(OversampleFactor::X4),
        "latest-wins coalescing must leave the X4 factor pending"
    );
    let mut started = perform_restart(&mut instance, started, &state, audio_config);
    instance.call_on_main_thread_callback();
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        2,
        "a coalesced round-trip landing on the current factor must not notify"
    );

    // ── Same-latency model swap (48k over 48k): continuous, silent ─────────
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    let base = model_path("lstm.nam");
    assert!(base.exists(), "lstm.nam fixture missing");
    mt.load_model(&base).expect("load same-rate model");
    assert!(
        !state.restart_requested.load(Ordering::SeqCst),
        "same-latency model swap must not request a restart"
    );
    assert!(
        mt.staged_swap.borrow().is_none(),
        "same-latency swap must not be staged"
    );
    process_block_silent(&mut started);
    instance.call_on_main_thread_callback();
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        2,
        "a model swap that keeps the latency unchanged must not notify"
    );
    assert_reported_latency_matches_physical(shared, &mut instance, OS_LATENCY_4X);

    // Prove the continuous swap landed on the audio thread: the installed
    // model generation must be 1 (the 48k model), with zero latency change.
    let stopped = started.stop_processing();
    instance.deactivate(stopped);
    let guard = shared.cold.deactivated_dsp.lock().unwrap();
    let deact = guard.as_ref().expect("deactivated state missing");
    assert_eq!(
        deact.model_generation, 1,
        "the same-latency 48k model must be installed on the audio thread"
    );
    drop(guard);
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("reactivate after same-latency swap failed");
    started = stopped
        .start_processing()
        .expect("restart processing failed");

    // ── 44.1k model over 48k host: latency-changing → staged + one notify ──
    let model_44k = write_model_with_rate(&base, 44100);
    let stream_44k_latency = crate::clap::plugin::build_stream_adapter(48000, 44100, 256)
        .expect("build 44.1k stream adapter")
        .latency_samples();
    assert!(
        stream_44k_latency > 0,
        "44.1k over 48k must add stream latency"
    );

    mt.load_model(&model_44k).expect("load 44.1k model");
    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "rate-changing model load must request a host restart"
    );
    assert!(
        mt.staged_swap
            .borrow()
            .as_ref()
            .and_then(|s| s.model.as_ref())
            .is_some(),
        "44.1k model must be staged for the restart"
    );
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        OS_LATENCY_4X,
        "latency must stay at X4 while the model restart is pending"
    );
    assert_eq!(state.latency_changed_count.load(Ordering::SeqCst), 2);
    instance.call_on_main_thread_callback();
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        2,
        "no notification while the latency-changing swap is pending"
    );

    // The oversampler's group delay is measured at the *model* rate, so a
    // 44.1 kHz model on a 48 kHz host must declare it in host samples:
    // `ceil(18 * 48000 / 44100) = 20`.
    let os_latency_44k = convert_os_latency_to_host(OS_LATENCY_4X, 48000, 44100);
    assert_eq!(
        os_latency_44k, 20,
        "the 4x group delay must be converted to host samples"
    );
    let expected_latency = os_latency_44k + stream_44k_latency;
    let _started = perform_restart(&mut instance, started, &state, audio_config);
    instance.call_on_main_thread_callback();
    assert_eq!(
        shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
        expected_latency
    );
    assert_reported_latency_matches_physical(shared, &mut instance, os_latency_44k);
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        3,
        "exactly three LatencyChanged across the three latency transitions"
    );

    // ── No spam: repeated housekeeping without a latency change ────────────
    for _ in 0..4 {
        instance.call_on_main_thread_callback();
    }
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        3,
        "housekeeping without a latency change must not spam notifications"
    );

    // ── Ordering invariant: every LatencyChanged is preceded by a restart ──
    let mut restarts = 0u32;
    let mut changes = 0u32;
    for event in state.snapshot() {
        match event {
            HostEvent::RestartRequested => restarts += 1,
            HostEvent::LatencyChanged => {
                changes += 1;
                assert!(
                    restarts >= changes,
                    "LatencyChanged must be preceded by a RestartRequested"
                );
            }
            _ => {}
        }
    }
    assert_eq!(
        changes, 3,
        "exactly one LatencyChanged per applied latency transition"
    );

    let _ = std::fs::remove_file(&model_44k);
}

#[test]
fn test_tail_changed_on_cabsim_load() {
    let state = CompleteHostState::new();
    let mut ap = CompleteHostAudioProcessor::new(&state);

    // Verify HostTailImpl records events and increments counter
    ap.changed();
    ap.changed();

    state.assert_event_occurred("TailChanged", |e| matches!(e, HostEvent::TailChanged));
    assert_eq!(state.tail_changed_count.load(Ordering::SeqCst), 2);

    // Note: Full integration test (IR load via SPSC → HostTail::changed())
    // requires a model fixture and the LoadCabIr command path through the
    // SPSC channel. The harness infrastructure itself is validated here.
}

#[test]
fn test_command_queue_no_overflow_under_automation_burst() {
    use crate::clap::extensions::params::{PARAM_GATE_THRESH, PARAM_INPUT_GAIN, PARAM_OUTPUT_GAIN};

    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let n = 64;
    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: n as u32,
        max_frames_count: n as u32,
    };

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    let mut event_buffer = EventBuffer::new();
    for i in 0..50 {
        let param_id = [PARAM_INPUT_GAIN, PARAM_OUTPUT_GAIN, PARAM_GATE_THRESH][i % 3];
        let value = (i as f64) / 50.0;
        event_buffer.push(&ParamValueEvent::new(
            i as u32,
            ClapId::new(param_id),
            Pckn::match_all(),
            value,
        ));
    }
    let input_events = InputEvents::from_buffer(&event_buffer);

    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];
    let _ = process_block_harness(
        &mut started,
        &mut il,
        &mut ir,
        &mut ol,
        &mut or,
        Some(&input_events),
    );
}

#[test]
fn test_full_lifecycle_smoke() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    let n = 256;
    for _ in 0..4 {
        let mut il = vec![0.3f32; n];
        let mut ir = vec![0.3f32; n];
        let mut ol = vec![0.0f32; n];
        let mut or = vec![0.0f32; n];
        let _ = process_block_harness(&mut started, &mut il, &mut ir, &mut ol, &mut or, None);
    }

    let stopped = started.stop_processing();
    instance.deactivate(stopped);

    let events = state.snapshot();
    assert!(
        !events.is_empty(),
        "Harness should have recorded events during lifecycle.\nEvents: {events:#?}"
    );
}

#[test]
fn test_host_log_captures_plugin_messages() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    let n = 256;
    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];
    let _ = process_block_harness(&mut started, &mut il, &mut ir, &mut ol, &mut or, None);

    drop(started);

    state.assert_event_occurred("PluginLog", |e| matches!(e, HostEvent::PluginLog { .. }));
}

#[test]
fn test_dual_instance_harness() {
    let (_entry_a, _host_info_a, mut inst_a, state_a) = make_test_plugin_with_harness();
    let (_entry_b, _host_info_b, mut inst_b, state_b) = make_test_plugin_with_harness();

    let audio_config = default_audio_config();
    let stopped_a = inst_a
        .activate(|_, _| make_harness_audio_processor(&state_a), audio_config)
        .expect("activate A failed");
    let stopped_b = inst_b
        .activate(|_, _| make_harness_audio_processor(&state_b), audio_config)
        .expect("activate B failed");

    let mut started_a = stopped_a.start_processing().expect("start A failed");
    let mut started_b = stopped_b.start_processing().expect("start B failed");

    let n = 256;
    for _ in 0..2 {
        let mut il = vec![0.3f32; n];
        let mut ir = vec![0.3f32; n];
        let mut ol = vec![0.0f32; n];
        let mut or = vec![0.0f32; n];
        let _ = process_block_harness(&mut started_a, &mut il, &mut ir, &mut ol, &mut or, None);
    }
    for _ in 0..2 {
        let mut il = vec![0.5f32; n];
        let mut ir = vec![0.5f32; n];
        let mut ol = vec![0.0f32; n];
        let mut or = vec![0.0f32; n];
        let _ = process_block_harness(&mut started_b, &mut il, &mut ir, &mut ol, &mut or, None);
    }

    let stopped_a = started_a.stop_processing();
    let stopped_b = started_b.stop_processing();
    inst_a.deactivate(stopped_a);
    inst_b.deactivate(stopped_b);

    assert!(!state_a.snapshot().is_empty());
    assert!(!state_b.snapshot().is_empty());
}

/// The harness event log must stay lossless and deterministic when host
/// callbacks record events concurrently (host main thread vs. audio thread).
/// Each writer owns a disjoint `param_id` range, so a sorted snapshot must
/// reproduce the exact `0..N` sequence with zero dropped or torn records.
#[test]
fn test_event_log_atomicity_under_concurrent_recording() {
    let state = CompleteHostState::new();

    const WRITERS: usize = 4;
    const EVENTS_PER_WRITER: usize = 250;

    std::thread::scope(|scope| {
        let state = &state;
        for writer in 0..WRITERS {
            scope.spawn(move || {
                for i in 0..EVENTS_PER_WRITER {
                    state.record(HostEvent::ParamsClear {
                        param_id: (writer * EVENTS_PER_WRITER + i) as u32,
                    });
                }
            });
        }
    });

    let snapshot = state.snapshot();
    assert_eq!(
        snapshot.len(),
        WRITERS * EVENTS_PER_WRITER,
        "no recorded event may be lost"
    );

    let mut param_ids: Vec<u32> = snapshot
        .iter()
        .map(|event| match event {
            HostEvent::ParamsClear { param_id } => *param_id,
            other => panic!("unexpected event recorded: {other:?}"),
        })
        .collect();
    param_ids.sort_unstable();
    for (index, param_id) in param_ids.iter().enumerate() {
        assert_eq!(
            *param_id, index as u32,
            "every event must be unique and intact"
        );
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Watchdog Timer Surveillance Tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_watchdog_timer_registration_contract() {
    let (_entry, _host_info, instance, state) = make_test_plugin_with_harness();
    let timers = state.registered_timers.lock().unwrap().clone();
    assert_eq!(
        timers.len(),
        1,
        "Plugin must register exactly one periodic watchdog timer"
    );
    // Measured: period=250 ms watchdog interval
    assert_eq!(timers[0].1, 250, "Watchdog timer period must be 250 ms");

    let timer_id = timers[0].0;
    drop(instance);
    let unregistered = state.unregistered_timers.lock().unwrap().clone();
    assert!(
        unregistered.contains(&timer_id),
        "Watchdog timer must be unregistered on plugin destroy"
    );
}

#[test]
fn test_watchdog_timer_detects_poisoned_processor_and_requests_restart() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let _started = stopped.start_processing().expect("start_processing failed");

    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // Simulate RT processor poisoning via atomic bitmask
    shared
        .cold
        .rt_status
        .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_PROCESSOR_POISONED);

    assert!(
        shared
            .cold
            .rt_status
            .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_PROCESSOR_POISONED),
        "RT_STATUS_PROCESSOR_POISONED must be set"
    );
    assert!(
        !state.restart_requested.load(Ordering::SeqCst),
        "Restart must not be requested prior to main-thread housekeeping"
    );

    // Fire watchdog timer tick (simulating DAW timer driver without GUI/events)
    fire_registered_timer(&mut instance, &state);

    // Measured: request_restart fired within 1 timer tick (250 ms period)
    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "Watchdog timer must trigger request_restart() upon detecting poisoned processor"
    );
    state.assert_event_occurred("RestartRequested", |e| {
        matches!(e, HostEvent::RestartRequested)
    });

    // Verify error was logged to the host
    state.assert_event_occurred("PoisoningErrorLog", |e| {
        matches!(e, HostEvent::PluginLog { severity, message } if *severity == LogSeverity::Error && message.contains("processor is poisoned"))
    });
}

#[test]
fn test_watchdog_timer_syncs_latency_without_other_stimulus() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    // Initially 0 latency, no notification
    assert_eq!(state.latency_changed_count.load(Ordering::SeqCst), 0);
    assert_eq!(plugin_latency_get(&mut instance), 0);

    // Request oversampling change to 2x (adds latency)
    send_oversample_request(&mut started, OversampleFactor::X2);
    assert!(state.restart_requested.load(Ordering::SeqCst));

    // Perform host restart: deactivate -> activate -> start_processing.
    // Per CLAP 1.2.2, `activate()` immediately syncs `PluginLatency::get()` and emits
    // `HostLatency::changed()` without requiring any main-thread or timer stimulus.
    let started = perform_restart(&mut instance, started, &state, audio_config);
    let _ = started;

    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        1,
        "activate() must emit HostLatency::changed() immediately on latency change"
    );
    assert_eq!(
        plugin_latency_get(&mut instance),
        OS_LATENCY_2X,
        "Announced plugin latency must match active oversample latency immediately after activate()"
    );

    // Firing the registered watchdog timer outside activate() must NOT emit another
    // `HostLatency::changed()` (CLAP forbids calling it outside `activate()`).
    fire_registered_timer(&mut instance, &state);
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        1,
        "Watchdog timer must not re-emit HostLatency::changed() outside activate()"
    );
}

#[test]
fn test_housekeeping_requests_restart_instead_of_illegal_latency_changed() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let audio_config = default_audio_config();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let _started = stopped.start_processing().expect("start_processing failed");

    assert_eq!(state.latency_changed_count.load(Ordering::SeqCst), 0);
    assert!(!state.restart_requested.load(Ordering::SeqCst));

    // Simulate an active RT latency divergence after activate().
    shared.rt_to_ui.current_latency.store(16, Ordering::Relaxed);
    instance.call_on_main_thread_callback();

    // CLAP 1.2.2 contract: never call HostLatency::changed() outside activate();
    // instead request a restart once so the host re-activates cleanly.
    assert_eq!(
        state.latency_changed_count.load(Ordering::SeqCst),
        0,
        "HostLatency::changed() must NEVER be called outside activate()"
    );
    assert!(
        state.restart_requested.load(Ordering::SeqCst),
        "Active latency divergence must request host restart"
    );
}

#[test]
fn test_watchdog_timer_drains_gc_channel() {
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };

    // Fill the GC queue with 30 items before activation
    {
        let mut tx_guard = shared.cold.gc_tx.lock().unwrap();
        let tx = tx_guard.as_mut().expect("gc_tx present in ColdShared");
        for _ in 0..30 {
            let item = neural_amp_modeler_rs::common::spsc::GcItem::CabSimSwap(Box::new(
                neural_amp_modeler_rs::common::spsc::CabSimSwapPayload::new(42, None),
            ));
            let _ = tx.push(item);
        }
    }

    assert_eq!(
        shared.cold.rt_status.drains.load(Ordering::Relaxed),
        0,
        "GC drains must start at 0"
    );

    // Fire watchdog timer tick without GUI or process invocation
    fire_registered_timer(&mut instance, &state);

    // Measured: drains=30 after single timer tick
    assert_eq!(
        shared.cold.rt_status.drains.load(Ordering::Relaxed),
        30,
        "Watchdog timer must drain in-flight GC items from SPSC channel"
    );
}

#[test]
fn test_watchdog_timer_unsupported_host_graceful_degradation() {
    let state = CompleteHostState::new();
    state.enable_timer_support.store(false, Ordering::SeqCst);
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_custom_state(state);

    // Measured: 0 registered timers when host does not support timer extension
    assert!(
        state.registered_timers.lock().unwrap().is_empty(),
        "No timer registered if host lacks clap_host_timer_support"
    );

    let audio_config = default_audio_config();
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    // Verify audio processing continues to work normally
    let n = 256;
    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];
    let _ = process_block_harness(&mut started, &mut il, &mut ir, &mut ol, &mut or, None);

    // Event-driven housekeeping still works
    instance.call_on_main_thread_callback();
}

#[test]
fn test_watchdog_timer_register_error_graceful_degradation() {
    let state = CompleteHostState::new();
    state.timer_register_error.store(true, Ordering::SeqCst);
    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_custom_state(state);

    // Measured: 0 registered timers when register_timer returns error
    assert!(
        state.registered_timers.lock().unwrap().is_empty(),
        "No timer registered if host register_timer fails"
    );

    // Host log must receive a warning describing the registration failure
    state.assert_event_occurred("TimerRegisterWarning", |e| {
        matches!(e, HostEvent::PluginLog { severity, message } if *severity == LogSeverity::Warning && message.contains("Failed to register") && message.contains("watchdog timer"))
    });

    let audio_config = default_audio_config();
    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let mut started = stopped.start_processing().expect("start_processing failed");

    // Audio processing continues unaffected
    let n = 256;
    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];
    let _ = process_block_harness(&mut started, &mut il, &mut ir, &mut ol, &mut or, None);
}

/// Verifies non-blocking `housekeeping()` dispatch of a model load request to
/// the asynchronous `nam-model-loader` worker.
///
/// Pre-warms one idle `housekeeping()` tick, enqueues a large model into
/// `pending_model_requests`, triggers the `housekeeping()` main-thread callback
/// that accepts and dispatches it, and asserts deterministically that the load
/// was handed off to the worker (`model_worker_busy == true`, pending queue
/// drained) rather than executed inline (`model_load_counter == 0`). Also
/// records the elapsed wall-clock time for observability without failing on
/// shared CI scheduler preemption during OS thread creation.
#[test]
fn baselined_housekeeping_load_blocking_time() {
    use crate::clap::plugin::shared::{ModelRequestOrigin, PendingModelRequest};

    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*extract_plugin_shared(&mut instance) };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*extract_plugin_main_thread(&mut instance) };
    let audio_config = default_audio_config();

    let stopped = instance
        .activate(|_, _| make_harness_audio_processor(&state), audio_config)
        .expect("activate failed");
    let _started = stopped.start_processing().expect("start_processing failed");

    // Pre-warm one-time idle housekeeping state before measuring dispatch.
    instance.call_on_main_thread_callback();

    let model = model_path("a2_example.nam");
    shared
        .cold
        .pending_model_requests
        .lock()
        .unwrap()
        .push_back(PendingModelRequest {
            path: model,
            origin: ModelRequestOrigin::Gui,
        });
    shared.cold.ui_dialog_open.store(true, Ordering::SeqCst);

    let start = std::time::Instant::now();
    instance.call_on_main_thread_callback();
    let elapsed = start.elapsed();

    // Non-blocking gate: the timed callback only *accepts and dispatches* the load
    // to the `nam-model-loader` worker, so `prepare_model` never runs on the main thread.
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        0,
        "the timed callback must not have loaded the model synchronously — \
         the async loader must own the prepare phase"
    );
    assert!(
        mt.model_worker_busy.get(),
        "the timed callback must have dispatched the request to the async \
         `nam-model-loader` worker (not left it queued or run inline)"
    );
    assert!(
        mt.pending_async_loads.borrow().is_empty(),
        "the pending async load queue must be drained once the worker accepts the job"
    );

    let ms = elapsed.as_secs_f64() * 1e3;
    eprintln!(
        "[Load gate] housekeeping() during async model load (a2_example.nam): {ms:.3} ms \
         (async_dispatched=true)"
    );

    // Drive the loader to completion and confirm the model was adopted.
    crate::clap::test_util::drain_async_model_loading(&mut instance, shared);
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        1,
        "the async loader must adopt the model within the driver timeout"
    );
    assert!(
        !mt.model_worker_busy.get(),
        "the async loader must clear model_worker_busy after completing the load"
    );
}
