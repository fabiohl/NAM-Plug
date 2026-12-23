// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::hashing::{compute_bytes_hash, is_valid_sha256_hex, read_ir_file_bytes};
use super::{IrResources, IrValidationResult};
use crate::clap::extensions::cabinet::{
    CabAssetKind, CabSlotDsp, CabUiMeta, build_cab_nam_from_bytes,
};
use crate::clap::plugin::errors;
use clack_plugin::prelude::*;
use neural_amp_modeler_rs::common::diagnostics::{NamDiagnostic, NamErrorCode};
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimLoadedIr;
use std::path::Path;

/// Loads [`CabSimLoadedIr`] from verified in-memory bytes, eliminating TOCTOU races
/// with external filesystem replacement. The raw IR is kept unleveled; the
/// active level policy is applied when the convolution kernel is built.
pub(crate) fn load_cabsim_from_verified_bytes(
    data: &[u8],
    _host_rate: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
    path_for_log: &Path,
) -> Result<Box<CabSimLoadedIr>, Box<NamDiagnostic>> {
    CabSimLoadedIr::load_from_memory(
        data,
        0,
        crate::clap::extensions::ir_level_policy::IrLevelPolicy::Preserved,
    )
    .map_err(|e| {
        Box::new(
            NamDiagnostic::new(NamErrorCode::IrLoadFailed, sys)
                .message(format!("Failed to load cab-sim IR: {:?}", path_for_log))
                .param("error", e.to_string()),
        )
    })
}

/// Builds single-slot cabinet resources (`.wav` IR or 1-in/1-out/1-in/2-out `.nam`/`.namb` model) from memory.
pub(crate) fn build_cab_resources_from_bytes(
    data: &[u8],
    kind: CabAssetKind,
    path_for_diagnostic: &Path,
    ir_level_policy: crate::clap::extensions::ir_level_policy::IrLevelPolicy,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<IrResources, Box<NamDiagnostic>> {
    let partition_size = if buffer_size > 0 {
        buffer_size as usize
    } else {
        256
    };

    match kind {
        CabAssetKind::WavIr => {
            let cabsim =
                load_cabsim_from_verified_bytes(data, host_rate, sys, path_for_diagnostic)?;
            let pair = crate::clap::extensions::ir_level_policy::build_cabsim_pair_from_raw(
                &cabsim.samples_l,
                cabsim.original_rate,
                host_rate,
                partition_size,
                ir_level_policy,
                sys,
            )?;
            let ui_meta = CabUiMeta::from_wav(
                path_for_diagnostic,
                cabsim.samples_l.len(),
                cabsim.original_rate,
            );
            Ok(IrResources {
                slot: Some(CabSlotDsp::WavIr(Box::new(pair))),
                kind: CabAssetKind::WavIr,
                samples: cabsim.samples_l,
                sample_rate: cabsim.original_rate,
                nam_raw: None,
                ui_meta,
            })
        }
        CabAssetKind::NamModel | CabAssetKind::NambModel => {
            let (cab_nam, meta) = build_cab_nam_from_bytes(
                data,
                kind,
                path_for_diagnostic,
                host_rate,
                partition_size,
                true,
                sys,
            )?;
            let ui_meta = CabUiMeta::from_nam(path_for_diagnostic, &meta);
            Ok(IrResources {
                slot: Some(CabSlotDsp::NamModel(cab_nam)),
                kind,
                samples: Vec::new(),
                sample_rate: meta.sample_rate,
                nam_raw: Some((kind, data.to_vec())),
                ui_meta,
            })
        }
    }
}

pub(crate) fn validate_ir(
    loaded_params: &ProcessingParams,
    ir_level_policy: crate::clap::extensions::ir_level_policy::IrLevelPolicy,
    host_rate: u32,
    buffer_size: u32,
    sys: &neural_amp_modeler_rs::common::diagnostics::SystemSnapshot,
) -> Result<IrValidationResult, PluginError> {
    let Some(ref ir_path) = loaded_params.ir_path else {
        return Ok((None, None, None));
    };

    if !ir_path.exists() {
        log::error!("NAM-Plug: State restore failed — IR not found at {ir_path:?}");
        return Err(PluginError::Message(errors::state_txn::IR_NOT_FOUND));
    }

    // Mandatory asset identity: the same mandatory-digest rule applies to the IR. A missing or
    // malformed `ir_hash` never loads the WAV; the migration path is an
    // explicit GUI re-load of the IR file.
    let expected_hash = loaded_params.ir_hash.as_deref().ok_or_else(|| {
        log::error!(
            "NAM-Plug: State restore rejected — IR at {ir_path:?} carries no SHA-256 hash. \
             Re-load the IR explicitly via the GUI to migrate this project."
        );
        PluginError::Message(errors::state_txn::IR_HASH_MISSING)
    })?;

    if !is_valid_sha256_hex(expected_hash) {
        log::error!(
            "NAM-Plug: State restore rejected — ir_hash is malformed ({} chars, expected 64 hex) for {ir_path:?}",
            expected_hash.len()
        );
        return Err(PluginError::Message(errors::state_txn::IR_HASH_MALFORMED));
    }

    let Some(cab_kind) = CabAssetKind::detect_from_path(ir_path) else {
        log::error!("NAM-Plug: State restore failed — unsupported cabinet format for {ir_path:?}");
        return Err(PluginError::Message(
            errors::dsp_resources::CAB_NAM_BUILD_FAILED,
        ));
    };

    // Read bytes once: hash computation and decoding operate on the exact same buffer in memory.
    let ir_bytes = read_ir_file_bytes(ir_path).map_err(|e| {
        log::error!("NAM-Plug: Failed to read IR file at {:?}: {}", ir_path, e);
        PluginError::Message(errors::state_txn::IR_HASH_FAILED)
    })?;

    let actual_hash = compute_bytes_hash(&ir_bytes);
    if !actual_hash.eq_ignore_ascii_case(expected_hash) {
        log::error!(
            "NAM-Plug: IR file at {:?} hash mismatch (expected {}, got {})",
            ir_path,
            expected_hash,
            actual_hash
        );
        return Err(PluginError::Message(errors::state_txn::IR_HASH_MISMATCH));
    }

    let resources = build_cab_resources_from_bytes(
        &ir_bytes,
        cab_kind,
        ir_path,
        ir_level_policy,
        host_rate,
        buffer_size,
        sys,
    )
    .map_err(|e| PluginError::Error(e))?;
    Ok((
        Some(resources),
        Some(ir_path.to_string_lossy().to_string()),
        Some(actual_hash),
    ))
}
