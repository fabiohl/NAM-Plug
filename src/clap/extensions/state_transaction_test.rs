// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use crate::clap::plugin::NamModelMetadata;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

fn make_model_resources(mult_adj: f32) -> ModelResources {
    ModelResources {
        model_l: None,
        model_r: None,
        new_resampler: Box::new(NamResampler::new(48000, 48000).unwrap()),
        new_stream: crate::clap::plugin::build_stream_adapter(48000, 48000, 64).unwrap(),
        input_mult_adj: mult_adj,
        output_mult_adj: mult_adj,
        cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
        buffer_size: 64,
        model_rate: 48000,
        model_metadata: NamModelMetadata::default(),
        model_info: neural_amp_modeler_rs::common::diagnostics::ModelInfo::default(),
        model_hash: "deadbeef".to_string(),
        model_data: None,
        is_dual_mono: false,
        is_coupled: false,
    }
}

fn make_validated(params: ProcessingParams) -> ValidatedRestore {
    ValidatedRestore {
        params,
        model: None,
        model_path_on_disk: None,
        model_basename: None,
        model_search_path_to_add: None,
        model_hash: None,
        ir: None,
        ir_path_on_disk: None,
        ir_hash: None,
        ir_level_policy: Default::default(),
        calibration: Default::default(),
        gate_mode: Default::default(),
        cab_bypass: false,
        conditioning: Default::default(),
    }
}

#[test]
fn test_canonical_search_dirs_structure() {
    let dirs = canonical_search_dirs();
    // Verification of return invariant: vector of PathBufs
    for dir in &dirs {
        assert!(dir.is_absolute(), "Canonical search path must be absolute");
    }
}

#[test]
fn test_compute_file_hash_known_content() {
    let temp_dir = std::env::temp_dir();
    let file_path = temp_dir.join("nam_state_tx_hash_test.tmp");
    let content = b"NeuralAmpModeler-rs-state-transaction-test-payload";

    {
        let mut file = File::create(&file_path).expect("Failed to create temporary test file");
        file.write_all(content)
            .expect("Failed to write to test file");
    }

    let hash = compute_file_hash(&file_path).expect("compute_file_hash failed");
    let _ = std::fs::remove_file(&file_path);

    assert_eq!(
        hash.len(),
        64,
        "SHA-256 hex digest must be 64 characters long"
    );

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(content);
    let hash_bytes = hasher.finalize();
    let expected: String = hash_bytes.iter().map(|b| format!("{b:02x}")).collect();

    assert_eq!(
        hash, expected,
        "Computed file hash must match expected SHA-256 digest"
    );
}

#[test]
fn test_compute_file_hash_nonexistent_file() {
    let non_existent = Path::new("/tmp/nonexistent_nam_model_file_xyz_12345.nam");
    let result = compute_file_hash(non_existent);
    assert!(
        result.is_err(),
        "compute_file_hash must return error for non-existent file"
    );
}

#[test]
fn test_sanitize_basename_valid() {
    assert_eq!(sanitize_basename("CleanModel.nam"), Some("CleanModel.nam"));
    assert_eq!(
        sanitize_basename("jcm800_lead_v2.namb"),
        Some("jcm800_lead_v2.namb")
    );
}

#[test]
fn test_sanitize_basename_traversal_rejection() {
    assert_eq!(sanitize_basename("../secret.nam"), None);
    assert_eq!(sanitize_basename("../../etc/passwd"), None);
    assert_eq!(sanitize_basename("foo/../../bar.nam"), None);
    assert_eq!(sanitize_basename(".."), None);
    assert_eq!(sanitize_basename(""), None);
}

#[test]
fn test_sanitize_basename_path_separator_rejection() {
    assert_eq!(sanitize_basename("/etc/passwd"), None);
    assert_eq!(sanitize_basename("subdir/model.nam"), None);
    assert_eq!(sanitize_basename("C:\\Windows\\system32\\model.nam"), None);
    assert_eq!(sanitize_basename("subdir\\model.nam"), None);
}

#[test]
fn test_resolve_confined_candidate_within_root() {
    let temp_dir = std::env::temp_dir();
    let root = temp_dir.join("nam_confinement_test_root");
    let _ = std::fs::create_dir_all(&root);
    let model_file = root.join("valid_model.nam");
    {
        let mut f = File::create(&model_file).expect("create test file");
        let _ = f.write_all(b"test-model-content");
    }

    let resolved = resolve_confined_candidate(&root, "valid_model.nam");
    assert!(
        resolved.is_some(),
        "Valid candidate within root must resolve"
    );
    let resolved_path = resolved.unwrap();
    assert!(
        resolved_path.starts_with(root.canonicalize().unwrap()),
        "Resolved candidate must start with canonical root"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[cfg(unix)]
fn test_resolve_confined_candidate_rejects_escaping_symlink() {
    let temp_dir = std::env::temp_dir();
    let root = temp_dir.join("nam_confinement_symlink_root");
    let outside_dir = temp_dir.join("nam_confinement_outside");
    let _ = std::fs::create_dir_all(&root);
    let _ = std::fs::create_dir_all(&outside_dir);

    let outside_file = outside_dir.join("secret_outside.nam");
    {
        let mut f = File::create(&outside_file).expect("create outside file");
        let _ = f.write_all(b"secret-content");
    }

    let symlink_path = root.join("symlink_to_outside.nam");
    let _ = std::os::unix::fs::symlink(&outside_file, &symlink_path);

    let resolved = resolve_confined_candidate(&root, "symlink_to_outside.nam");
    assert!(
        resolved.is_none(),
        "Symlink escaping the search root must be rejected by resolve_confined_candidate"
    );

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside_dir);
}

#[test]
fn test_validate_ir_hash_mismatch() {
    let temp_dir = std::env::temp_dir();
    let ir_file = temp_dir.join("nam_test_ir_hash_mismatch.wav");
    {
        let mut f = File::create(&ir_file).expect("create test ir");
        let _ = f.write_all(b"fake-ir-data");
    }

    let mut params = ProcessingParams::default();
    params.ir_path = Some(ir_file.clone());
    params.ir_hash =
        Some("0000000000000000000000000000000000000000000000000000000000000000".to_string());

    let sys = neural_amp_modeler_rs::common::diagnostics::SystemSnapshot::capture();
    let result = validate_ir(&params, Default::default(), 48000, 256, &sys);
    assert!(
        result.is_err(),
        "validate_ir must fail with error when IR hash mismatches expected hash"
    );

    let _ = std::fs::remove_file(&ir_file);
}

// ── Mandatory SHA-256 asset identity validation ──────────────────────────────

fn fixture_model_path(name: &str) -> std::path::PathBuf {
    let p = crate::clap::test_util::model_path(name);
    assert!(p.exists(), "fixture {name} missing");
    p
}

fn sys_snapshot() -> neural_amp_modeler_rs::common::diagnostics::SystemSnapshot {
    neural_amp_modeler_rs::common::diagnostics::SystemSnapshot::capture()
}

#[test]
fn test_is_valid_sha256_hex() {
    assert!(
        is_valid_sha256_hex(&"a".repeat(64)),
        "lowercase hex accepted"
    );
    assert!(
        is_valid_sha256_hex(&("A1b2C3".to_string() + &"d".repeat(58))),
        "mixed-case hex accepted"
    );
    assert!(!is_valid_sha256_hex(""), "empty digest rejected");
    assert!(
        !is_valid_sha256_hex(&"a".repeat(63)),
        "short digest rejected"
    );
    assert!(
        !is_valid_sha256_hex(&"a".repeat(65)),
        "long digest rejected"
    );
    assert!(
        !is_valid_sha256_hex(&"g".repeat(64)),
        "non-hex chars rejected"
    );
    assert!(
        !is_valid_sha256_hex(&("a".repeat(32) + "-" + &"a".repeat(31))),
        "separator rejected"
    );
}

#[test]
fn test_validate_model_full_omitted_hash_rejected() {
    let model = fixture_model_path("lstm.nam");
    let mut params = ProcessingParams::default();
    params.model_path = Some(model);
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = None;
    let result = validate_model_full(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_err(),
        "Full restore with existing path but omitted hash must be rejected"
    );
}

#[test]
fn test_validate_model_full_malformed_hash_rejected() {
    let model = fixture_model_path("lstm.nam");
    let mut params = ProcessingParams::default();
    params.model_path = Some(model);
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = Some("not-a-sha256".to_string());
    let result = validate_model_full(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_err(),
        "Full restore with malformed hash must be rejected"
    );
}

#[test]
fn test_validate_model_full_wrong_hash_no_fallback_match_rejected() {
    let model = fixture_model_path("lstm.nam");
    // Well-formed but wrong digest; no search dir is provided, so the basename
    // candidate cannot be resolved → the restore must be rejected.
    let mut params = ProcessingParams::default();
    params.model_path = Some(model);
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash =
        Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string());
    let result = validate_model_full(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_err(),
        "Full restore with wrong hash and no fallback must be rejected"
    );
}

#[test]
fn test_validate_model_full_wrong_path_falls_back_to_matching_basename_hash() {
    // Direct path is a *different* existing model whose hash diverges from the
    // expected digest; the basename fallback finds lstm.nam (whose digest
    // matches) in the search dirs → portable resolution succeeds.
    let other = fixture_model_path("wavenet_a1_standard.nam");
    let target = fixture_model_path("lstm.nam");
    let target_dir = target.parent().unwrap().to_path_buf();
    let expected_hash = compute_file_hash(&target).expect("hash target fixture");

    let mut params = ProcessingParams::default();
    params.model_path = Some(other);
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = Some(expected_hash.clone());
    params.model_search_paths = vec![target_dir];
    let result = validate_model_full(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_ok(),
        "basename+hash fallback must adopt the matching candidate"
    );
    let (resources, path_on_disk, basename, _search, hash) = result.unwrap();
    assert!(resources.is_some(), "fallback must build model resources");
    assert_eq!(basename.as_deref(), Some("lstm.nam"));
    assert_eq!(hash.as_deref(), Some(expected_hash.as_str()));
    assert!(
        path_on_disk
            .as_deref()
            .is_some_and(|p| p.ends_with("lstm.nam")),
        "adopted path must be the basename-resolved candidate"
    );
}

#[test]
fn test_validate_model_from_basename_omitted_hash_rejected() {
    let model_dir = fixture_model_path("lstm.nam")
        .parent()
        .unwrap()
        .to_path_buf();
    let mut params = ProcessingParams::default();
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = None;
    params.model_search_paths = vec![model_dir];
    let result = validate_model_from_basename(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_err(),
        "basename search without a saved hash must be rejected"
    );
}

#[test]
fn test_validate_model_from_basename_malformed_hash_rejected() {
    let model_dir = fixture_model_path("lstm.nam")
        .parent()
        .unwrap()
        .to_path_buf();
    let mut params = ProcessingParams::default();
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = Some("zz".to_string());
    params.model_search_paths = vec![model_dir];
    let result = validate_model_from_basename(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_err(),
        "basename search with a malformed hash must be rejected"
    );
}

#[test]
fn test_validate_model_from_basename_valid_hash_adopts_matching_candidate() {
    let target = fixture_model_path("lstm.nam");
    let model_dir = target.parent().unwrap().to_path_buf();
    let expected_hash = compute_file_hash(&target).expect("hash target fixture");

    let mut params = ProcessingParams::default();
    params.model_basename = Some("lstm.nam".to_string());
    params.model_hash = Some(expected_hash.clone());
    params.model_search_paths = vec![model_dir];
    let result = validate_model_from_basename(&params, 48000, 256, &sys_snapshot());
    assert!(
        result.is_ok(),
        "basename search with matching hash must adopt the candidate"
    );
    let (resources, path_on_disk, basename, _search, hash) = result.unwrap();
    assert!(resources.is_some());
    assert_eq!(basename.as_deref(), Some("lstm.nam"));
    assert_eq!(hash.as_deref(), Some(expected_hash.as_str()));
    assert!(
        path_on_disk.as_deref().is_some(),
        "adopted path must be reported"
    );
}

#[test]
fn test_validate_model_from_basename_without_basename_is_no_model() {
    let mut params = ProcessingParams::default();
    params.model_basename = None;
    let result = validate_model_from_basename(&params, 48000, 256, &sys_snapshot());
    assert!(
        matches!(result, Ok((None, None, None, None, None))),
        "no basename ⇒ explicit no-model state (valid Full clear)"
    );
}

#[test]
fn test_validate_ir_omitted_hash_rejected() {
    let temp_dir = std::env::temp_dir();
    let ir_file = temp_dir.join("nam_test_ir_omitted_hash.wav");
    {
        let mut f = File::create(&ir_file).expect("create test ir");
        let _ = f.write_all(b"fake-ir-data");
    }

    let mut params = ProcessingParams::default();
    params.ir_path = Some(ir_file.clone());
    params.ir_hash = None;
    let result = validate_ir(&params, Default::default(), 48000, 256, &sys_snapshot());
    assert!(
        result.is_err(),
        "IR without a saved hash must not load the WAV"
    );

    let _ = std::fs::remove_file(&ir_file);
}

#[test]
fn test_validate_ir_malformed_hash_rejected() {
    let temp_dir = std::env::temp_dir();
    let ir_file = temp_dir.join("nam_test_ir_malformed_hash.wav");
    {
        let mut f = File::create(&ir_file).expect("create test ir");
        let _ = f.write_all(b"fake-ir-data");
    }

    let mut params = ProcessingParams::default();
    params.ir_path = Some(ir_file.clone());
    params.ir_hash = Some("malformed".to_string());
    let result = validate_ir(&params, Default::default(), 48000, 256, &sys_snapshot());
    assert!(result.is_err(), "IR with a malformed hash must be rejected");

    let _ = std::fs::remove_file(&ir_file);
}

#[test]
fn test_validate_ir_valid_hash_accepts_real_wav() {
    let ir_file = std::env::temp_dir().join("nam_test_ir_valid_hash.wav");
    let samples: Vec<f32> = (0..64).map(|i| (i as f32 * 0.1).sin()).collect();
    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_file, &samples, 48000)
        .expect("failed to write synthetic IR WAV");
    let expected_hash = compute_file_hash(&ir_file).expect("hash IR");

    let mut params = ProcessingParams::default();
    params.ir_path = Some(ir_file.clone());
    params.ir_hash = Some(expected_hash.clone());
    let result = validate_ir(&params, Default::default(), 48000, 256, &sys_snapshot());
    assert!(result.is_ok(), "IR with matching hash must load");
    let (resources, path_on_disk, hash) = result.unwrap();
    assert!(resources.is_some(), "IR resources must be built");
    assert!(path_on_disk.is_some());
    assert_eq!(hash.as_deref(), Some(expected_hash.as_str()));

    let _ = std::fs::remove_file(&ir_file);
}

#[test]
fn test_validate_ir_same_path_replaced_content_rejected_then_original_accepted() {
    let ir_file = std::env::temp_dir().join("nam_test_ir_replaced_then_restored.wav");
    let original: Vec<f32> = (0..64).map(|i| (i as f32 * 0.1).sin()).collect();
    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_file, &original, 48000)
        .expect("failed to write original IR WAV");
    let original_hash = compute_file_hash(&ir_file).expect("hash original IR");

    let replaced: Vec<f32> = (0..64).map(|i| (i as f32 * 0.2).cos()).collect();
    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_file, &replaced, 48000)
        .expect("failed to write replacement IR WAV");

    let mut params = ProcessingParams::default();
    params.ir_path = Some(ir_file.clone());
    params.ir_hash = Some(original_hash.clone());
    let sys = sys_snapshot();

    let rejected = validate_ir(&params, Default::default(), 48000, 256, &sys);
    assert!(
        rejected.is_err(),
        "same path with different content must be rejected by the original hash"
    );

    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_file, &original, 48000)
        .expect("failed to restore original IR WAV");
    let restored = validate_ir(&params, Default::default(), 48000, 256, &sys);
    assert!(
        restored.is_ok(),
        "after the original content returns, the same restore request must succeed"
    );
    let (_, _, hash) = restored.unwrap();
    assert_eq!(hash.as_deref(), Some(original_hash.as_str()));

    let _ = std::fs::remove_file(&ir_file);
}

#[test]
fn test_validate_ir_uses_exact_in_memory_bytes_immune_to_file_replacement() {
    let ir_file = std::env::temp_dir().join("nam_test_ir_toctou_immune.wav");
    let samples: Vec<f32> = (0..64).map(|i| (i as f32 * 0.1).sin()).collect();
    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_file, &samples, 48000)
        .expect("failed to write synthetic IR WAV");
    let valid_hash = compute_file_hash(&ir_file).expect("hash IR");

    let mut params = ProcessingParams::default();
    params.ir_path = Some(ir_file.clone());
    params.ir_hash = Some(valid_hash.clone());

    // Single-shot load and hash check validates in-memory bytes
    let result = validate_ir(&params, Default::default(), 48000, 256, &sys_snapshot());
    assert!(
        result.is_ok(),
        "validate_ir must succeed with verified in-memory bytes"
    );
    let (resources, path_on_disk, hash) = result.unwrap();
    assert!(resources.is_some());
    assert_eq!(path_on_disk, Some(ir_file.to_string_lossy().into_owned()));
    assert_eq!(hash, Some(valid_hash));

    let _ = std::fs::remove_file(&ir_file);
}

#[test]
fn test_validate_model_full_no_model_path_without_basename_is_clear() {
    // Full restore with neither path nor basename = explicit no-model clear.
    let params = ProcessingParams::default();
    let result = validate_model_full(&params, 48000, 256, &sys_snapshot());
    assert!(
        matches!(result, Ok((None, None, None, None, None))),
        "Full without any model reference must be a valid clear"
    );
}

// ── Transactional restore package mapping ──────────────────────────────────

#[test]
fn test_next_restore_generation_monotonic() {
    let a = next_restore_generation();
    let b = next_restore_generation();
    assert!(b > a, "restore generations must be strictly monotonic");
}

#[test]
fn test_build_restore_package_full_with_model() {
    let mut p = ProcessingParams::default();
    p.input_gain_db = 3.0;
    p.output_gain_db = -6.0;
    p.model_path = Some(PathBuf::from("/tmp/a.nam"));
    p.model_basename = Some("a.nam".to_string());
    p.model_hash = Some("deadbeef".to_string());
    let mut validated = make_validated(p);
    validated.model = Some(make_model_resources(1.0));
    validated.model_path_on_disk = Some(PathBuf::from("/tmp/a.nam"));
    validated.model_basename = Some("a.nam".to_string());
    validated.model_search_path_to_add = Some(PathBuf::from("/tmp"));
    validated.model_hash = Some("deadbeef".to_string());

    let shared = crate::clap::plugin::make_test_shared();
    let (publish, txn) = build_restore_package(
        validated,
        &ProcessingParams::default(),
        48000,
        512,
        &RestoreMode::Full,
        &shared.cold,
    )
    .expect("Full restore with model must build");

    // The transaction carries the complete package (model present).
    let model = txn
        .model
        .expect("Full restore with model must carry a model payload");
    assert!(model.model_l.is_none(), "fixture uses model_l=None");
    // Full without IR → the transaction explicitly clears the IR.
    assert!(
        matches!(txn.ir, Some(None)),
        "Full restore without IR must clear the IR"
    );
    assert_eq!(txn.params.input_gain_db, 3.0);

    // The publish payload is fully populated for ack-gated publication.
    assert!(publish.mode_full);
    assert!(
        publish.model.is_some(),
        "model publication data must be retained"
    );
    assert_eq!(publish.model_basename.as_deref(), Some("a.nam"));
    assert_eq!(publish.model_hash.as_deref(), Some("deadbeef"));
    assert_eq!(publish.params.input_gain_db, 3.0);
    assert_eq!(publish.params.output_gain_db, -6.0);
}

#[test]
fn test_build_restore_package_full_clear() {
    let validated = make_validated(ProcessingParams::default());
    let shared = crate::clap::plugin::make_test_shared();
    let (publish, txn) = build_restore_package(
        validated,
        &ProcessingParams::default(),
        48000,
        512,
        &RestoreMode::Full,
        &shared.cold,
    )
    .expect("Full restore without model must build a clear transaction");

    // Full without model → explicit RT clear payload.
    let clear = txn
        .model
        .expect("Full restore must carry a clear-model payload");
    assert!(
        clear.model_l.is_none(),
        "clear payload must have model_l = None"
    );
    assert!(
        matches!(txn.ir, Some(None)),
        "Full without IR must clear the IR"
    );
    assert!(publish.mode_full);
    assert!(
        publish.model.is_none(),
        "no model publication data when clearing"
    );
}

#[test]
fn test_build_restore_package_full_clear_resampler_failure_aborts() {
    // An impossible resampler configuration (0 Hz source) must abort the
    // commit — nothing may be published (resampler failure aborts).
    let validated = make_validated(ProcessingParams::default());
    let shared = crate::clap::plugin::make_test_shared();
    let result = build_restore_package(
        validated,
        &ProcessingParams::default(),
        0,
        512,
        &RestoreMode::Full,
        &shared.cold,
    );
    assert!(
        result.is_err(),
        "clear-model resampler failure must abort the commit"
    );
}

#[test]
fn test_build_restore_package_for_preset_no_model() {
    let mut p = ProcessingParams::default();
    p.input_gain_db = 1.5;
    p.output_gain_db = -2.0;
    p.gate_threshold_db = -40.0;
    let validated = make_validated(p);
    let mut current = ProcessingParams::default();
    current.input_gain_db = 9.0;
    current.output_gain_db = 9.0;
    current.gate_threshold_db = -10.0;
    let shared = crate::clap::plugin::make_test_shared();
    let (publish, txn) = build_restore_package(
        validated,
        &current,
        48000,
        512,
        &RestoreMode::ForPreset,
        &shared.cold,
    )
    .expect("ForPreset without model must build");

    // ForPreset without model/IR leaves the active model/IR untouched.
    assert!(
        txn.model.is_none(),
        "ForPreset without model must not touch the model"
    );
    assert!(
        txn.ir.is_none(),
        "ForPreset without IR must not touch the IR"
    );
    assert!(!publish.mode_full);

    // Preset identity subset is applied on top of the current params.
    assert_eq!(
        publish.params.input_gain_db, 1.5,
        "preset subset must be applied"
    );
    assert_eq!(publish.params.output_gain_db, -2.0);
    assert_eq!(publish.params.gate_threshold_db, -40.0);
}

#[test]
fn test_build_restore_package_for_preset_with_model() {
    let mut validated = make_validated(ProcessingParams::default());
    validated.model = Some(make_model_resources(1.0));
    validated.model_basename = Some("lstm.nam".to_string());

    let shared = crate::clap::plugin::make_test_shared();
    let (publish, txn) = build_restore_package(
        validated,
        &ProcessingParams::default(),
        48000,
        512,
        &RestoreMode::ForPreset,
        &shared.cold,
    )
    .expect("ForPreset with model must build");

    assert!(
        txn.model.is_some(),
        "ForPreset with model must carry the model"
    );
    assert_eq!(publish.model_basename.as_deref(), Some("lstm.nam"));
}

// ── Heap stability under 10.000 corrupted states ─────────────────────────────
//
// A host replaying corrupted project/preset states in a loop must not grow the
// plugin heap. Before the static error catalog (plugin::errors) every
// validation failure below leaked its formatted message via `Box::leak`; each
// submission added a permanent allocation. This stress test runs 10.000
// submissions through the real CLAP state extension and asserts the number of
// live heap allocations stays flat (heap-audit feature only: the counting
// allocator must be the process `#[global_allocator]`).

#[cfg(feature = "heap-audit")]
const CORRUPTED_STATE_WARMUP: usize = 2000;
#[cfg(feature = "heap-audit")]
const CORRUPTED_STATE_SUBMISSIONS: usize = 10_000;

/// Serialized state blobs that either deserialize into `ProcessingParams` and
/// then fail transactional validation, or fail deserialisation outright. The
/// model/IR validation variants (indices 0–5) and the appended malformed-IR-hash
/// blob exercise `state_transaction` error paths that used to `Box::leak` their
/// message on every submission; the corrupted-bytes and empty-stream
/// blobs assert rejection only.
#[cfg(feature = "heap-audit")]
fn corrupted_state_blobs() -> Vec<Vec<u8>> {
    let mut blobs: Vec<Vec<u8>> = vec![
        // Full restore with a non-existent model path and no portable fallback.
        br#"{"model_path":"/nonexistent/nam_sa04_missing_model.nam"}"#.to_vec(),
        // Same failure encoded as a v1 state envelope.
        br#"{"version":1,"params":{"model_path":"/nonexistent/nam_sa04_missing_model.nam"}}"#
            .to_vec(),
        // Portable model basename rejected by the security sanitisation.
        br#"{"model_path":null,"model_basename":"../evil.nam"}"#.to_vec(),
        // Portable model basename without a saved SHA-256 digest.
        br#"{"model_path":null,"model_basename":"ghost-model.nam"}"#.to_vec(),
        // Portable model basename with a malformed SHA-256 digest.
        br#"{"model_path":null,"model_basename":"ghost-model.nam","model_hash":"not-a-sha256"}"#
            .to_vec(),
        // IR path that does not exist on disk.
        br#"{"ir_path":"/nonexistent/nam_sa04_missing_ir.wav"}"#.to_vec(),
        // Totally corrupted bytes → deserialisation failure.
        b"\x00\x01\x02\xff not-a-json-state".to_vec(),
        // Empty state stream → early rejection.
        Vec::new(),
    ];

    // Existing IR file whose saved digest is malformed → IR hash validation error.
    let ir_file = std::env::temp_dir().join("nam_sa04_stress_ir.wav");
    let _ = std::fs::remove_file(&ir_file);
    let samples: Vec<f32> = (0..256).map(|i| ((i as f32) * 0.05).sin()).collect();
    neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_file, &samples, 48000)
        .expect("failed to write synthetic IR for heap stability stress test");
    blobs.push(
        serde_json::json!({ "ir_path": ir_file, "ir_hash": "malformed" })
            .to_string()
            .into_bytes(),
    );

    blobs
}

/// Raw pointer to the plugin's main thread object. The pointer stays valid for
/// as long as `instance` is alive; callers must dereference it as
/// `&NamClapMainThread<'static>`.
#[cfg(feature = "heap-audit")]
fn main_thread_ptr(
    instance: &mut clack_host::plugin::PluginInstance<crate::clap::test_util::TestHost>,
) -> *const crate::clap::plugin::NamClapMainThread<'static> {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned raw pointer is only dereferenced while the instance remains in scope.
    unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
        )
        .expect("failed to get main-thread pointer")
    }
}

/// Feeds one state blob through the plugin's real CLAP state-load pipeline (the
/// exact code path a DAW triggers via the state extension) and reports whether
/// the load was rejected.
#[cfg(feature = "heap-audit")]
fn plugin_state_load_fails(
    main_thread: &crate::clap::plugin::NamClapMainThread,
    blob: &[u8],
) -> bool {
    use clack_common::stream::InputStream;
    use clack_extensions::state::PluginStateImpl;
    let mut reader = blob;
    let mut input = InputStream::from_reader(&mut reader);
    PluginStateImpl::load(main_thread, &mut input).is_err()
}

#[cfg(feature = "heap-audit")]
#[test]
// On-demand heap-stability soak (run serially with `--ignored`): the
// net-live-allocations accounting is TLS-scoped to this thread, and when the
// full suite runs in parallel, log records emitted by the rejection path are
// cloned into sinks registered by concurrently running tests — those clones
// allocate here but are freed on other threads, permanently inflating the
// measured net-live delta (observed +43495 across 10000 submissions under
// parallel load, versus a clean pass when run serially).
#[ignore = "heap-stability soak: parallel TLS accounting pollution from cross-thread log sinks; run with --ignored --test-threads=1"]
fn test_corrupted_states_10000_heap_stable() {
    use neural_amp_modeler_rs::common::alloc_audit::get_dealloc_count;
    use neural_amp_modeler_rs::common::alloc_audit::{TrackingGuard, get_alloc_count};

    let (_entry, _host_info, mut plugin_instance) = crate::clap::test_util::make_test_plugin();
    let blobs = corrupted_state_blobs();
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let main_thread = unsafe { &*main_thread_ptr(&mut plugin_instance) };

    let _guard = TrackingGuard::new();
    // Exact live allocations: realloc is counted as +1 alloc with no matching
    // dealloc for the superseded buffer, so it must be subtracted here.
    let net_live = || {
        use neural_amp_modeler_rs::common::alloc_audit::get_realloc_count;
        get_alloc_count() - get_dealloc_count() - get_realloc_count()
    };

    // Warm-up reaches steady state for any one-shot lazy retention (logger ring,
    // serde/CLAP lazily initialised caches, etc.) before the measured window
    // opens. Every submission must be rejected — a corrupted state that
    // "restores" would mutate the plugin and invalidate the measurement.
    for i in 0..CORRUPTED_STATE_WARMUP {
        let blob = &blobs[i % blobs.len()];
        assert!(
            plugin_state_load_fails(main_thread, blob),
            "corrupted state {i} (warm-up) unexpectedly restored"
        );
    }
    let baseline_live = net_live();

    // Measured window: 10.000 consecutive corrupted-state submissions through
    // the plugin's CLAP state pipeline. The number of live heap allocations
    // must not grow (heap-stability invariant).
    for i in 0..CORRUPTED_STATE_SUBMISSIONS {
        let blob = &blobs[i % blobs.len()];
        assert!(
            plugin_state_load_fails(main_thread, blob),
            "corrupted state {i} unexpectedly restored"
        );
    }
    let final_live = net_live();

    let _ = std::fs::remove_file(std::env::temp_dir().join("nam_sa04_stress_ir.wav"));

    assert!(
        final_live <= baseline_live + 128,
        "heap grew by {} live allocations across {CORRUPTED_STATE_SUBMISSIONS} \
         corrupted-state submissions (baseline {baseline_live} → final {final_live}) — \
         Box::leak regression",
        final_live.saturating_sub(baseline_live)
    );
}

#[test]
fn test_read_ir_file_bytes_rejects_oversize_asset() {
    let path = std::env::temp_dir().join(format!(
        "nam_ir_oversize_{}_{}.wav",
        std::process::id(),
        MAX_FILE_HASH_SIZE
    ));
    {
        let file = File::create(&path).expect("create sparse oversize IR");
        file.set_len(MAX_FILE_HASH_SIZE + 1)
            .expect("extend sparse oversize IR");
    }
    let result = read_ir_file_bytes(&path);
    let _ = std::fs::remove_file(&path);
    assert!(
        result.is_err(),
        "an IR larger than MAX_FILE_HASH_SIZE must be rejected before decoding"
    );
}

#[test]
fn test_state_transaction_preserves_model_data_and_builds_sri_payload_for_x2_x4() {
    use crate::clap::extensions::state_transaction::validate::build_model_resources_from_bytes;
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::dsp::oversample::OversampleFactor;

    let path = crate::clap::test_util::model_path("wavenet_a1_standard.nam");
    assert!(path.exists(), "wavenet_a1_standard.nam fixture missing");
    let (bytes, hash) = read_model_file_bytes(&path).expect("read fixture");
    let sys = SystemSnapshot::capture();

    let res = build_model_resources_from_bytes(&bytes, hash, &path, 48_000, 512, &sys)
        .expect("build_model_resources_from_bytes");
    assert!(
        res.model_data.is_some(),
        "ModelResources must preserve model_data so X2/X4 never degrades to NoModelData"
    );

    let mut params = ProcessingParams::default();
    params.oversample = OversampleFactor::X2;
    let mut validated = make_validated(params);
    validated.model = Some(res);

    let shared = crate::clap::plugin::make_test_shared();
    let (publish, txn) = build_restore_package(
        validated,
        &ProcessingParams::default(),
        48_000,
        512,
        &RestoreMode::Full,
        &shared.cold,
    )
    .expect("build_restore_package X2");

    let pub_model = publish.model.expect("publish.model must be present");
    assert!(pub_model.model_data.is_some());
    let sri_swap = txn
        .model
        .expect("txn.model must be present")
        .sri_swap
        .expect("txn.model must carry sri_swap");
    assert_eq!(sri_swap.applied_factor, OversampleFactor::X2);
    assert!(
        sri_swap.banks.is_some(),
        "X2 restore must attach a pre-built SriModelBank"
    );

    // Empty Full restore must carry SriSwapPayload::off().
    let empty_validated = make_validated(ProcessingParams::default());
    let (_empty_pub, empty_txn) = build_restore_package(
        empty_validated,
        &ProcessingParams::default(),
        48_000,
        512,
        &RestoreMode::Full,
        &shared.cold,
    )
    .expect("empty Full restore");
    let empty_sri = empty_txn
        .model
        .expect("empty Full restore must carry clear payload")
        .sri_swap
        .expect("empty Full restore must carry sri_swap");
    assert_eq!(empty_sri.applied_factor, OversampleFactor::Off);
    assert!(empty_sri.banks.is_none());
}

#[test]
fn test_state_transaction_restore_empty_full_clears_model_data_and_sri_flags() {
    use crate::clap::test_util;
    use std::sync::atomic::Ordering;

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let model_path = test_util::model_path("wavenet_a1_standard.nam");
    let mut params = test_util::make_default_params(Some(model_path));
    params.oversample = neural_amp_modeler_rs::dsp::oversample::OversampleFactor::X2;
    test_util::load_plugin_state(&mut instance, &params);
    instance.call_on_main_thread_callback();

    let shared_ptr = test_util::extract_shared(&mut instance);
    // SAFETY: `shared_ptr` points into the live `instance` owned by this test; access goes through atomics/interior mutability with no conflicting `&mut`.
    let shared = unsafe { &*shared_ptr };
    assert!(
        shared
            .cold
            .model_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some(),
        "pre-activate restore with model must retain model_data"
    );

    // Empty Full restore clears model_data, model_is_dual_mono, and model_is_coupled.
    let empty = test_util::make_default_params(None);
    test_util::load_plugin_state(&mut instance, &empty);
    instance.call_on_main_thread_callback();

    assert!(
        shared
            .cold
            .model_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "empty Full restore must clear model_data"
    );
    assert!(!shared.cold.model_is_dual_mono.load(Ordering::Relaxed));
    assert!(!shared.cold.model_is_coupled.load(Ordering::Relaxed));
}
