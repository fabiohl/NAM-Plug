// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Cross-Machine Simulation and Corrupted Asset Test Suite.
//!
//! Simulates real-world error scenarios: truncated files, malformed payloads,
//! missing assets, cross-machine portable search, and corrupted model weights.
//! All error paths must result in graceful rejection without altering active
//! DSP state or producing panics / buffer overflows.

use clack_host::prelude::*;
use nam_plug::clap::test_util;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

fn model_fixture(name: &str) -> PathBuf {
    crate::common::fixtures::model_path(name)
}

/// Minimal audio process helper — verifies DSP is alive and produces finite output.
fn process_one_block(started: &mut StartedPluginAudioProcessor<test_util::TestHost>, n: usize) {
    let mut il = vec![0.3f32; n];
    let mut ir = vec![0.3f32; n];
    let mut ol = vec![0.0f32; n];
    let mut or = vec![0.0f32; n];

    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);

    let in_ch = [il.as_mut_slice(), ir.as_mut_slice()];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            in_ch.into_iter().map(InputChannel::constant),
        ),
    }]);
    let out_ch = [ol.as_mut_slice(), or.as_mut_slice()];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
    }]);
    let mut output_events_buffer = EventBuffer::new();
    let mut out_ev = OutputEvents::from_buffer(&mut output_events_buffer);

    started
        .process(
            &input_audio,
            &mut output_audio,
            &InputEvents::empty(),
            &mut out_ev,
            None,
            None,
        )
        .expect("process should not panic after failed state restore");

    for &sample in &ol {
        assert!(
            sample.is_finite(),
            "output must be finite after failed restore"
        );
    }
    for &sample in &or {
        assert!(
            sample.is_finite(),
            "output must be finite after failed restore"
        );
    }
}

/// Assert that the old state is fully preserved after a failed restore.
fn assert_old_state_preserved(
    shared: &nam_plug::clap::plugin::NamClapShared,
    expected_name: &str,
    expected_counter: u32,
) {
    let ui_name = shared.cold.ui_model_name.lock().unwrap();
    assert!(
        !ui_name.is_empty(),
        "ui_model_name must be preserved after failed restore (was '{}')",
        ui_name.as_str()
    );
    assert_eq!(
        ui_name.as_str(),
        expected_name,
        "ui_model_name should be original model name after failed restore"
    );
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(RT_STATUS_MODEL_LOAD_FAILED),
        "RT_STATUS_MODEL_LOAD_FAILED must NOT be set — DSP was never touched"
    );
    assert_eq!(
        shared.cold.model_load_counter.load(Ordering::Relaxed),
        expected_counter,
        "model_load_counter must not change after failed restore"
    );
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[test]
fn test_zero_byte_state_payload_is_rejected() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let state_ext = test_util::get_state_ext(&mut instance);
    let empty: &[u8] = &[];
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut std::io::Cursor::new(empty));
    assert!(result.is_err(), "Empty state payload must be rejected");
}

#[test]
fn test_malformed_json_state_is_rejected() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let state_ext = test_util::get_state_ext(&mut instance);

    // Garbage bytes
    let garbage = b"not-valid-json-at-all-!!!!";
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut std::io::Cursor::new(garbage));
    assert!(result.is_err(), "Garbage bytes must be rejected");

    // Valid JSON envelope with corrupted params
    let corrupted = br#"{"version":1,"params":{"input_gain_db":"not_a_number","model_path":null}}"#;
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut std::io::Cursor::new(corrupted));
    assert!(result.is_err(), "Corrupted JSON params must be rejected");
}

#[test]
fn test_missing_model_path_is_rejected_and_keeps_old_dsp() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared_ptr = test_util::extract_shared(&mut instance);
    // SAFETY: `shared_ptr` points to the live plugin instance's shared state; the instance outlives these assertions and the dereference is read-only through interior-mutable fields.
    let shared = unsafe { &*shared_ptr };

    // Load valid model first
    let model_a = model_fixture("wavenet_a1_standard.nam");
    let mut params_a = ProcessingParams::default();
    params_a.model_path = Some(model_a.clone());
    params_a.model_basename = Some("wavenet_a1_standard.nam".to_string());
    params_a.model_hash = test_util::asset_hash(&model_a);
    params_a.input_gain_db = 0.0;
    params_a.output_gain_db = 0.0;
    params_a.gate_threshold_db = -90.0;
    params_a.bypass = false;

    let state_ext = test_util::get_state_ext(&mut instance);
    let state_bytes = serde_json::to_vec(&params_a).unwrap();
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut state_bytes.as_slice())
            .expect("load model A should succeed");
    }

    // Activate and process
    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 256,
        max_frames_count: 256,
    };
    let stopped = instance.activate(|_, _| (), audio_config).unwrap();
    let mut started = stopped.start_processing().unwrap();
    let n = 256;

    for _ in 0..4 {
        process_one_block(&mut started, n);
    }

    let model_a_name = shared.cold.ui_model_name.lock().unwrap().clone();
    let model_a_counter = shared.cold.model_load_counter.load(Ordering::Relaxed);

    // Attempt bad load
    let mut bad_params = ProcessingParams::default();
    bad_params.model_path = Some(PathBuf::from("/nonexistent/model_x.nam"));
    bad_params.model_basename = Some("model_x.nam".to_string());
    bad_params.model_search_paths = vec![];
    bad_params.input_gain_db = 99.0;
    bad_params.output_gain_db = 99.0;
    bad_params.gate_threshold_db = -10.0;
    bad_params.bypass = true;

    let state_bad = serde_json::to_vec(&bad_params).unwrap();
    {
        let state_ext = test_util::get_state_ext(&mut instance);
        let handle = instance.plugin_handle();
        let result = state_ext.load(&handle, &mut state_bad.as_slice());
        assert!(result.is_err(), "Missing model path must return Err");
    }

    process_one_block(&mut started, n);
    assert_old_state_preserved(shared, &model_a_name, model_a_counter);
    instance.deactivate(started.stop_processing());
}

#[test]
fn test_corrupted_model_weights_rejected_gracefully() {
    let original = model_fixture("wavenet_a1_standard.nam");
    let bytes = std::fs::read(&original).expect("failed to read model fixture");
    let mut corrupted = bytes.clone();
    let start = (bytes.len() / 3).max(1);
    let end = (bytes.len() * 2 / 3).max(start + 1);
    corrupted[start..end].fill(0xFF);
    let tmp_dir = crate::common::temp_dir::UniqueTempDir::new("nam_test_corrupted")
        .expect("create unique temp dir");
    let corrupted_path = tmp_dir.path().join("corrupted.nam");
    std::fs::write(&corrupted_path, &corrupted).expect("write corrupted model");

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared_ptr = test_util::extract_shared(&mut instance);
    // SAFETY: `shared_ptr` points to the live plugin instance's shared state; the instance outlives these assertions and the dereference is read-only through interior-mutable fields.
    let shared = unsafe { &*shared_ptr };

    let model_a = model_fixture("lstm.nam");
    let mut params_a = ProcessingParams::default();
    params_a.model_path = Some(model_a.clone());
    params_a.model_basename = Some("lstm.nam".to_string());
    params_a.model_hash = test_util::asset_hash(&model_a);

    let state_ext = test_util::get_state_ext(&mut instance);
    let state_bytes = serde_json::to_vec(&params_a).unwrap();
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut state_bytes.as_slice())
            .expect("load model A");
    }

    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 256,
        max_frames_count: 256,
    };
    let stopped = instance.activate(|_, _| (), audio_config).unwrap();
    let mut started = stopped.start_processing().unwrap();
    let n = 256;
    for _ in 0..4 {
        process_one_block(&mut started, n);
    }

    let model_a_name = shared.cold.ui_model_name.lock().unwrap().clone();
    let model_a_counter = shared.cold.model_load_counter.load(Ordering::Relaxed);

    let mut bad_params = ProcessingParams::default();
    bad_params.model_path = Some(corrupted_path.clone());
    let bad_bytes = serde_json::to_vec(&bad_params).unwrap();
    {
        let state_ext = test_util::get_state_ext(&mut instance);
        let handle = instance.plugin_handle();
        let result = state_ext.load(&handle, &mut bad_bytes.as_slice());
        assert!(result.is_err(), "Corrupted model weights must return Err");
    }

    process_one_block(&mut started, n);
    assert_old_state_preserved(shared, &model_a_name, model_a_counter);
    instance.deactivate(started.stop_processing());
}

#[test]
fn test_truncated_model_file_rejected_gracefully() {
    let original = model_fixture("wavenet_a1_standard.nam");
    let bytes = std::fs::read(&original).unwrap();
    let truncated = &bytes[..100.min(bytes.len())];
    let tmp_dir = crate::common::temp_dir::UniqueTempDir::new("nam_test_truncated")
        .expect("create unique temp dir");
    let truncated_path = tmp_dir.path().join("truncated.nam");
    std::fs::write(&truncated_path, truncated).unwrap();

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let state_ext = test_util::get_state_ext(&mut instance);

    let mut bad_params = ProcessingParams::default();
    bad_params.model_path = Some(truncated_path.clone());
    let bad_bytes = serde_json::to_vec(&bad_params).unwrap();
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut bad_bytes.as_slice());
    assert!(result.is_err(), "Truncated model file must return Err");
}

#[test]
fn test_zero_byte_model_file_rejected_gracefully() {
    let tmp_dir = crate::common::temp_dir::UniqueTempDir::new("nam_test_zero")
        .expect("create unique temp dir");
    let zero_path = tmp_dir.path().join("zero.nam");
    std::fs::write(&zero_path, []).unwrap();

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let state_ext = test_util::get_state_ext(&mut instance);

    let mut bad_params = ProcessingParams::default();
    bad_params.model_path = Some(zero_path.clone());
    let bad_bytes = serde_json::to_vec(&bad_params).unwrap();
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut bad_bytes.as_slice());
    assert!(result.is_err(), "Zero-byte model file must return Err");
}

#[test]
fn test_cross_machine_restore_via_basename_search_succeeds() {
    let model_dir = model_fixture("wavenet_a1_standard.nam")
        .parent()
        .unwrap()
        .to_path_buf();

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared_ptr = test_util::extract_shared(&mut instance);

    let mut cross_params = ProcessingParams::default();
    cross_params.model_path = Some(PathBuf::from(
        "/home/otheruser/models/wavenet_a1_standard.nam",
    ));
    cross_params.model_basename = Some("wavenet_a1_standard.nam".to_string());
    cross_params.model_hash = test_util::asset_hash(&model_fixture("wavenet_a1_standard.nam"));
    cross_params.model_search_paths = vec![model_dir];
    cross_params.input_gain_db = 0.0;
    cross_params.output_gain_db = 0.0;
    cross_params.gate_threshold_db = -90.0;
    cross_params.bypass = false;

    let state_ext = test_util::get_state_ext(&mut instance);
    let state_bytes = serde_json::to_vec(&cross_params).unwrap();
    {
        let handle = instance.plugin_handle();
        let result = state_ext.load(&handle, &mut state_bytes.as_slice());
        assert!(result.is_ok(), "Cross-machine restore must succeed");
    }

    // SAFETY: `shared_ptr` points to the live plugin instance's shared state; the instance outlives these assertions and the dereference is read-only through interior-mutable fields.
    let shared = unsafe { &*shared_ptr };
    assert!(shared.cold.model_load_counter.load(Ordering::Relaxed) > 0);
    let ui_name = shared.cold.ui_model_name.lock().unwrap();
    assert_eq!(ui_name.as_str(), "wavenet_a1_standard.nam");
}

#[test]
fn test_cross_machine_basename_not_found_is_rejected() {
    let tmp_dir = crate::common::temp_dir::UniqueTempDir::new("nam_test_empty")
        .expect("create unique temp dir");
    let non_existent_dir = tmp_dir.path().to_path_buf();

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let state_ext = test_util::get_state_ext(&mut instance);

    let mut cross_params = ProcessingParams::default();
    cross_params.model_path = Some(PathBuf::from("/home/otheruser/models/unknown.nam"));
    cross_params.model_basename = Some("unknown.nam".to_string());
    cross_params.model_search_paths = vec![non_existent_dir];
    cross_params.input_gain_db = 0.0;
    cross_params.output_gain_db = 0.0;
    cross_params.gate_threshold_db = -90.0;
    cross_params.bypass = false;

    let state_bytes = serde_json::to_vec(&cross_params).unwrap();
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut state_bytes.as_slice());
    assert!(result.is_err(), "Basename not found must return Err");
}

#[test]
fn t9_2_unique_temp_dir_preserves_preexisting_sentinel_and_isolates_parallel() {
    let sentinel = std::env::temp_dir().join(format!(
        "nam_sentinel_check_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&sentinel).expect("create sentinel dir");
    let sentinel_file = sentinel.join("keep.txt");
    std::fs::write(&sentinel_file, b"do-not-delete").expect("write sentinel file");

    let dir_a =
        crate::common::temp_dir::UniqueTempDir::new("nam_test_empty").expect("unique dir A");
    let dir_b =
        crate::common::temp_dir::UniqueTempDir::new("nam_test_empty").expect("unique dir B");
    assert_ne!(dir_a.path(), dir_b.path(), "concurrent dirs must differ");
    let path_a = dir_a.path().to_path_buf();
    let path_b = dir_b.path().to_path_buf();
    drop(dir_a);
    drop(dir_b);

    assert!(!path_a.exists(), "dir A must be cleaned up on drop");
    assert!(!path_b.exists(), "dir B must be cleaned up on drop");
    assert_eq!(
        std::fs::read(&sentinel_file).expect("sentinel file must survive"),
        b"do-not-delete"
    );
    let _ = std::fs::remove_dir_all(&sentinel);
}

#[test]
fn test_bad_model_hash_is_rejected() {
    let model_dir = model_fixture("wavenet_a1_standard.nam")
        .parent()
        .unwrap()
        .to_path_buf();

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let state_ext = test_util::get_state_ext(&mut instance);

    let mut bad_hash_params = ProcessingParams::default();
    bad_hash_params.model_path = None;
    bad_hash_params.model_basename = Some("wavenet_a1_standard.nam".to_string());
    bad_hash_params.model_hash =
        Some("0000000000000000000000000000000000000000000000000000000000000000".to_string());
    bad_hash_params.model_search_paths = vec![model_dir];

    let state_bytes = serde_json::to_vec(&bad_hash_params).unwrap();
    let handle = instance.plugin_handle();
    let result = state_ext.load(&handle, &mut state_bytes.as_slice());
    assert!(
        result.is_err(),
        "Bad model_hash must be rejected even with valid basename+search_path"
    );
}

#[test]
fn test_state_load_after_failed_restore_still_works() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared_ptr = test_util::extract_shared(&mut instance);

    let model_a = model_fixture("wavenet_a1_standard.nam");
    let mut params_a = ProcessingParams::default();
    params_a.model_path = Some(model_a.clone());
    params_a.model_basename = Some("wavenet_a1_standard.nam".to_string());
    params_a.model_hash = test_util::asset_hash(&model_a);

    let state_ext = test_util::get_state_ext(&mut instance);
    let state_bytes = serde_json::to_vec(&params_a).unwrap();
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut state_bytes.as_slice())
            .expect("load model A");
    }

    // Failed restore
    let mut bad_params = ProcessingParams::default();
    bad_params.model_path = Some(PathBuf::from("/nonexistent/x.nam"));
    let bad_bytes = serde_json::to_vec(&bad_params).unwrap();
    {
        let state_ext = test_util::get_state_ext(&mut instance);
        let handle = instance.plugin_handle();
        let result = state_ext.load(&handle, &mut bad_bytes.as_slice());
        assert!(result.is_err());
    }

    // Valid restore afterward
    let valid_b = model_fixture("lstm.nam");
    let mut valid_params = ProcessingParams::default();
    valid_params.model_path = Some(valid_b.clone());
    valid_params.model_basename = Some("lstm.nam".to_string());
    valid_params.model_hash = test_util::asset_hash(&valid_b);
    valid_params.input_gain_db = 2.5;
    let valid_bytes = serde_json::to_vec(&valid_params).unwrap();
    {
        let state_ext = test_util::get_state_ext(&mut instance);
        let handle = instance.plugin_handle();
        let result = state_ext.load(&handle, &mut valid_bytes.as_slice());
        assert!(
            result.is_ok(),
            "Valid state.load must work after failed restore"
        );
    }

    // SAFETY: `shared_ptr` points to the live plugin instance's shared state; the instance outlives these assertions and the dereference is read-only through interior-mutable fields.
    let shared = unsafe { &*shared_ptr };
    assert!(shared.cold.model_load_counter.load(Ordering::Relaxed) > 0);
    let ui_name = shared.cold.ui_model_name.lock().unwrap();
    assert_eq!(ui_name.as_str(), "lstm.nam");
}

#[test]
fn test_all_failure_modes_preserve_dsp_and_produce_finite_output() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared_ptr = test_util::extract_shared(&mut instance);
    // SAFETY: `shared_ptr` points to the live plugin instance's shared state; the instance outlives these assertions and the dereference is read-only through interior-mutable fields.
    let shared = unsafe { &*shared_ptr };

    let model_a = model_fixture("wavenet_a1_standard.nam");
    let mut params_a = ProcessingParams::default();
    params_a.model_path = Some(model_a.clone());
    params_a.model_basename = Some("wavenet_a1_standard.nam".to_string());
    params_a.model_hash = test_util::asset_hash(&model_a);

    let state_ext = test_util::get_state_ext(&mut instance);
    let state_bytes = serde_json::to_vec(&params_a).unwrap();
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut state_bytes.as_slice())
            .unwrap();
    }

    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 256,
        max_frames_count: 256,
    };
    let stopped = instance.activate(|_, _| (), audio_config).unwrap();
    let mut started = stopped.start_processing().unwrap();
    let n = 256;
    for _ in 0..4 {
        process_one_block(&mut started, n);
    }

    let model_a_name = shared.cold.ui_model_name.lock().unwrap().clone();
    let model_a_counter = shared.cold.model_load_counter.load(Ordering::Relaxed);

    let mut p1 = ProcessingParams::default();
    p1.model_path = Some(PathBuf::from("/nonexistent/a.nam"));
    p1.model_basename = Some("a.nam".to_string());
    p1.model_search_paths = vec![];

    let mut p2 = ProcessingParams::default();
    p2.model_path = Some(PathBuf::from("/nonexistent/b.nam"));

    let mut p3 = ProcessingParams::default();
    p3.model_path = Some(std::env::temp_dir().join("doesnotexist.nam"));

    let failure_params_list: Vec<ProcessingParams> = vec![p1, p2, p3];

    for (i, bad_params) in failure_params_list.iter().enumerate() {
        let bad_bytes = serde_json::to_vec(bad_params).unwrap();
        {
            let state_ext = test_util::get_state_ext(&mut instance);
            let handle = instance.plugin_handle();
            let result = state_ext.load(&handle, &mut bad_bytes.as_slice());
            assert!(result.is_err(), "Failure mode {i} must return Err");
        }

        process_one_block(&mut started, n);
        assert_old_state_preserved(shared, &model_a_name, model_a_counter);

        let in_gain = f32::from_bits(shared.ui_to_rt.param_input_gain.load(Ordering::Relaxed));
        let out_gain = f32::from_bits(shared.ui_to_rt.param_output_gain.load(Ordering::Relaxed));
        assert!((in_gain - 0.0).abs() < f32::EPSILON);
        assert!((out_gain - 0.0).abs() < f32::EPSILON);
    }

    instance.deactivate(started.stop_processing());
}
