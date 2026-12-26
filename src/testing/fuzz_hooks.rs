// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Thin `testing`-only wrappers exposing internal parsers and decoders to the
//! out-of-band fuzzing targets without widening the production API surface.

use crate::clap::extensions::cabinet::{CabAssetKind, build_cab_nam_from_bytes};
use crate::clap::extensions::state::load_state_with_full_metadata;
use crate::clap::processor::activate::PendingRestartOs;
use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
use std::path::Path;
use std::sync::LazyLock;

static SYS: LazyLock<SystemSnapshot> = LazyLock::new(SystemSnapshot::capture);

/// Parses and validates a raw CLAP state stream (`v0`–`v4`) via
/// `load_state_with_full_metadata`, verifying that restored gain/threshold
/// parameters remain finite after migration.
pub fn parse_clap_state_bytes(buffer: &[u8]) -> Result<(), String> {
    let (params, _ir_policy, _calibration, _gate_mode, _cab_bypass, _cab_kind, _conditioning) =
        load_state_with_full_metadata(buffer).map_err(|e| format!("{e:?}"))?;
    assert!(
        params.input_gain_db.is_finite(),
        "restored input_gain_db must be finite"
    );
    assert!(
        params.output_gain_db.is_finite(),
        "restored output_gain_db must be finite"
    );
    assert!(
        params.gate_threshold_db.is_finite(),
        "restored gate_threshold_db must be finite"
    );
    Ok(())
}

/// Parses, validates, prewarms, and constructs a neural cabinet slot from raw
/// `.nam` or `.namb` bytes off-RT via `build_cab_nam_from_bytes`.
pub fn build_cab_nam_slot_from_bytes(
    bytes: &[u8],
    is_namb: bool,
    dual_mono: bool,
    host_rate: u32,
    max_block: usize,
) -> Result<u32, String> {
    let (kind, path) = if is_namb {
        (CabAssetKind::NambModel, Path::new("fuzz_cab.namb"))
    } else {
        (CabAssetKind::NamModel, Path::new("fuzz_cab.nam"))
    };
    let (_slot, meta) =
        build_cab_nam_from_bytes(bytes, kind, path, host_rate, max_block, dual_mono, &SYS)
            .map_err(|e| e.to_string())?;
    Ok(meta.sample_rate)
}

/// Decodes a raw `PendingRestartOs` atomic tag when it lies in the valid
/// encoded domain (`0..=3`), verifying the `decode -> encode` round-trip.
/// Out-of-range values return `None` without tripping the internal debug
/// assertion reserved for detecting corrupted atomic writes.
pub fn decode_pending_restart_os_raw(raw: u32) -> Option<u32> {
    if raw > 3 {
        return None;
    }
    let decoded = PendingRestartOs::decode(raw);
    let reencoded = decoded.encode();
    assert_eq!(
        reencoded, raw,
        "PendingRestartOs round-trip mismatch for raw={raw}"
    );
    Some(reencoded)
}
