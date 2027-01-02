// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Off-RT neural cabinet model builders for [`super::CabNamSlot`] and [`super::CabSlotDsp`].

use super::{CabAssetKind, CabMixBuf, CabNamMeta, CabNamSlot, CabSlotDsp};
use neural_amp_modeler_rs::common::diagnostics::{NamDiagnostic, NamErrorCode, SystemSnapshot};
use neural_amp_modeler_rs::dsp::cabsim::compute_nam_tail_budget;
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
use neural_amp_modeler_rs::dsp::resampling::{MAX_STREAM_BLOCK, StreamingResampleBuffer};
use neural_amp_modeler_rs::loader::{ChannelMode, ModelLoader, validate_host_model_geometry};
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use std::path::Path;

/// Upper bound matching `StreamingResampleBuffer`'s internal `MAX_MODEL_CAP`
/// (`MAX_STREAM_BLOCK * 8`). Prevents silent truncation at `MAX_STREAM_BLOCK`
/// while bounding off-RT scratch allocations.
const MAX_CAB_MODEL_BLOCK: usize = MAX_STREAM_BLOCK.saturating_mul(8);

/// Off-RT full prewarm (`prewarm_reset` followed by complete stabilization).
pub(super) fn prewarm_model_to_completion(model: &mut StaticModel) {
    model.prewarm_reset();
    for _ in 0..64 {
        if model.prewarm_complete() {
            break;
        }
        let _ = model.prewarm_step(usize::MAX);
    }
}

/// Parses, validates, prewarms, and builds a stereo/dual-mono [`CabNamSlot`] from file bytes off-RT.
pub fn build_cab_nam_from_bytes(
    bytes: &[u8],
    kind: CabAssetKind,
    path_for_diag: &Path,
    host_rate: u32,
    max_block: usize,
    dual_mono: bool,
    sys: &SystemSnapshot,
) -> Result<(CabNamSlot, CabNamMeta), Box<NamDiagnostic>> {
    if kind == CabAssetKind::WavIr {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::IrLoadFailed, sys)
                .message("Internal error: build_cab_nam_from_bytes called for WAV IR"),
        ));
    }

    let source_label = path_for_diag.to_string_lossy();
    let channel_mode = if dual_mono {
        ChannelMode::DualMono
    } else {
        ChannelMode::Mono
    };
    let loaded = ModelLoader::from_bytes_named(bytes, source_label.as_ref())
        .channel_mode(channel_mode)
        .load(sys)
        .map_err(|e| Box::new(NamDiagnostic::new(e.code(), sys).message(e.to_string())))?;

    let mut model_l = loaded.model_l.ok_or_else(|| {
        Box::new(
            NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                .message("Cabinet NAM build returned empty left model"),
        )
    })?;
    validate_host_model_geometry(&model_l).map_err(|e| {
        let (in_ch, out_ch) = e.channels();
        Box::new(
            NamDiagnostic::new(NamErrorCode::InvalidModelTopology, sys)
                .message(format!(
                    "Cabinet NAM model must be 1-in/1-out or 1-in/2-out (got {in_ch}-in/{out_ch}-out)"
                ))
                .hint("Multi-input, >2-channel, or inconsistent container models are not supported in the cabinet slot."),
        )
    })?;
    let (cab_in_ch, cab_out_ch) = (model_l.in_channels(), model_l.num_output_channels());
    let mut model_r = if cab_out_ch == 2 {
        None
    } else {
        loaded.model_r
    };
    if cab_out_ch == 1
        && let Some(ref mr) = model_r
        && let Err((in_ch, out_ch)) = validate_host_model_geometry(mr)
            .map_err(|e| e.channels())
            .and_then(|()| {
                let (ri, ro) = (mr.in_channels(), mr.num_output_channels());
                if ri == cab_in_ch && ro == cab_out_ch {
                    Ok(())
                } else {
                    Err((ri, ro))
                }
            })
    {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::InvalidModelTopology, sys).message(format!(
                "Cabinet NAM right-channel clone must be strictly 1-in/1-out (got {in_ch}-in/{out_ch}-out)"
            )),
        ));
    }

    let safe_host_rate = host_rate.clamp(4_000, 384_000);
    let model_rate = loaded.sample_rate.max(1);
    let clamped_block = max_block.clamp(1, MAX_STREAM_BLOCK.min(MAX_RESAMP_BUF));

    let stream = StreamingResampleBuffer::new(safe_host_rate, model_rate, clamped_block)
        .map(Box::new)
        .map_err(|e| {
            Box::new(
                NamDiagnostic::new(e, sys)
                    .message("Failed to build streaming resampler for cabinet NAM model"),
            )
        })?;

    // Compute exact worst-case model-rate block size matching StreamingResampleBuffer
    // so model buffers and 1->2 mono-mix scratch never truncate at MAX_STREAM_BLOCK.
    let max_model_block =
        StreamingResampleBuffer::max_model_samples(clamped_block, safe_host_rate, model_rate);
    if max_model_block == 0 || max_model_block > MAX_CAB_MODEL_BLOCK {
        return Err(Box::new(
            NamDiagnostic::new(NamErrorCode::OutOfMemory, sys).message(format!(
                "Cabinet NAM model-rate block size {max_model_block} exceeds limit {MAX_CAB_MODEL_BLOCK} \
                 (host_rate={safe_host_rate}, model_rate={model_rate}, max_block={clamped_block})"
            )),
        ));
    }

    model_l.set_max_buffer_size(max_model_block).map_err(|e| {
        Box::new(
            NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                .message("Failed to resize cabinet left NAM model buffer")
                .param("error", e.to_string()),
        )
    })?;
    prewarm_model_to_completion(&mut model_l);

    if let Some(ref mut mr) = model_r {
        mr.set_max_buffer_size(max_model_block).map_err(|e| {
            Box::new(
                NamDiagnostic::new(NamErrorCode::ModelBuildFailed, sys)
                    .message("Failed to resize cabinet right NAM model buffer")
                    .param("error", e.to_string()),
            )
        })?;
        prewarm_model_to_completion(mr);
    }

    let latency_samples = stream.latency_samples();
    let receptive_field = model_l.receptive_field();
    let tail_budget = compute_nam_tail_budget(&model_l, model_rate, safe_host_rate);

    let mem_bytes =
        model_l.memory_footprint() + model_r.as_ref().map_or(0, |m| m.memory_footprint());

    let meta_opt = loaded.metadata.as_ref();
    let meta = CabNamMeta {
        kind,
        architecture: loaded.architecture,
        sample_rate: model_rate,
        receptive_field,
        gear_type: meta_opt.and_then(|m| m.gear_type.clone()),
        gear_make: meta_opt.and_then(|m| m.gear_make.clone()),
        gear_model: meta_opt.and_then(|m| m.gear_model.clone()),
        memory_bytes: mem_bytes,
    };

    let mono_mix_buf = if cab_out_ch == 2 {
        Some(CabMixBuf::try_new_zeroed(max_model_block).map_err(|e| {
            Box::new(NamDiagnostic::new(NamErrorCode::OutOfMemory, sys).message(format!(
                "Failed to allocate cabinet 1->2 mono mix buffer ({max_model_block} samples): {e}"
            )))
        })?)
    } else {
        None
    };

    let slot = CabNamSlot {
        model_l,
        model_r,
        stream,
        mono_mix_buf,
        max_model_block,
        model_rate,
        host_rate: safe_host_rate,
        latency_samples,
        receptive_field,
        tail_budget,
        remaining_tail: 0,
    };

    Ok((slot, meta))
}

/// Rebuilds a [`CabSlotDsp::NamModel`] off-RT from raw bytes for the negotiated host config.
pub fn build_cab_nam_slot_for_host(
    kind: CabAssetKind,
    bytes: &[u8],
    path_for_diag: &Path,
    host_rate: u32,
    max_block: usize,
) -> Result<(CabSlotDsp, CabNamMeta), String> {
    let sys = SystemSnapshot::capture();
    build_cab_nam_from_bytes(bytes, kind, path_for_diag, host_rate, max_block, true, &sys)
        .map(|(slot, meta)| (CabSlotDsp::NamModel(slot), meta))
        .map_err(|e| e.to_string())
}

/// Rebuilds a neural [`CabSlotDsp`] from `ColdShared::cab_nam_raw_bytes`
/// off-RT, returning `Ok(None)` when no neural cabinet asset is active.
pub(crate) fn build_cab_nam_from_cold(
    cold: &crate::clap::plugin::shared::ColdShared,
    partition_size: usize,
    host_rate: u32,
) -> Result<Option<CabSlotDsp>, clack_plugin::prelude::PluginError> {
    use crate::clap::plugin::errors::{self, static_plugin_error};
    use std::sync::atomic::Ordering;

    let diag_path = cold
        .ir_path
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| "cabinet.nam".to_string());
    let kind = CabAssetKind::from_u8(cold.cab_kind.load(Ordering::Relaxed));
    if let Some(k) = kind
        && k.is_neural()
    {
        let raw_guard = cold.cab_nam_raw_bytes.lock().map_err(|e| {
            static_plugin_error(
                errors::dsp_resources::CAB_NAM_STORAGE_LOCK_POISONED,
                format_args!("{e}"),
            )
        })?;
        let Some((stored_kind, ref bytes)) = *raw_guard else {
            return Ok(None);
        };
        let (slot, _meta) = build_cab_nam_slot_for_host(
            stored_kind,
            bytes,
            Path::new(&diag_path),
            host_rate,
            partition_size,
        )
        .map_err(|e| static_plugin_error(errors::dsp_resources::CAB_NAM_BUILD_FAILED, e))?;
        return Ok(Some(slot));
    }
    Ok(None)
}

/// Rebuilds a neural [`CabSlotDsp`] from override bytes or `ColdShared::cab_nam_raw_bytes`.
pub(crate) fn build_cab_nam_from_shared(
    shared: &crate::clap::plugin::NamClapShared,
    override_nam: Option<(CabAssetKind, &[u8])>,
    partition_size: usize,
    host_rate: u32,
) -> Result<Option<CabSlotDsp>, clack_plugin::prelude::PluginError> {
    use crate::clap::plugin::errors::{self, static_plugin_error};

    if let Some((kind, bytes)) = override_nam {
        let diag_path = shared
            .cold
            .ir_path
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| "cabinet.nam".to_string());
        let (slot, _meta) = build_cab_nam_slot_for_host(
            kind,
            bytes,
            Path::new(&diag_path),
            host_rate,
            partition_size,
        )
        .map_err(|e| static_plugin_error(errors::dsp_resources::CAB_NAM_BUILD_FAILED, e))?;
        return Ok(Some(slot));
    }
    build_cab_nam_from_cold(&shared.cold, partition_size, host_rate)
}
