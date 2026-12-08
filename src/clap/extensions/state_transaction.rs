// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Centralised transactional pipeline for state and state-context restoration.
//!
//! Implements a 3-phase pipeline (Prepare → Validate → Commit) that guarantees:
//! - Any asset validation failure returns an error **without altering active DSP state**
//! - Successful restores publish all resources atomically
//!
//! # Phases
//! 1. **Prepare** — deserialise the state blob into `ProcessingParams`
//! 2. **Validate** — off-RT validation: check paths, load/build model, IR, resamplers (`validate.rs`)
//! 3. **Commit** — publish params + payloads via atomics and SPSC (only after full validation) (`commit.rs`)

pub(crate) mod commit;
pub(crate) mod validate;

pub(crate) use commit::publish_restore;
#[cfg(any(test, feature = "testing"))]
pub(crate) use validate::compute_file_hash;
pub(crate) use validate::{
    compute_bytes_hash, is_valid_sha256_hex, read_ir_file_bytes, read_model_file_bytes,
    validate_amp_model_pair_geometry,
};

#[cfg(test)]
pub(crate) use commit::*;
#[cfg(test)]
pub(crate) use validate::*;

use crate::clap::plugin::NamClapMainThread;
use crate::clap::plugin::debug_assert_main_thread;
use crate::clap::plugin::errors::{self};
use clack_plugin::prelude::*;
use std::sync::atomic::Ordering;

/// Restore mode: `Full` for project/duplicate, `ForPreset` for preset bank loads.
pub(crate) enum RestoreMode {
    Full,
    ForPreset,
}

/// Entry-point for the 3-phase transactional state restore.
pub(crate) fn restore_state_transactional(
    buffer: &[u8],
    main_thread: &NamClapMainThread,
    mode: RestoreMode,
) -> Result<(), PluginError> {
    debug_assert_main_thread(&main_thread.host);

    if buffer.is_empty() {
        log::debug!("Empty state buffer, returning error");
        return Err(PluginError::Message(errors::state_txn::EMPTY_BUFFER));
    }

    // ══════ Phase 1: PREPARE — deserialise ══════
    let (
        loaded_params,
        ir_level_policy,
        calibration,
        gate_mode,
        cab_bypass,
        _cab_kind,
        conditioning,
    ) = super::state::load_state_with_full_metadata(buffer)?;

    let host_rate = {
        let rate = main_thread.shared.cold.sample_rate.load(Ordering::Relaxed);
        if rate == 0 { 48000 } else { rate }
    };
    let buffer_size = main_thread.shared.cold.buffer_size.load(Ordering::Relaxed);

    // ══════ Phase 2: VALIDATE — build resources off-RT ══════
    let validated = match validate::validate_and_build_with_cab(
        &loaded_params,
        ir_level_policy,
        calibration,
        gate_mode,
        cab_bypass,
        host_rate,
        buffer_size,
        &main_thread.sys,
        &mode,
    ) {
        Ok(v) => v,
        Err(err) => {
            if loaded_params.model_path.is_some() || loaded_params.model_basename.is_some() {
                main_thread
                    .shared
                    .cold
                    .rt_status
                    .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED);
            }
            return Err(err);
        }
    };

    // ══════ Phase 3: COMMIT — publish atomically ══════
    commit::commit(validated, main_thread, &mode)?;

    // Conditioning flags carry no resources, so they are published together with
    // the successfully committed transaction (never on a failed validation).
    main_thread
        .shared
        .ui_to_rt
        .param_dc_blocker
        .store(u32::from(conditioning.dc_blocker), Ordering::Relaxed);
    main_thread
        .shared
        .ui_to_rt
        .param_gate_active
        .store(u32::from(conditioning.gate_active), Ordering::Relaxed);
    main_thread.shared.ui_to_rt.param_output_limit.store(
        crate::clap::extensions::params::output_limit_to_u8(conditioning.output_limit),
        Ordering::Relaxed,
    );
    main_thread
        .shared
        .ui_to_rt
        .param_ir_level_policy
        .store(ir_level_policy.to_u8(), Ordering::Relaxed);

    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
#[path = "state_transaction_test.rs"]
mod tests;
