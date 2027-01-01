// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

/// Advances the telemetry load counter once a restore carrying a model has been
/// delivered to the audio thread. Kept at delivery (push) time
/// so synchronous callers observe the counter advance without
/// waiting for the ack; UI/path/hash publication still waits for the ack.
pub(crate) fn note_model_delivered(main_thread: &NamClapMainThread, publish: &RestorePublish) {
    if publish.model.is_some() {
        main_thread
            .shared
            .cold
            .model_load_counter
            .fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn clear_cold_model_state(shared: &crate::clap::plugin::NamClapShared) {
    *lock_cold(&shared.cold.full_wavenet_model, "full_wavenet_model") = None;
    *lock_cold(&shared.cold.ui_model_metadata, "ui_model_metadata") = None;
    *lock_cold(&shared.cold.ui_model_info, "ui_model_info") = None;
    shared
        .cold
        .ui_model_memory_bytes
        .store(0, Ordering::Relaxed);
    lock_cold(&shared.cold.ui_model_name, "ui_model_name").clear();
    shared
        .cold
        .model_sample_rate
        .store(48000, Ordering::Relaxed);
    shared
        .cold
        .model_is_dual_mono
        .store(false, Ordering::Relaxed);
    shared.cold.model_is_coupled.store(false, Ordering::Relaxed);
    *lock_cold(&shared.cold.model_data, "model_data") = None;
}

pub(super) fn store_ir_policy_atomics(
    shared: &crate::clap::plugin::NamClapShared,
    policy: crate::clap::extensions::ir_level_policy::IrLevelPolicy,
) {
    shared
        .cold
        .ir_level_policy
        .store(policy.to_u8(), Ordering::Relaxed);
    shared
        .ui_to_rt
        .param_ir_level_policy
        .store(policy.to_u8(), Ordering::Relaxed);
}

pub(super) struct IrColdMetadata {
    pub(super) path: Option<String>,
    pub(super) hash: Option<String>,
    pub(super) kind_u8: u8,
    pub(super) is_wav: bool,
    pub(super) samples: Option<Vec<f32>>,
    pub(super) sample_rate: u32,
    pub(super) nam_raw: Option<(CabAssetKind, Vec<u8>)>,
    pub(super) ui_meta: Option<crate::clap::extensions::cabinet::CabUiMeta>,
}

pub(super) fn publish_ir_metadata(main_thread: &NamClapMainThread, meta: IrColdMetadata) {
    *lock_cold(&main_thread.shared.cold.ir_path, "ir_path") = meta.path.clone();
    *lock_cold(&main_thread.shared.cold.ir_hash, "ir_hash") = meta.hash.clone();
    main_thread
        .shared
        .cold
        .cab_kind
        .store(meta.kind_u8, Ordering::Relaxed);
    *lock_cold(
        &main_thread.shared.cold.cab_nam_raw_bytes,
        "cab_nam_raw_bytes",
    ) = meta.nam_raw;
    *lock_cold(&main_thread.shared.cold.cab_ui_meta, "cab_ui_meta") = meta.ui_meta;
    if meta.is_wav {
        *lock_cold(&main_thread.shared.cold.ir_raw_samples, "ir_raw_samples") = meta.samples;
        main_thread
            .shared
            .cold
            .ir_raw_sample_rate
            .store(meta.sample_rate, Ordering::Relaxed);
    } else {
        *lock_cold(&main_thread.shared.cold.ir_raw_samples, "ir_raw_samples") = None;
        main_thread
            .shared
            .cold
            .ir_raw_sample_rate
            .store(0, Ordering::Relaxed);
    }
    let mut params = main_thread.params.borrow_mut();
    params.ir_path = meta.path.map(PathBuf::from);
    params.ir_hash = meta.hash;
}

pub(super) fn clear_cold_ir_state(main_thread: &NamClapMainThread) {
    publish_ir_metadata(
        main_thread,
        IrColdMetadata {
            path: None,
            hash: None,
            kind_u8: 0,
            is_wav: false,
            samples: None,
            sample_rate: 0,
            nam_raw: None,
            ui_meta: None,
        },
    );
}

pub(super) struct ParamCommitPayload {
    pub(super) params: ProcessingParams,
    pub(super) model_path_on_disk: Option<PathBuf>,
    pub(super) model_basename: Option<String>,
    pub(super) model_hash: Option<String>,
    pub(super) model_search_path_to_add: Option<PathBuf>,
    pub(super) calibration: crate::clap::extensions::calibration::CalibrationConfig,
    pub(super) gate_mode: crate::clap::extensions::gate_mode::GateMode,
    pub(super) cab_bypass: bool,
    /// When `false` (ack path for a transaction the audio thread already
    /// applied), RT parameter atomics are left untouched so host automation
    /// applied between push and ack is never overwritten.
    pub(super) publish_rt_atomics: bool,
}

/// Applies restored parameters to `main_thread.params`, publishes RT atomics
/// (when not already applied on RT), clears in-flight mirrors, and returns
/// after releasing every `RefCell` borrow.
pub(super) fn commit_params_and_rt_atomics(
    main_thread: &NamClapMainThread,
    mode: &RestoreMode,
    payload: ParamCommitPayload,
) {
    // Single scoped borrow: no host call happens while it is held.
    {
        let mut mt_params = main_thread.params.borrow_mut();
        match mode {
            RestoreMode::Full => {
                *mt_params = payload.params;
            }
            RestoreMode::ForPreset => {
                mt_params.input_gain_db = payload.params.input_gain_db;
                mt_params.output_gain_db = payload.params.output_gain_db;
                mt_params.gate_threshold_db = payload.params.gate_threshold_db;
                mt_params.bypass = payload.params.bypass;
                mt_params.adaptive_compute = payload.params.adaptive_compute;
                mt_params.slim_override = payload.params.slim_override;
                // Oversample and activation_precision are part of the preset identity
                mt_params.oversample = payload.params.oversample;
                mt_params.activation_precision = payload.params.activation_precision;
            }
        }

        // Update persisted model identity on Full restores (including clear)
        // AND on Preset restores that actually replaced the loaded model. A
        // preset without a model preserves the existing model identity.
        let update_model_identity =
            matches!(mode, RestoreMode::Full) || payload.model_path_on_disk.is_some();
        if update_model_identity {
            mt_params.model_path = payload.model_path_on_disk;
            mt_params.model_basename = payload.model_basename;
            mt_params.model_hash = payload.model_hash;
            if let Some(search_path) = payload.model_search_path_to_add
                && !mt_params.model_search_paths.contains(&search_path)
            {
                mt_params.model_search_paths.push(search_path);
            }
        }

        if payload.publish_rt_atomics {
            use crate::clap::extensions::params::bypass_bool_to_u32;
            main_thread
                .shared
                .ui_to_rt
                .param_input_gain
                .store(mt_params.input_gain_db.to_bits(), Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_output_gain
                .store(mt_params.output_gain_db.to_bits(), Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_gate_thresh
                .store(mt_params.gate_threshold_db.to_bits(), Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_bypass
                .store(bypass_bool_to_u32(mt_params.bypass), Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_adaptive_compute
                .store(mt_params.adaptive_compute as u32, Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_slim_override
                .store(mt_params.slim_override as u32, Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_oversample
                .store(mt_params.oversample.to_f32() as u32, Ordering::Relaxed);
            main_thread
                .shared
                .ui_to_rt
                .param_activation
                .store(mt_params.activation_precision as u32, Ordering::Relaxed);
        }
    }
    if payload.publish_rt_atomics {
        main_thread
            .shared
            .store_calibration_config(payload.calibration);
        main_thread.shared.store_gate_mode(payload.gate_mode);
        main_thread.shared.store_cab_bypass(payload.cab_bypass);
    }
    *lock_cold(
        &main_thread.shared.cold.in_flight_calibration,
        "in_flight_calibration",
    ) = None;
    *lock_cold(
        &main_thread.shared.cold.in_flight_gate_mode,
        "in_flight_gate_mode",
    ) = None;
    *lock_cold(
        &main_thread.shared.cold.in_flight_cab_bypass,
        "in_flight_cab_bypass",
    ) = None;
}

/// Host callbacks run last, after every component is coherent, so a reentrant
/// `state.save` or parameter read from the host observes the committed package.
pub(super) fn notify_host_after_commit(main_thread: &NamClapMainThread) {
    if let Some(state_ext) = main_thread
        .host
        .get_extension::<clack_extensions::state::HostState>()
    {
        state_ext.mark_dirty(&main_thread.host);
    }
    if let Some(params_ext) = main_thread
        .host
        .get_extension::<clack_extensions::params::HostParams>()
    {
        params_ext.rescan(
            &main_thread.host,
            clack_extensions::params::ParamRescanFlags::VALUES
                | clack_extensions::params::ParamRescanFlags::TEXT,
        );
    }
}

/// Publishes UI/paths/hashes for a restore transaction once the audio thread has
/// applied it (ack phase), or immediately in a pre-activate local commit.
///
/// Runs under `&NamClapMainThread`; every `RefCell` borrow is scoped and never
/// held across a host call (`mark_dirty` / `rescan`).
pub(crate) fn publish_restore(publish: RestorePublish, main_thread: &NamClapMainThread) {
    let RestorePublish {
        mode_full,
        params,
        model,
        model_path_on_disk,
        model_basename,
        model_hash,
        model_search_path_to_add,
        ir_path_on_disk,
        ir_raw_samples,
        ir_raw_sample_rate,
        ir_hash,
        ir_level_policy,
        calibration,
        gate_mode,
        cab_bypass,
        cab_kind,
        cab_nam_raw_bytes,
        cab_ui_meta,
        generation,
        conditioning,
    } = publish;
    let mode = if mode_full {
        RestoreMode::Full
    } else {
        RestoreMode::ForPreset
    };

    // Stale ack guard: never let an older restore transaction clobber UI,
    // identity, or atomics after a newer transaction was staged or applied.
    let latest_gen = main_thread
        .shared
        .cold
        .latest_restore_generation
        .load(Ordering::Acquire);
    let last_applied = main_thread
        .shared
        .cold
        .last_applied_generation
        .load(Ordering::Acquire);
    if generation != 0 && (generation < latest_gen || generation < last_applied) {
        log::debug!(
            "NAM-Plug: ignoring stale restore publication (gen={generation}, \
             latest={latest_gen}, applied={last_applied})"
        );
        return;
    }
    let already_applied_on_rt = generation != 0 && last_applied == generation;

    // ── Model publication (only after the audio thread applied the package) ──
    if let Some(model) = model {
        *lock_cold(
            &main_thread.shared.cold.full_wavenet_model,
            "full_wavenet_model",
        ) = model.full_wavenet;
        *lock_cold(
            &main_thread.shared.cold.ui_model_metadata,
            "ui_model_metadata",
        ) = Some(model.metadata);
        *lock_cold(&main_thread.shared.cold.ui_model_info, "ui_model_info") = Some(model.info);
        main_thread
            .shared
            .cold
            .ui_model_memory_bytes
            .store(model.memory_bytes, Ordering::Relaxed);
        main_thread
            .shared
            .cold
            .model_sample_rate
            .store(model.model_rate, Ordering::Relaxed);
        main_thread
            .shared
            .cold
            .model_is_dual_mono
            .store(model.is_dual_mono, Ordering::Relaxed);
        main_thread
            .shared
            .cold
            .model_is_coupled
            .store(model.is_coupled, Ordering::Relaxed);
        *lock_cold(&main_thread.shared.cold.model_data, "model_data") = model.model_data;
        if let Some(ref basename) = model_basename {
            *lock_cold(&main_thread.shared.cold.ui_model_name, "ui_model_name") = basename.clone();
        }
        log::info!(
            "Model restored (ack): {:?}",
            model_path_on_disk.as_deref().unwrap_or(Path::new(""))
        );
    } else if mode_full {
        clear_cold_model_state(main_thread.shared);
    }

    // ── IR publication (only after the audio thread applied the package) ──
    store_ir_policy_atomics(main_thread.shared, ir_level_policy);
    if ir_path_on_disk.is_some() {
        publish_ir_metadata(
            main_thread,
            IrColdMetadata {
                path: ir_path_on_disk,
                hash: ir_hash,
                kind_u8: cab_kind.map_or(0, CabAssetKind::to_u8),
                is_wav: cab_kind == Some(CabAssetKind::WavIr),
                samples: ir_raw_samples,
                sample_rate: ir_raw_sample_rate,
                nam_raw: cab_nam_raw_bytes,
                ui_meta: cab_ui_meta,
            },
        );
    } else if mode_full {
        clear_cold_ir_state(main_thread);
    }

    // ── Params publication ──
    commit_params_and_rt_atomics(
        main_thread,
        &mode,
        ParamCommitPayload {
            params,
            model_path_on_disk,
            model_basename,
            model_hash,
            model_search_path_to_add,
            calibration,
            gate_mode,
            cab_bypass,
            publish_rt_atomics: !already_applied_on_rt,
        },
    );
    // The audio thread already stores these flags while applying this generation;
    // re-storing them here would overwrite a newer GUI/host change made in between.
    if !already_applied_on_rt {
        store_conditioning_atomics(&main_thread.shared.ui_to_rt, conditioning);
    }
    main_thread.shared.bump_generation();

    notify_host_after_commit(main_thread);
}
