// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Cache-line-isolated shared state blocks (`RtToUi`, `UiToRt`, `ColdShared`).

mod cold;
mod slimmable;
mod state;
mod telemetry;

pub use state::ColdShared;
pub use telemetry::{RtToUi, UiToRt};

/// Render mode constants for `ColdShared::render_mode`.
/// Render mode: realtime (normal processing).
pub const RENDER_MODE_REALTIME: u32 = 0;
/// Render mode: offline (export/bounce, max quality, no soft-degrade).
pub const RENDER_MODE_OFFLINE: u32 = 1;

/// Port configuration constant: Mono (1 input port [1 channel], 1 output port [1 channel]).
pub const CONFIG_ID_MONO: u32 = 0;
/// Port configuration constant: Stereo / Dual-Mono (1 input port [2 channels], 1 output port [2 channels]).
pub const CONFIG_ID_STEREO: u32 = 1;

// ---------------------------------------------------------------------------
// UI Alert bits
// ---------------------------------------------------------------------------

/// Audio processor is poisoned due to a fatal panic in the RT callback.
pub const UI_ALERT_POISONED: u32 = 1 << 0;
/// Audio host provided a buffer violating the FFI contract (e.g. oversize block).
pub const UI_ALERT_HOST_CONTRACT: u32 = 1 << 1;
/// Polyphase sinc resampler rebuild failed.
pub const UI_ALERT_RESAMPLER_FAILED: u32 = 1 << 2;
/// CabSim sub-block violated adapter contract.
pub const UI_ALERT_CABSIM_CONTRACT: u32 = 1 << 3;
/// Soft-degrade: minimal quality mode engaged under CPU pressure.
pub const UI_ALERT_DEGRADE_MINIMAL: u32 = 1 << 4;
/// Soft-degrade: reduced quality mode engaged under CPU pressure.
pub const UI_ALERT_DEGRADE_REDUCED: u32 = 1 << 5;
/// Non-finite input samples (NaN/Inf) detected; muted and reconverging (3s hold).
pub const UI_ALERT_NON_FINITE_INPUT: u32 = 1 << 6;
