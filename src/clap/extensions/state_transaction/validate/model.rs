// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::hashing::{is_valid_sha256_hex, read_model_file_bytes};
use super::{ModelResources, ModelValidationResult};
use crate::clap::plugin::NamModelMetadata;
use crate::clap::plugin::errors;
use clack_plugin::prelude::*;
use neural_amp_modeler_rs::common::diagnostics::{NamDiagnostic, NamErrorCode};
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::loader::validate_host_model_geometry;
use neural_amp_modeler_rs::models::NamModel;
use std::path::{Path, PathBuf};

/// Returns canonical search directories for portable model/IR lookup.
///
/// These are well-known directories where users store their NAM models, shared
/// across the NAM ecosystem. The order is:
/// 1. `~/.nam/models/` — NAM ecosystem convention
/// 2. `~/NAM Models/` — alternative common location
pub(crate) fn canonical_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = match std::env::var("HOME") {
        Ok(h) => PathBuf::from(h),
        Err(_) => return dirs,
    };

    let candidate = home.join(".nam").join("models");
    if candidate.is_dir() {
        dirs.push(candidate);
    }

    let candidate = home.join("NAM Models");
    if candidate.is_dir() {
        dirs.push(candidate);
    }

    dirs
}

/// Validates that a constructed amp `LoadedModelPair` exposes `1 -> 1` (mono or
/// dual-mono) or `1 -> 2` (mono-in / stereo-out) external channel geometry.
///
/// Composite chains (`Sequential`) whose external interface is `1 -> 1` or `1 -> 2`
/// remain accepted even when intermediate stages expand to multiple internal channels;
/// MIMO (`>= 2 in`), `> 2` output channels, `0`-channel, and `Container`
/// submodels with mismatched geometry are rejected fail-closed off-RT before any
/// state or SPSC publication.
pub(crate) fn validate_amp_model_pair_geometry(
    pair: &neural_amp_modeler_rs::loader::LoadedModelPair,
    path: &Path,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<(), Box<NamDiagnostic>> {
    let Some(ref model_l) = pair.model_l else {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                .message(format!("Failed to build model: {:?}", path)),
        ));
    };

    validate_host_model_geometry(model_l).map_err(|e| {
        let (in_ch, out_ch) = e.channels();
        Box::new(
            NamDiagnostic::new(NamErrorCode::InvalidModelTopology, sys)
                .message(format!(
                    "Unsupported amp model channel geometry (left: {in_ch}-in/{out_ch}-out) in {:?}",
                    path
                ))
                .hint(
                    "This host supports 1-in/1-out and 1-in/2-out external amp models; multi-input, >2-channel, or mismatched container models are rejected before activation.",
                )
                .param("in_channels", in_ch.to_string())
                .param("out_channels", out_ch.to_string()),
        )
    })?;
    let (l_in, l_out) = (model_l.in_channels(), model_l.num_output_channels());

    if l_out == 1
        && let Some(model_r) = pair.model_r.as_deref()
        && let Err((in_ch, out_ch)) = validate_host_model_geometry(model_r)
            .map_err(|e| e.channels())
            .and_then(|()| {
                let (ri, ro) = (model_r.in_channels(), model_r.num_output_channels());
                if ri == l_in && ro == l_out {
                    Ok(())
                } else {
                    Err((ri, ro))
                }
            })
    {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::InvalidModelTopology, sys)
                .message(format!(
                    "Unsupported amp model channel geometry (right: {in_ch}-in/{out_ch}-out) in {:?}",
                    path
                ))
                .hint(
                    "Right dual-mono amp instance must match left 1-in/1-out geometry.",
                )
                .param("in_channels", in_ch.to_string())
                .param("out_channels", out_ch.to_string()),
        ));
    }

    Ok(())
}

/// Computes worst-case neural-rate buffer capacity for off-RT `set_max_buffer_size`,
/// accounting for host->model resampling expansion and up to 4x oversampling.
pub(crate) fn compute_amp_model_max_buffer_size(
    host_buffer_size: usize,
    host_rate: u32,
    model_rate: u32,
) -> usize {
    const MAX_RESAMP: usize = neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
    let resamp_max = if host_buffer_size == 0 {
        MAX_RESAMP
    } else {
        let clamped_host = u64::from(host_rate.clamp(4_000, 384_000));
        let safe_model = u64::from(model_rate.max(1));
        let capped_block = host_buffer_size.min(MAX_RESAMP) as u64;
        ((capped_block * safe_model).div_ceil(clamped_host) as usize + 64).min(MAX_RESAMP)
    };
    resamp_max.saturating_mul(4)
}

/// Builds a model pair + resampler from already-read, hash-verified bytes
/// (anti-TOCTOU single-read path).
pub(crate) fn build_model_resources_from_bytes(
    bytes: &[u8],
    model_hash: String,
    path: &Path,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<ModelResources, Box<NamDiagnostic>> {
    let path_label = path.to_string_lossy();
    let model_pair =
        neural_amp_modeler_rs::loader::ModelLoader::from_bytes_named(bytes, path_label.as_ref())
            .channel_mode(neural_amp_modeler_rs::loader::ChannelMode::DualMono)
            .load(sys)
            .map_err(|e| {
                Box::new(
                    NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                        .message(format!("Failed to load model: {:?}", path))
                        .param("error", e.to_string()),
                )
            })?;

    validate_amp_model_pair_geometry(&model_pair, path, sys)?;

    let model_rate = model_pair.sample_rate;
    if host_rate != model_rate {
        log::warn!(
            "Model sample rate ({model_rate} Hz) differs from host sample rate ({host_rate} Hz); \
             resampler will convert internally"
        );
    }

    let model_info = model_pair.model_info(path);
    let cal_meta =
        crate::clap::extensions::calibration::ModelCalibrationMeta::from_loaded_model(&model_pair);
    let metadata = model_pair.metadata.clone();
    let model_data = model_pair.model_data.clone();
    let architecture = model_pair.architecture.clone();
    let topology = model_pair.topology.clone();

    let mut model_l = model_pair.model_l;
    let is_coupled_stereo_out = model_l
        .as_deref()
        .is_some_and(|m| m.num_output_channels() > 1);
    let mut model_r = if is_coupled_stereo_out {
        None
    } else {
        model_pair.model_r
    };
    let is_dual_mono = model_r.is_some();
    let is_coupled =
        is_coupled_stereo_out || model_l.as_deref().is_some_and(|m| m.in_channels() > 1);
    let input_mult_adj = model_pair.input_mult_adj;
    let output_mult_adj = model_pair.output_mult_adj;
    let max_amp_frames =
        compute_amp_model_max_buffer_size(buffer_size as usize, host_rate, model_rate);

    // Pre-size model if buffer size is known (borrow ends before model_l is moved)
    if buffer_size > 0
        && let Some(ref mut model) = model_l
        && let Err(e) = model.set_max_buffer_size(max_amp_frames)
    {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                .message("Failed to resize model buffers for host buffer size")
                .param("buffer_size", buffer_size.to_string())
                .param("error", e.to_string()),
        ));
    }

    if buffer_size > 0
        && let Some(ref mut model) = model_r
        && let Err(e) = model.set_max_buffer_size(max_amp_frames)
    {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                .message("Failed to resize model buffers for host buffer size (R)")
                .param("buffer_size", buffer_size.to_string())
                .param("error", e.to_string()),
        ));
    }

    let new_resampler = Box::new(NamResampler::new(host_rate, model_rate).map_err(|e| {
        Box::new(
            NamDiagnostic::new(e, sys)
                .message("Failed to build resampler")
                .param("error", e.to_string()),
        )
    })?);

    // Streaming resample adapter, sized for the host buffer.
    // When `buffer_size` is 0 (pre-activation restore), `flush_pending_model()`
    // builds it at activate() time from the deferred `PendingModel`.
    let new_stream = crate::clap::plugin::build_stream_adapter(
        host_rate,
        model_rate,
        buffer_size.max(1) as usize,
    )
    .map_err(|e| {
        Box::new(
            NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                .message("Failed to build streaming resample buffer")
                .param("error", e.to_string()),
        )
    })?;

    let model_metadata = NamModelMetadata {
        architecture,
        topology,
        sample_rate: model_rate,
        modeled_by: metadata.as_ref().and_then(|m| m.modeled_by.clone()),
        gear_make: metadata.as_ref().and_then(|m| m.gear_make.clone()),
        gear_model: metadata.as_ref().and_then(|m| m.gear_model.clone()),
        gear_type: metadata.as_ref().and_then(|m| m.gear_type.clone()),
        tone_type: metadata.as_ref().and_then(|m| m.tone_type.clone()),
        date: metadata
            .as_ref()
            .and_then(|m| m.date.as_ref())
            .map(|d| match (d.year, d.month, d.day) {
                (Some(y), Some(m), Some(d)) => format!("{:04}-{:02}-{:02}", y, m, d),
                (Some(y), Some(m), None) => format!("{:04}-{:02}", y, m),
                (Some(y), None, None) => format!("{:04}", y),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty()),
        input_level_dbu: cal_meta.input_level_dbu,
        output_level_dbu: cal_meta.output_level_dbu,
        loudness: cal_meta.loudness,
    };
    Ok(ModelResources {
        model_l,
        model_r,
        new_resampler,
        new_stream,
        input_mult_adj,
        output_mult_adj,
        cal_meta,
        buffer_size,
        model_rate,
        model_metadata,
        model_info,
        model_hash,
        model_data,
        is_dual_mono,
        is_coupled,
    })
}

/// Sanitizes a file basename, ensuring it contains no directory separators,
/// traversal components (`..`), or control characters, and is strictly a single filename.
pub(crate) fn sanitize_basename(raw_name: &str) -> Option<&str> {
    if raw_name.is_empty()
        || raw_name.contains('/')
        || raw_name.contains('\\')
        || raw_name.contains("..")
        || raw_name.contains('\0')
    {
        return None;
    }
    let p = Path::new(raw_name);
    let file_name = p.file_name()?.to_str()?;
    if file_name == raw_name {
        Some(file_name)
    } else {
        None
    }
}

/// Resolves a candidate asset file inside a search directory, canonicalizing both
/// and verifying that the candidate resides strictly within the directory hierarchy.
pub(crate) fn resolve_confined_candidate(dir: &Path, clean_basename: &str) -> Option<PathBuf> {
    let dir_canon = dir.canonicalize().ok()?;
    let candidate = dir_canon.join(clean_basename);
    if !candidate.exists() {
        return None;
    }
    let cand_canon = candidate.canonicalize().ok()?;
    if cand_canon.starts_with(&dir_canon) {
        Some(cand_canon)
    } else {
        log::warn!(
            "NAM-Plug: Asset {:?} resolved outside search directory {:?}; access denied",
            candidate,
            dir_canon
        );
        None
    }
}

pub(crate) fn validate_model_full(
    loaded_params: &ProcessingParams,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<ModelValidationResult, PluginError> {
    let Some(ref path) = loaded_params.model_path else {
        // ForPreset blobs carry model_path=None but model_basename + model_hash.
        // Fall through to portable basename search so state.load() restores presets equivalently
        // to state_context.load(ForPreset).
        return validate_model_from_basename(loaded_params, host_rate, buffer_size, sys);
    };

    if path.exists() {
        // Mandatory asset identity: an asset is only adopted with a valid
        // SHA-256 digest that is verified in this same restore cycle. A missing,
        // malformed or divergent hash rejects this path — never a silent accept.
        let verified = match loaded_params.model_hash.as_deref() {
            Some(expected) if is_valid_sha256_hex(expected) => match read_model_file_bytes(path) {
                Ok((bytes, actual)) => {
                    if actual.eq_ignore_ascii_case(expected) {
                        Some((bytes, actual))
                    } else {
                        log::warn!(
                            "NAM-Plug: Model file at original path {:?} has hash mismatch (expected {}, got {}); attempting fallback",
                            path,
                            expected,
                            actual
                        );
                        None
                    }
                }
                Err(e) => {
                    log::warn!("NAM-Plug: Failed to read model file at {:?}: {}", path, e);
                    None
                }
            },
            Some(malformed) => {
                log::error!(
                    "NAM-Plug: State restore rejected — model_hash is malformed ({} chars, expected 64 hex): {malformed:?}",
                    malformed.len()
                );
                None
            }
            None => {
                log::error!(
                    "NAM-Plug: State restore rejected — model at {:?} has no saved SHA-256 hash. \
                     Re-load the model explicitly via the GUI to migrate this project.",
                    path
                );
                None
            }
        };

        if let Some((bytes, actual_hash)) = verified {
            let resources = build_model_resources_from_bytes(
                &bytes,
                actual_hash,
                path,
                host_rate,
                buffer_size,
                sys,
            )
            .map_err(|e| PluginError::Error(e))?;
            let basename = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string());
            let search_path = path.parent().map(|p| p.to_path_buf());
            let hash = Some(resources.model_hash.clone());
            return Ok((
                Some(resources),
                Some(path.clone()),
                basename,
                search_path,
                hash,
            ));
        }
    }

    // Try portable basename fallback if direct path did not exist or failed hash verification
    if loaded_params.model_basename.is_some() {
        return validate_model_from_basename(loaded_params, host_rate, buffer_size, sys);
    }

    log::error!(
        "NAM-Plug: State restore failed — model not found or failed validation at {path:?}"
    );
    Err(PluginError::Message(
        errors::state_txn::MODEL_NOT_FOUND_OR_INVALID,
    ))
}

pub(crate) fn validate_model_preset(
    loaded_params: &ProcessingParams,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<ModelValidationResult, PluginError> {
    validate_model_from_basename(loaded_params, host_rate, buffer_size, sys)
}

/// Shared basename-based portable model resolution with canonical search,
/// directory confinement, and content-hash verification. Used by both
/// `validate_model_preset()` and `validate_model_full()` when `model_path` is None or fails.
pub(crate) fn validate_model_from_basename(
    loaded_params: &ProcessingParams,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<ModelValidationResult, PluginError> {
    let Some(ref raw_basename) = loaded_params.model_basename else {
        return Ok((None, None, None, None, None));
    };

    let clean_basename = sanitize_basename(raw_basename).ok_or_else(|| {
        log::error!("NAM-Plug: Insecure or invalid model basename: {raw_basename:?}");
        PluginError::Message(errors::state_txn::MODEL_BASENAME_INVALID)
    })?;

    // Mandatory asset identity: a model reference without a valid expected digest is never adopted
    // silently. Missing/malformed hash ⇒ explicit rejection in automatic
    // restore; the only migration path is an explicit GUI re-load (which
    // recomputes the digest from the file the user picks).
    let expected_hash = loaded_params.model_hash.as_deref().ok_or_else(|| {
        log::error!(
            "NAM-Plug: State restore rejected — model basename {raw_basename:?} carries no SHA-256 \
             hash. Re-load the model explicitly via the GUI to migrate this preset/project."
        );
        PluginError::Message(errors::state_txn::MODEL_HASH_MISSING)
    })?;

    if !is_valid_sha256_hex(expected_hash) {
        log::error!(
            "NAM-Plug: State restore rejected — model_hash is malformed ({} chars, expected 64 \
             hex) for basename {raw_basename:?}",
            expected_hash.len()
        );
        return Err(PluginError::Message(
            errors::state_txn::MODEL_HASH_MALFORMED,
        ));
    }

    // Search chain: loaded search paths first, then canonical dirs.
    // Hash verification ensures content identity when multiple files share a basename.
    let search_dirs: Vec<PathBuf> = loaded_params
        .model_search_paths
        .iter()
        .cloned()
        .chain(canonical_search_dirs())
        .collect();

    for dir in &search_dirs {
        let Some(candidate) = resolve_confined_candidate(dir, clean_basename) else {
            continue;
        };

        match read_model_file_bytes(&candidate) {
            Ok((bytes, actual)) if actual.eq_ignore_ascii_case(expected_hash) => {
                let resources = build_model_resources_from_bytes(
                    &bytes,
                    actual,
                    &candidate,
                    host_rate,
                    buffer_size,
                    sys,
                )
                .map_err(|e| PluginError::Error(e))?;
                let basename_from_path = candidate
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string());
                let search_path = candidate.parent().map(|p| p.to_path_buf());
                let hash = Some(resources.model_hash.clone());
                log::info!("NAM-Plug: Resolved model via basename search: {candidate:?}");
                return Ok((
                    Some(resources),
                    Some(candidate),
                    basename_from_path,
                    search_path,
                    hash,
                ));
            }
            Ok((_, actual)) => {
                log::debug!(
                    "NAM-Plug: Skipping {candidate:?} — hash mismatch (expected {expected_hash}, got {actual})"
                );
                continue;
            }
            Err(e) => {
                log::warn!(
                    "NAM-Plug: Skipping {candidate:?} — failed to read/hash candidate ({e}); refusing unverified adoption"
                );
                continue;
            }
        }
    }

    let searched = search_dirs
        .iter()
        .map(|d| format!("{d:?}/"))
        .collect::<Vec<_>>()
        .join(", ");
    log::error!(
        "NAM-Plug: State restore failed — model basename {clean_basename:?} not found in: [{searched}]"
    );
    Err(PluginError::Message(
        errors::state_txn::MODEL_NOT_FOUND_PORTABLE,
    ))
}
