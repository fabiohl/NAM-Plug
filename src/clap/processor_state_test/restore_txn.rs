// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Transactional state restore — stage/commit/ack protocol.
//!
//! Verifies that under SPSC saturation the restore transaction is retained
//! whole (never partially published), UI/paths/hashes/params are published only
//! after the audio thread acks the generation, and a Full restore without a
//! model removes the RT model (does not leave the previous one).

use crate::clap::test_util::{self, StereoTestBuffers, TestHost};
use clack_host::prelude::*;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

const N: usize = 256;
const SR_48K: f64 = 48000.0;

fn audio_config(sample_rate: f64, max_frames: u32) -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate,
        min_frames_count: 1,
        max_frames_count: max_frames,
    }
}

fn model_path(name: &str) -> PathBuf {
    crate::clap::test_util::model_path(name)
}

fn process_block(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    bufs: &mut StereoTestBuffers,
) {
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
    let input_events = InputEvents::empty();
    let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
    started
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut output_events,
            None,
            None,
        )
        .unwrap();
}

fn main_thread_ptr(
    instance: &mut PluginInstance<TestHost>,
) -> *const crate::clap::plugin::NamClapMainThread<'static> {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned raw pointer is only dereferenced while the instance remains in scope.
    unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
        )
        .unwrap()
    }
}

fn load_state(instance: &mut PluginInstance<TestHost>, params: &ProcessingParams) {
    let state_ext = test_util::get_state_ext(instance);
    let state_bytes = serde_json::to_vec(params).unwrap();
    let handle = instance.plugin_handle();
    state_ext
        .load(&handle, &mut state_bytes.as_slice())
        .expect("state.load must succeed");
}

fn try_load_state(
    instance: &mut PluginInstance<TestHost>,
    params: &ProcessingParams,
) -> Result<(), clack_extensions::state::StateError> {
    let state_ext = test_util::get_state_ext(instance);
    let state_bytes = serde_json::to_vec(params).unwrap();
    let handle = instance.plugin_handle();
    state_ext.load(&handle, &mut state_bytes.as_slice())
}

/// Processes one block (applies any queued transaction) and runs one
/// housekeeping cycle (retries pushes and publishes acked restores).
fn settle(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    main_thread_ptr: *const crate::clap::plugin::NamClapMainThread<'static>,
    bufs: &mut StereoTestBuffers,
) {
    process_block(started, bufs);
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*main_thread_ptr };
    mt.housekeeping();
}

#[test]
fn test_restore_ui_not_published_until_ack() {
    let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
    let config = audio_config(SR_48K, N as u32);
    let stopped = plugin_instance.activate(|_, _| (), config).unwrap();
    let mut started = stopped.start_processing().unwrap();

    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    let main_thread_ptr = main_thread_ptr(&mut plugin_instance);
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*shared_ptr };

    // Saturate the SPSC command ring (capacity 256) so the restore txn cannot
    // be pushed immediately.
    {
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
        let mt = unsafe { &*main_thread_ptr };
        for _ in 0..256 {
            mt.cmd_producer
                .borrow_mut()
                .push_command(crate::clap::plugin::ClapParamPayload::LoadCabIr { pair: None })
                .expect("expected the first 256 pushes to succeed");
        }
    }

    // Load a Full restore (model + params) while the ring is saturated.
    let model = model_path("lstm.nam");
    let mut params = ProcessingParams::default();
    params.model_path = Some(model.clone());
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = crate::clap::test_util::asset_hash(&model);
    params.input_gain_db = 5.0;
    params.output_gain_db = -3.0;
    load_state(&mut plugin_instance, &params);

    // Stage phase: the whole transaction is retained; NOTHING is published yet.
    {
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
        let mt = unsafe { &*main_thread_ptr };
        assert!(
            mt.pending_restore.borrow().is_some(),
            "restore txn must be retained whole on SPSC full"
        );
    }
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed)),
        0.0,
        "params must NOT be published while the restore is pending"
    );
    assert!(
        shared.cold.ui_model_name.lock().unwrap().is_empty(),
        "ui_model_name must NOT be published while the restore is pending"
    );
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        0,
        "model_load_counter must NOT advance while the restore is pending"
    );

    // Drain the 256 saturated commands, then housekeeping retries the
    // transaction push (the ring now has room).
    //
    // Command Budgeting changed the drain rate for structural
    // bursts: at most one structural apply per callback, and same-kind
    // coalescible commands (LoadCabIr here) are superseded at the same rate
    // (1 apply + 1 superseded discard per block). 256 same-kind clears
    // therefore drain in 128 blocks, not 4×64.
    let mut bufs = StereoTestBuffers::new(N, 0.1, 0.1);
    for _ in 0..128 {
        process_block(&mut started, &mut bufs);
    }
    {
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
        let mt = unsafe { &*main_thread_ptr };
        mt.housekeeping();
    }

    // One more block applies the last deferred saturation command; a second
    // block applies the transaction atomically (generation advances). The
    // deferred clear is FIFO-before the txn, so it lands one block earlier.
    process_block(&mut started, &mut bufs);
    process_block(&mut started, &mut bufs);
    let applied_generation = shared.cold.last_applied_generation.load(Ordering::Relaxed);
    assert!(
        applied_generation > 0,
        "audio thread must apply the restore generation"
    );

    // Ack phase: housekeeping publishes the UI now that the ack landed.
    {
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
        let mt = unsafe { &*main_thread_ptr };
        mt.housekeeping();
    }
    assert!(
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
        unsafe { &*main_thread_ptr }
            .pending_restore
            .borrow()
            .is_none(),
        "pending restore must be consumed after ack"
    );

    let name = shared.cold.ui_model_name.lock().unwrap();
    assert_eq!(
        name.as_str(),
        "lstm.nam",
        "UI must publish the model name after ack"
    );
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed)),
        5.0,
        "params must be published after ack"
    );
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_output_gain.load(Ordering::Relaxed)),
        -3.0,
        "output gain must be published after ack"
    );
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        1,
        "model_load_counter must advance after ack"
    );
}

#[test]
fn test_restore_full_clear_removes_rt_model() {
    let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
    let config = audio_config(SR_48K, N as u32);
    let stopped = plugin_instance.activate(|_, _| (), config).unwrap();
    let mut started = stopped.start_processing().unwrap();

    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    let main_thread_ptr = main_thread_ptr(&mut plugin_instance);
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*shared_ptr };

    // 1. Load a model via a Full restore.
    let model = model_path("lstm.nam");
    let mut params = ProcessingParams::default();
    params.model_path = Some(model.clone());
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = crate::clap::test_util::asset_hash(&model);
    params.input_gain_db = 1.0;
    let mut bufs = StereoTestBuffers::new(N, 0.1, 0.1);
    load_state(&mut plugin_instance, &params);
    settle(&mut started, main_thread_ptr, &mut bufs);
    assert_eq!(
        shared.cold.ui_model_name.lock().unwrap().as_str(),
        "lstm.nam",
        "model must be applied and published"
    );

    // 2. Load a Full restore WITHOUT a model (explicit clear).
    let mut clear_params = ProcessingParams::default();
    clear_params.input_gain_db = 2.0;
    clear_params.output_gain_db = -1.0;
    load_state(&mut plugin_instance, &clear_params);
    settle(&mut started, main_thread_ptr, &mut bufs);

    // UI reflects the clear; params are still published (same transaction).
    assert!(
        shared.cold.ui_model_name.lock().unwrap().is_empty(),
        "Full clear must clear the UI model name"
    );
    assert_eq!(
        shared.cold.model_sample_rate.load(Ordering::Relaxed),
        48000,
        "model_sample_rate must reset on Full clear"
    );
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed)),
        2.0,
        "params must still be published for the clear restore"
    );

    // 3. Deactivate: the RT model must be gone — not the previous one.
    let stopped = started.stop_processing();
    plugin_instance.deactivate(stopped);
    let deactivated = shared.cold.deactivated_dsp.lock().unwrap();
    let deactivated = deactivated
        .as_ref()
        .expect("deactivated_dsp must be populated after deactivate");
    assert!(
        deactivated.model_l.is_none(),
        "Full clear must remove the RT model (previous model must not survive)"
    );
}

#[test]
fn test_restore_hash_rejected_keeps_previous_dsp() {
    let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
    let config = audio_config(SR_48K, N as u32);
    let stopped = plugin_instance.activate(|_, _| (), config).unwrap();
    let mut started = stopped.start_processing().unwrap();

    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    let main_thread_ptr = main_thread_ptr(&mut plugin_instance);
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*shared_ptr };

    // 1. Load a valid model (with hash) and settle it.
    let model = model_path("lstm.nam");
    let mut params = ProcessingParams::default();
    params.model_path = Some(model.clone());
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = crate::clap::test_util::asset_hash(&model);
    params.input_gain_db = 1.0;
    let mut bufs = StereoTestBuffers::new(N, 0.1, 0.1);
    load_state(&mut plugin_instance, &params);
    settle(&mut started, main_thread_ptr, &mut bufs);
    assert_eq!(
        shared.cold.ui_model_name.lock().unwrap().as_str(),
        "lstm.nam",
        "model must be applied and published"
    );
    let counter_after_valid = shared.cold.model_load_counter.load(Ordering::Relaxed);
    assert_eq!(counter_after_valid, 1);

    // 2. Restore the same path with the hash omitted → must be rejected
    //    (asset integrity requires a SHA-256 digest in the same cycle).
    let mut hashless = ProcessingParams::default();
    hashless.model_path = Some(model);
    hashless.model_basename = Some("lstm.nam".to_string());
    hashless.model_hash = None;
    hashless.input_gain_db = 42.0;
    hashless.output_gain_db = 13.0;
    assert!(
        try_load_state(&mut plugin_instance, &hashless).is_err(),
        "hashless restore must fail explicitly"
    );

    // 3. The previous DSP/UI/params are fully intact.
    settle(&mut started, main_thread_ptr, &mut bufs);
    assert_eq!(
        shared.cold.ui_model_name.lock().unwrap().as_str(),
        "lstm.nam",
        "UI must keep the previously restored model after a rejected restore"
    );
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        counter_after_valid,
        "model_load_counter must not advance on a rejected restore"
    );
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed)),
        1.0,
        "input gain must keep the previously restored value"
    );
}

#[test]
fn t9_2_preset_b_updates_saved_identity_and_empty_preset_preserves_a() {
    use clack_extensions::state_context::{PluginStateContext, StateContextType};

    let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    let main_thread_ptr = main_thread_ptr(&mut plugin_instance);
    // SAFETY: `plugin_instance` outlives `shared`.
    let shared = unsafe { &*shared_ptr };

    // 1. Load model A via Full restore (pre-activate local commit).
    let model_a = model_path("lstm.nam");
    let hash_a = test_util::asset_hash(&model_a).expect("hash model A");
    let mut params_a = ProcessingParams::default();
    params_a.model_path = Some(model_a.clone());
    params_a.model_basename = Some("lstm.nam".to_string());
    params_a.model_hash = Some(hash_a.clone());
    params_a.input_gain_db = 1.0;
    load_state(&mut plugin_instance, &params_a);

    // 2. Load a preset carrying NO model: identity A must be preserved.
    let state_ctx = plugin_instance
        .plugin_handle()
        .get_extension::<PluginStateContext>()
        .expect("PluginStateContext missing");
    let mut empty_preset = ProcessingParams::default();
    empty_preset.input_gain_db = 2.0;
    let empty_bytes = serde_json::to_vec(&empty_preset).unwrap();
    {
        let handle = plugin_instance.plugin_handle();
        state_ctx
            .load(
                &handle,
                &mut empty_bytes.as_slice(),
                StateContextType::ForPreset,
            )
            .expect("empty preset load must succeed");
    }
    {
        // SAFETY: `plugin_instance` outlives `mt`.
        let mt = unsafe { &*main_thread_ptr };
        assert_eq!(
            mt.params.borrow().model_basename.as_deref(),
            Some("lstm.nam")
        );
        assert_eq!(
            mt.params.borrow().model_hash.as_deref(),
            Some(hash_a.as_str())
        );
    }

    // 3. Load preset B replacing the model (via ForPreset portable identity).
    let model_b = model_path("wavenet_a1_standard.nam");
    let hash_b = test_util::asset_hash(&model_b).expect("hash model B");
    let mut preset_b = ProcessingParams::default();
    preset_b.model_basename = Some("wavenet_a1_standard.nam".to_string());
    preset_b.model_hash = Some(hash_b.clone());
    preset_b.model_search_paths = vec![model_b.parent().unwrap().to_path_buf()];
    preset_b.input_gain_db = 3.5;
    let preset_b_bytes = serde_json::to_vec(&preset_b).unwrap();
    {
        let handle = plugin_instance.plugin_handle();
        state_ctx
            .load(
                &handle,
                &mut preset_b_bytes.as_slice(),
                StateContextType::ForPreset,
            )
            .expect("preset B load must succeed");
    }

    // 4. Save Full state and verify persisted identity is B (never A).
    let mut saved = Vec::new();
    {
        let state_ext = test_util::get_state_ext(&mut plugin_instance);
        let handle = plugin_instance.plugin_handle();
        state_ext
            .save(&handle, &mut saved)
            .expect("state.save must succeed");
    }
    let saved_json: serde_json::Value = serde_json::from_slice(&saved).expect("valid state JSON");
    let params_val = saved_json.get("params").unwrap_or(&saved_json);
    assert_eq!(
        params_val.get("model_basename").and_then(|v| v.as_str()),
        Some("wavenet_a1_standard.nam"),
        "save after A -> preset B must persist model B, not A"
    );
    assert_eq!(
        params_val.get("model_hash").and_then(|v| v.as_str()),
        Some(hash_b.as_str()),
        "save after A -> preset B must persist hash B, not A"
    );
    assert_eq!(
        shared.cold.ui_model_name.lock().unwrap().as_str(),
        "wavenet_a1_standard.nam"
    );
}

#[test]
fn t9_2_stale_ack_and_rt_automation_are_preserved() {
    let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
    let config = audio_config(SR_48K, N as u32);
    let stopped = plugin_instance.activate(|_, _| (), config).unwrap();
    let mut started = stopped.start_processing().unwrap();

    let shared_ptr = test_util::extract_shared(&mut plugin_instance);
    let main_thread_ptr = main_thread_ptr(&mut plugin_instance);
    // SAFETY: `plugin_instance` outlives `shared`.
    let shared = unsafe { &*shared_ptr };
    let mut bufs = StereoTestBuffers::new(N, 0.0, 0.0);

    // 1. Apply restore B on RT, then simulate host automation C arriving in
    //    ui_to_rt before housekeeping processes B's ack.
    let mut params_b = ProcessingParams::default();
    params_b.input_gain_db = 4.0;
    params_b.output_gain_db = -2.0;
    load_state(&mut plugin_instance, &params_b);
    process_block(&mut started, &mut bufs);
    let applied_gen = shared.cold.last_applied_generation.load(Ordering::Acquire);
    assert!(applied_gen > 0);

    // Automation C updates input gain after RT applied B, before ack runs.
    let auto_c = 7.25f32;
    shared
        .ui_to_rt
        .param_input_gain
        .store(auto_c.to_bits(), Ordering::Relaxed);
    {
        // SAFETY: `plugin_instance` outlives `mt`.
        let mt = unsafe { &*main_thread_ptr };
        mt.housekeeping();
    }
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed)),
        auto_c,
        "ack publication must not overwrite newer RT automation"
    );

    // 2. Stale transaction below latest_restore_generation must be ignored.
    let newer_gen = applied_gen + 10;
    shared
        .cold
        .latest_restore_generation
        .store(newer_gen, Ordering::Release);
    shared
        .cold
        .rt_status
        .clear_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_STRUCTURAL_SUPERSEDED);
    {
        // SAFETY: `plugin_instance` outlives `mt`.
        let mt = unsafe { &*main_thread_ptr };
        let mut stale_params = ProcessingParams::default();
        stale_params.input_gain_db = -19.0;
        let stale_txn = crate::clap::plugin::RestoreTxn {
            generation: applied_gen,
            model: None,
            ir: None,
            params:
                neural_amp_modeler_rs::common::params::RtProcessingParams::from_processing_params(
                    &stale_params,
                ),
            calibration: Default::default(),
            gate_mode: Default::default(),
            cab_bypass: false,
            conditioning: None,
        };
        assert!(
            mt.cmd_producer
                .borrow_mut()
                .try_push_command(crate::clap::plugin::ClapParamPayload::RestoreTxn(stale_txn))
                .is_ok(),
            "push stale txn"
        );
    }
    process_block(&mut started, &mut bufs);
    assert!(
        shared
            .cold
            .rt_status
            .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_STRUCTURAL_SUPERSEDED),
        "RT must flag superseded stale restore transaction"
    );
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed)),
        auto_c,
        "stale restore transaction must not overwrite current input gain"
    );
}
