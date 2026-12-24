// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use crate::clap::extensions::params::{INPUT_GAIN_MAX_DB, OUTPUT_GAIN_MAX_DB, OUTPUT_GAIN_MIN_DB};
use std::path::PathBuf;

#[test]
fn test_v0_legacy_load() {
    let v0_json = r#"{"input_gain_db": 3.0,"output_gain_db": -6.0,"gate_threshold_db": -50.0,"model_path": null,"bypass": false}"#;
    let params = load_state(v0_json.as_bytes()).expect("v0 payload should load");
    assert!((params.input_gain_db - 3.0).abs() < f32::EPSILON);
    assert!((params.output_gain_db - (-6.0)).abs() < f32::EPSILON);
    assert!((params.gate_threshold_db - (-50.0)).abs() < f32::EPSILON);
    assert_eq!(params.model_path, None);
    assert!(!params.bypass);
    assert_eq!(params.ir_path, None);
}

#[test]
fn test_v0_legacy_load_with_missing_fields() {
    // Simulates old v0 payload that could have missing fields
    let v0_json = r#"{"input_gain_db": 1.5}"#;
    let params = load_state(v0_json.as_bytes()).expect("v0 with missing fields should load");
    assert!((params.input_gain_db - 1.5).abs() < f32::EPSILON);
    assert_eq!(params.output_gain_db, 0.0);
    assert_eq!(params.gate_threshold_db, -70.0);
    assert_eq!(params.model_path, None);
    assert!(!params.bypass);
    assert_eq!(params.ir_path, None);
}

#[test]
fn test_v1_round_trip() {
    let mut original = ProcessingParams::default();
    original.input_gain_db = 2.5;
    original.output_gain_db = -3.0;
    original.gate_threshold_db = -40.0;
    original.model_path = Some(PathBuf::from("/tmp/test.nam"));
    original.bypass = true;

    let envelope = StateEnvelope {
        version: 1,
        params: original.clone(),
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: false,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    let json = serde_json::to_vec(&envelope).unwrap();

    let (restored, _policy, calibration) =
        load_state_with_policy_and_calibration(&json).expect("v1 payload should load");
    assert_eq!(restored, original, "v1 round-trip should be idempotent");
    assert_eq!(
        calibration,
        crate::clap::extensions::calibration::CalibrationConfig::legacy_restored_default(),
        "v1 payload without calibration must restore legacy compensated default"
    );
}

#[test]
fn test_v1_save_format() {
    let params = ProcessingParams::default();
    let envelope = StateEnvelope {
        version: 1,
        params,
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: false,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    let json = serde_json::to_vec(&envelope).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(parsed["version"], 1, "envelope should contain version: 1");
    assert!(
        parsed["params"].is_object(),
        "envelope should contain params"
    );
    assert_eq!(parsed["params"]["ir_path"], serde_json::Value::Null);
}

#[test]
fn test_v0_legacy_load_new_fields_default() {
    let v0_json = r#"{"input_gain_db": 3.0,"output_gain_db": -6.0,"gate_threshold_db": -50.0,"model_path": null,"bypass": false}"#;
    let params = load_state(v0_json.as_bytes()).expect("v0 payload should load");
    assert_eq!(params.model_basename, None);
    assert!(params.model_search_paths.is_empty());
    assert_eq!(params.ir_path, None);
}

#[test]
fn test_v1_round_trip_with_search_fields() {
    let search_paths = vec![
        std::path::PathBuf::from("/usr/share/nam-models"),
        std::path::PathBuf::from("/home/user/models"),
    ];
    let mut original = ProcessingParams::default();
    original.input_gain_db = 2.5;
    original.output_gain_db = -3.0;
    original.gate_threshold_db = -40.0;
    original.model_path = Some(PathBuf::from("/tmp/test.nam"));
    original.model_basename = Some("test.nam".to_string());
    original.model_search_paths = search_paths.clone();
    original.bypass = true;

    let envelope = StateEnvelope {
        version: CURRENT_STATE_VERSION,
        params: original.clone(),
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: true,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    let json = serde_json::to_vec(&envelope).unwrap();

    let restored = load_state(&json).expect("v1 payload should load");
    assert_eq!(
        restored, original,
        "v1 round-trip with search fields should be idempotent"
    );
}

#[test]
fn test_v1_search_fields_serialization_format() {
    let mut params = ProcessingParams::default();
    params.model_basename = Some("tone.nam".to_string());
    params.model_search_paths = vec![PathBuf::from("/models")];
    let envelope = StateEnvelope {
        version: CURRENT_STATE_VERSION,
        params,
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: true,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    let json = serde_json::to_vec(&envelope).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(parsed["params"]["model_basename"], "tone.nam");
    assert_eq!(parsed["params"]["model_search_paths"][0], "/models");
}

#[test]
fn test_v1_round_trip_with_ir_path() {
    let mut original = ProcessingParams::default();
    original.gate_threshold_db = -70.0;
    original.ir_path = Some(PathBuf::from("/tmp/cab.wav"));

    let envelope = StateEnvelope {
        version: CURRENT_STATE_VERSION,
        params: original.clone(),
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: true,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    let json = serde_json::to_vec(&envelope).unwrap();

    let restored = load_state(&json).expect("v1 payload with ir_path should load");
    assert_eq!(
        restored, original,
        "v1 round-trip with ir_path should be idempotent"
    );
}

#[test]
fn test_v1_ir_path_serialization_format() {
    let mut params = ProcessingParams::default();
    params.ir_path = Some(PathBuf::from("/path/to/cab.wav"));
    let envelope = StateEnvelope {
        version: CURRENT_STATE_VERSION,
        params,
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: true,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    let json = serde_json::to_vec(&envelope).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(parsed["params"]["ir_path"], "/path/to/cab.wav");
}

#[test]
fn test_state_stream_size_limit_constant() {
    assert_eq!(MAX_STATE_STREAM_SIZE, 32 * 1024 * 1024);
}

#[test]
fn test_file_hash_size_limit_and_incremental_computation() {
    use crate::clap::extensions::state_transaction::{MAX_FILE_HASH_SIZE, compute_file_hash};
    assert_eq!(MAX_FILE_HASH_SIZE, 256 * 1024 * 1024);

    let temp_dir = std::env::temp_dir();
    let test_file = temp_dir.join("nam_test_hash_stream.tmp");
    std::fs::write(&test_file, b"test nam model bytes for streaming hash").unwrap();

    let hash_result = compute_file_hash(&test_file);
    assert!(hash_result.is_ok());
    let hash = hash_result.unwrap();
    assert!(!hash.is_empty());

    let _ = std::fs::remove_file(&test_file);
}

#[test]
fn test_v2_calibration_round_trip_and_missing_field_defaults() {
    let params = ProcessingParams::default();
    let cal = crate::clap::extensions::calibration::CalibrationConfig {
        calibrate_input: true,
        input_calibration_level_dbu: -18.5,
        output_mode: crate::clap::extensions::calibration::OutputMode::Calibrated,
    };
    let bytes = serialize_envelope_v2(&params, IrLevelPolicy::default(), cal)
        .expect("v2 envelope should serialize");
    let (_, _, restored_cal) =
        load_state_with_policy_and_calibration(&bytes).expect("v2 envelope should deserialize");
    assert_eq!(restored_cal, cal);

    // v2 payload lacking `"calibration"` uses new_project_default() (opt-in OFF).
    let v2_no_cal = serde_json::json!({
        "version": 2,
        "params": params,
    });
    let no_cal_bytes = serde_json::to_vec(&v2_no_cal).unwrap();
    let (_, _, fallback_cal) = load_state_with_policy_and_calibration(&no_cal_bytes)
        .expect("v2 without calibration should use new-project defaults");
    assert_eq!(
        fallback_cal,
        crate::clap::extensions::calibration::CalibrationConfig::new_project_default()
    );
}

#[test]
fn test_v2_calibration_rejects_out_of_range_level() {
    let params = ProcessingParams::default();
    let bad_env = serde_json::json!({
        "version": 2,
        "params": params,
        "calibration": {
            "calibrate_input": true,
            "input_calibration_level_dbu": 120.0,
            "output_mode": "Calibrated"
        }
    });
    let bytes = serde_json::to_vec(&bad_env).unwrap();
    let err = load_state_with_policy_and_calibration(&bytes).unwrap_err();
    match err {
        PluginError::Error(boxed) => {
            let state_err = boxed
                .downcast_ref::<StateError>()
                .expect("expected StateError");
            assert!(
                matches!(state_err, StateError::CorruptedEnvelope),
                "expected CorruptedEnvelope, got {state_err:?}"
            );
        }
        other => panic!("expected PluginError::Error, got {other:?}"),
    }
}

#[test]
fn current_defaults_are_scientific_and_legacy_versions_are_unchanged() {
    use neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy;

    // A fresh v3 save carries the new defaults.
    let params = ProcessingParams::default();
    let bytes = serialize_envelope_v2_with_cab(
        &params,
        crate::clap::extensions::ir_level_policy::IrLevelPolicy::LoudnessNormalized,
        crate::clap::extensions::calibration::CalibrationConfig::new_project_default(),
        crate::clap::extensions::gate_mode::GateMode::Musical,
        false,
        None,
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["version"], 4);
    assert_eq!(parsed["dc_blocker"], true);
    assert_eq!(parsed["gate_active"], false);
    assert_eq!(parsed["output_limit"], "Off");
    assert_eq!(parsed["gate_profile"], false);
    let (_, policy, _, gate, _, _, conditioning) = load_state_with_full_metadata(&bytes).unwrap();
    assert_eq!(
        policy,
        crate::clap::extensions::ir_level_policy::IrLevelPolicy::LoudnessNormalized
    );
    assert_eq!(gate, crate::clap::extensions::gate_mode::GateMode::Musical);
    assert!(conditioning.dc_blocker);
    assert!(!conditioning.gate_active);
    assert_eq!(conditioning.output_limit, OutputLimitPolicy::Off);
    assert!(!conditioning.gate_profile);

    // v2 keeps the historical sound: peak normalization, silence gate, no DC
    // blocker and no output limiting, even when the raw fields are absent.
    let v2 = br#"{
        "version": 2,
        "params": {"input_gain_db": 0.0, "output_gain_db": 0.0, "gate_threshold_db": -90.0, "model_path": null, "bypass": false},
        "ir_level_policy": "peak-normalized",
        "gate_mode": "silence",
        "cab_bypass": false
    }"#;
    let (_, policy2, _, gate2, _, _, conditioning2) = load_state_with_full_metadata(v2).unwrap();
    assert_eq!(
        policy2,
        crate::clap::extensions::ir_level_policy::IrLevelPolicy::PeakNormalized
    );
    assert_eq!(gate2, crate::clap::extensions::gate_mode::GateMode::Silence);
    assert!(!conditioning2.dc_blocker);
    assert!(conditioning2.gate_active);
    assert_eq!(conditioning2.output_limit, OutputLimitPolicy::Off);
}

#[test]
fn legacy_gain_outside_unified_range_is_soft_clamped() {
    let v2 = br#"{
        "version": 2,
        "params": {"input_gain_db": 30.0, "output_gain_db": -96.0, "gate_threshold_db": -90.0, "model_path": null, "bypass": false},
        "ir_level_policy": "peak-normalized",
        "cab_bypass": false
    }"#;
    let params = load_state(v2).unwrap();
    assert_eq!(
        params.input_gain_db,
        crate::clap::extensions::params::INPUT_GAIN_MAX_DB
    );
    assert_eq!(
        params.output_gain_db,
        crate::clap::extensions::params::OUTPUT_GAIN_MIN_DB
    );
}

#[test]
fn gate_profile_round_trips_and_defaults_false_for_v3_payloads() {
    let params = ProcessingParams::default();
    let conditioning = ConditioningState {
        gate_profile: true,
        ..ConditioningState::default()
    };
    let bytes = serialize_envelope_v3_with_cab(
        &params,
        crate::clap::extensions::ir_level_policy::IrLevelPolicy::LoudnessNormalized,
        crate::clap::extensions::calibration::CalibrationConfig::new_project_default(),
        crate::clap::extensions::gate_mode::GateMode::Musical,
        false,
        None,
        conditioning,
    )
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["version"], 4);
    assert_eq!(parsed["gate_profile"], true);
    let (_, _, _, _, _, _, restored) = load_state_with_full_metadata(&bytes).unwrap();
    assert!(restored.gate_profile);

    let mut legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    legacy["version"] = serde_json::json!(3);
    legacy.as_object_mut().unwrap().remove("gate_profile");
    let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
    let (_, _, _, _, _, _, restored_v3) = load_state_with_full_metadata(&legacy_bytes).unwrap();
    assert!(!restored_v3.gate_profile);
}

fn envelope_json(version: u32, params: ProcessingParams) -> Vec<u8> {
    let envelope = StateEnvelope {
        version,
        params,
        ir_level_policy: Default::default(),
        calibration: None,
        gate_mode: None,
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: false,
        gate_active: false,
        output_limit: Default::default(),
        gate_profile: false,
    };
    serde_json::to_vec(&envelope).unwrap()
}

#[test]
fn test_v4_restore_clamps_out_of_range_gain_and_gate_threshold() {
    let mut params = ProcessingParams::default();
    params.input_gain_db = 100.0;
    params.output_gain_db = 100.0;
    params.gate_threshold_db = 30.0;
    let json = envelope_json(CURRENT_STATE_VERSION, params);

    let restored = load_state(&json).expect("v4 payload with out-of-range values should load");
    assert_eq!(restored.input_gain_db, INPUT_GAIN_MAX_DB);
    assert_eq!(restored.output_gain_db, OUTPUT_GAIN_MAX_DB);
    assert_eq!(restored.gate_threshold_db, 0.0);

    let mut low = ProcessingParams::default();
    low.output_gain_db = -100.0;
    let restored = load_state(&envelope_json(CURRENT_STATE_VERSION, low))
        .expect("v4 payload with low output gain should load");
    assert_eq!(restored.output_gain_db, OUTPUT_GAIN_MIN_DB);
}

#[test]
fn test_v4_restore_keeps_in_range_gain_exact() {
    let mut params = ProcessingParams::default();
    params.input_gain_db = 6.25;
    params.output_gain_db = -12.5;
    params.gate_threshold_db = -48.0;
    let restored = load_state(&envelope_json(CURRENT_STATE_VERSION, params.clone()))
        .expect("in-range v4 payload should load");
    assert_eq!(restored, params);
}

#[test]
fn test_future_state_version_is_rejected_without_restoring() {
    let json = envelope_json(CURRENT_STATE_VERSION + 995, ProcessingParams::default());
    assert!(
        load_state(&json).is_err(),
        "a state newer than the supported version must be rejected"
    );
}
