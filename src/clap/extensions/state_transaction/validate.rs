// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! State restoration validation phase: off-RT asset checks, model loading, and IR construction.

mod cabinet;
mod hashing;
mod model;

pub(crate) use cabinet::*;
pub(crate) use hashing::*;
pub(crate) use model::*;

use super::RestoreMode;
use crate::clap::extensions::cabinet::{CabAssetKind, CabSlotDsp, CabUiMeta};
use crate::clap::plugin::NamModelMetadata;
use clack_plugin::prelude::*;
use neural_amp_modeler_rs::common::diagnostics::ModelInfo;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::dsp::resampling::StreamingResampleBuffer;
use neural_amp_modeler_rs::models::StaticModel;
use std::path::PathBuf;

/// Validated model resources ready for transfer to the real-time processing thread.
///
/// Holds all heap-allocated DSP components and metadata constructed off-RT
/// during validation. These assets are passed across threads via lock-free SPSC
/// commands or staged for host restart cycles.
pub(crate) struct ModelResources {
    /// Pre-warmed model instance, boxed for heap transfer across the SPSC ring.
    pub(crate) model_l: Option<Box<StaticModel>>,
    /// Pre-warmed model instance for right channel in dual-mono mode.
    pub(crate) model_r: Option<Box<StaticModel>>,
    /// Multi-rate resampler matching host sample rate to model native rate.
    pub(crate) new_resampler: Box<NamResampler>,
    /// Streaming circular buffer for pitch/sample-rate conversion history.
    pub(crate) new_stream: Box<StreamingResampleBuffer>,
    /// Pre-computed input level multiplier adjustment (calibration).
    pub(crate) input_mult_adj: f32,
    /// Pre-computed output level multiplier adjustment (calibration).
    pub(crate) output_mult_adj: f32,
    /// Model calibration metadata extracted for runtime parameter recomputation.
    pub(crate) cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta,
    /// Negotiated host block size (frames) at validation time. Carried so the
    /// restore path can size the off-RT prewarm-cost calibration block without
    /// exceeding the model's `max_buffer_size`.
    pub(crate) buffer_size: u32,
    /// Native sample rate expected by the model architecture.
    pub(crate) model_rate: u32,
    /// Model metadata extracted from the file header (name, author, architecture).
    pub(crate) model_metadata: NamModelMetadata,
    /// Static model diagnostics snapshot for error reporting and telemetry.
    pub(crate) model_info: ModelInfo,
    /// Streaming SHA-256 digest of the model file for cache validation and state tracking.
    pub(crate) model_hash: String,
    /// Parsed root model data retained so SRI banks can be rebuilt off-RT
    /// without re-reading the model file from disk.
    pub(crate) model_data:
        Option<std::sync::Arc<neural_amp_modeler_rs::loader::nam_json::NamModelData>>,
    /// `true` when the loaded pair is a True Dual-Mono (two independent mono models).
    pub(crate) is_dual_mono: bool,
    /// `true` when the loaded model has a coupled (non-mono) topology.
    pub(crate) is_coupled: bool,
}

/// Validated single-slot cabinet resources (WAV IR or 1-in/1-out/1-in/2-out NAM/NAMB).
pub(crate) struct IrResources {
    /// Pre-configured cabinet DSP resource ready for atomic swap into the audio pipeline.
    pub(crate) slot: Option<CabSlotDsp>,
    /// Format kind of the cabinet asset.
    pub(crate) kind: CabAssetKind,
    /// Raw floating-point IR samples (WAV only) for rate renegotiation or policy rebuilds.
    pub(crate) samples: Vec<f32>,
    /// Sampling rate corresponding to the loaded WAV IR or neural cabinet.
    pub(crate) sample_rate: u32,
    /// Verified raw bytes of a neural cabinet model (`.nam`/`.namb`) for rebuilds on restart.
    pub(crate) nam_raw: Option<(CabAssetKind, Vec<u8>)>,
    /// Disambiguated UI display metadata.
    pub(crate) ui_meta: CabUiMeta,
}

/// Holds all resources that passed validation, ready for atomic commit.
///
/// Encapsulates the entire off-RT validation payload: parameter set, pre-warmed
/// model pipeline, impulse response adapter, disk paths, and cryptographic digests.
/// No further allocation or disk I/O is required once this structure is constructed.
pub(crate) struct ValidatedRestore {
    /// Plugin processing parameters extracted and validated from state.
    pub(crate) params: ProcessingParams,
    /// Validated model DSP resources, if a model was specified and verified.
    pub(crate) model: Option<ModelResources>,
    /// Canonical filesystem path to the model file on disk.
    pub(crate) model_path_on_disk: Option<PathBuf>,
    /// Human-readable file basename for UI display.
    pub(crate) model_basename: Option<String>,
    /// Directory to prepend to search paths if model was resolved dynamically.
    pub(crate) model_search_path_to_add: Option<PathBuf>,
    /// Cryptographic SHA-256 digest of the model file.
    pub(crate) model_hash: Option<String>,
    /// Validated IR convolution resources, if an IR was specified and verified.
    pub(crate) ir: Option<IrResources>,
    /// Canonical filesystem path to the impulse response file.
    pub(crate) ir_path_on_disk: Option<String>,
    /// Cryptographic SHA-256 digest of the impulse response file.
    pub(crate) ir_hash: Option<String>,
    /// Restored IR level policy.
    pub(crate) ir_level_policy: crate::clap::extensions::ir_level_policy::IrLevelPolicy,
    /// Restored input calibration and output mode configuration.
    pub(crate) calibration: crate::clap::extensions::calibration::CalibrationConfig,
    /// Restored noise gate operating mode.
    pub(crate) gate_mode: crate::clap::extensions::gate_mode::GateMode,
    /// Restored independent cabinet bypass state.
    pub(crate) cab_bypass: bool,
    /// Restored conditioning flags (DC blocker, Gate Active, Output Limit, gate profile).
    pub(crate) conditioning: crate::clap::extensions::state::ConditioningState,
}

/// Tuple result of off-RT model validation:
/// `(resources, path_on_disk, basename, search_path_to_add, sha256_hash)`.
pub(crate) type ModelValidationResult = (
    Option<ModelResources>,
    Option<PathBuf>,
    Option<String>,
    Option<PathBuf>,
    Option<String>,
);

/// Tuple result of off-RT impulse response validation:
/// `(resources, path_on_disk, sha256_hash)`.
pub(crate) type IrValidationResult = (Option<IrResources>, Option<String>, Option<String>);

/// Validates state parameters and off-RT assets, constructing all pre-warmed DSP structures.
///
/// This function runs strictly on the main/off-RT thread:
/// - Verifies file integrity, permissions, and cryptographic checksums on disk.
/// - Loads and parses neural net weights into heap-allocated static models.
/// - Configures multi-rate resamplers and streaming buffers.
/// - Decodes impulse response audio and sets up the FFT convolution engine.
///
/// Returns a [`ValidatedRestore`] containing all pre-warmed resources, or a descriptive
/// [`PluginError`] if any asset is missing, corrupted, or incompatible.
#[expect(
    clippy::too_many_arguments,
    reason = "Atomic state restore transaction carries loaded policy, calibration, gate mode, cab bypass, conditioning, host config, and mode"
)]
pub(crate) fn validate_and_build_with_cab(
    loaded_params: &ProcessingParams,
    ir_level_policy: crate::clap::extensions::ir_level_policy::IrLevelPolicy,
    calibration: crate::clap::extensions::calibration::CalibrationConfig,
    gate_mode: crate::clap::extensions::gate_mode::GateMode,
    cab_bypass: bool,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
    conditioning: crate::clap::extensions::state::ConditioningState,
    mode: &RestoreMode,
) -> Result<ValidatedRestore, PluginError> {
    let mut maybe_model = match mode {
        RestoreMode::Full => validate_model_full(loaded_params, host_rate, buffer_size, sys)?,
        RestoreMode::ForPreset => {
            validate_model_preset(loaded_params, host_rate, buffer_size, sys)?
        }
    };

    if let Some(ref mut resources) = maybe_model.0 {
        let (in_mult, out_mult) =
            crate::clap::extensions::calibration::compute_calibration_multipliers(
                resources.cal_meta,
                calibration,
            );
        resources.input_mult_adj = in_mult;
        resources.output_mult_adj = out_mult;
    }

    let params = loaded_params.clone();

    let (maybe_ir, ir_path_on_disk, ir_hash) =
        validate_ir(loaded_params, ir_level_policy, host_rate, buffer_size, sys)?;

    Ok(ValidatedRestore {
        params,
        model: maybe_model.0,
        model_path_on_disk: maybe_model.1,
        model_basename: maybe_model.2,
        model_search_path_to_add: maybe_model.3,
        model_hash: maybe_model.4,
        ir: maybe_ir,
        ir_path_on_disk,
        ir_hash,
        ir_level_policy,
        calibration,
        gate_mode,
        cab_bypass,
        conditioning,
    })
}
