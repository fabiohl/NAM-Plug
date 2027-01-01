// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Pre-activate local commit path.

use super::publish::{
    IrColdMetadata, ParamCommitPayload, clear_cold_ir_state, clear_cold_model_state,
    commit_params_and_rt_atomics, notify_host_after_commit, publish_ir_metadata,
    store_ir_policy_atomics,
};
use super::*;

/// Pre-activate path (`buffer_size == 0`): there is no audio thread, so the
/// restore commits locally and atomically on the main thread. The model is
/// retained in `pending_model` for `flush_pending_model()` on `activate()`.
pub(super) fn local_commit(
    validated: ValidatedRestore,
    main_thread: &NamClapMainThread,
    mode: &RestoreMode,
) -> Result<(), PluginError> {
    let ValidatedRestore {
        params: validated_params,
        model,
        model_path_on_disk,
        model_basename,
        model_search_path_to_add,
        model_hash,
        ir,
        ir_path_on_disk,
        ir_hash,
        ir_level_policy,
        calibration,
        gate_mode,
        cab_bypass,
        conditioning,
    } = validated;

    // ── Commit model (local) ──
    if let Some(resources) = model {
        let ModelResources {
            model_l,
            model_r,
            new_resampler: _,
            new_stream: _,
            input_mult_adj,
            output_mult_adj,
            cal_meta,
            buffer_size: _,
            model_rate,
            model_metadata,
            model_info,
            model_hash: _,
            model_data,
            is_dual_mono,
            is_coupled,
        } = resources;

        // Store full WaveNet weights for slimmable rebuild.
        *lock_cold(
            &main_thread.shared.cold.full_wavenet_model,
            "full_wavenet_model",
        ) = model_l.as_ref().and_then(|m| {
            if let StaticModel::WavenetDyn(w) = m.as_ref() {
                clone_wavenet_for_slimmable_storage(w).ok()
            } else {
                None
            }
        });

        *lock_cold(
            &main_thread.shared.cold.ui_model_metadata,
            "ui_model_metadata",
        ) = Some(model_metadata);
        *lock_cold(&main_thread.shared.cold.ui_model_info, "ui_model_info") = Some(model_info);
        let mem_bytes = model_l.as_ref().map(|m| m.memory_footprint()).unwrap_or(0);
        main_thread
            .shared
            .cold
            .ui_model_memory_bytes
            .store(mem_bytes, Ordering::Relaxed);

        *lock_cold(&main_thread.shared.cold.pending_model, "pending_model") = Some(PendingModel {
            generation: main_thread.shared.cold.allocate_model_generation(),
            model: model_l,
            model_r,
            model_rate,
            input_mult_adj,
            output_mult_adj,
            cal_meta,
        });
        main_thread
            .shared
            .cold
            .model_load_counter
            .fetch_add(1, Ordering::Relaxed);
        main_thread
            .shared
            .cold
            .model_sample_rate
            .store(model_rate, Ordering::Relaxed);
        main_thread
            .shared
            .cold
            .model_is_dual_mono
            .store(is_dual_mono, Ordering::Relaxed);
        main_thread
            .shared
            .cold
            .model_is_coupled
            .store(is_coupled, Ordering::Relaxed);
        *lock_cold(&main_thread.shared.cold.model_data, "model_data") = model_data;

        if let Some(ref basename) = model_basename {
            *lock_cold(&main_thread.shared.cold.ui_model_name, "ui_model_name") = basename.clone();
            log::info!(
                "Model restored (local): {:?}",
                model_path_on_disk.as_deref().unwrap_or(Path::new(""))
            );
        }
    } else if let RestoreMode::Full = mode {
        clear_cold_model_state(main_thread.shared);
        *lock_cold(&main_thread.shared.cold.pending_model, "pending_model") = Some(PendingModel {
            generation: main_thread.shared.cold.allocate_model_generation(),
            model: None,
            model_r: None,
            model_rate: 48000,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
        });
    }

    // ── Commit IR (local) ──
    store_ir_policy_atomics(main_thread.shared, ir_level_policy);
    if let Some(resources) = ir {
        let IrResources {
            slot,
            kind,
            samples,
            sample_rate,
            nam_raw,
            ui_meta,
        } = resources;
        if let Some(slot) = slot {
            let mut staged_swap = main_thread.staged_swap.borrow_mut();
            let staged = staged_swap.get_or_insert_with(StagedSwap::default);
            staged.ir = Some(Some(slot));
        }
        publish_ir_metadata(
            main_thread,
            IrColdMetadata {
                path: ir_path_on_disk,
                hash: ir_hash,
                kind_u8: kind.to_u8(),
                is_wav: kind == CabAssetKind::WavIr,
                samples: Some(samples),
                sample_rate,
                nam_raw,
                ui_meta: Some(ui_meta),
            },
        );
    } else if let RestoreMode::Full = mode {
        let mut staged_swap = main_thread.staged_swap.borrow_mut();
        let staged = staged_swap.get_or_insert_with(StagedSwap::default);
        staged.ir = Some(None);
        drop(staged_swap);
        clear_cold_ir_state(main_thread);
    }

    // ── Commit parameters (local; no SPSC push: no audio thread yet) ──
    commit_params_and_rt_atomics(
        main_thread,
        mode,
        ParamCommitPayload {
            params: validated_params,
            model_path_on_disk,
            model_basename,
            model_hash,
            model_search_path_to_add,
            calibration,
            gate_mode,
            cab_bypass,
            publish_rt_atomics: true,
        },
    );
    store_conditioning_atomics(&main_thread.shared.ui_to_rt, conditioning);
    main_thread.shared.bump_generation();

    notify_host_after_commit(main_thread);

    Ok(())
}
