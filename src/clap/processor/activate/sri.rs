// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Construction of the polyphase oversampling banks (`SriModelBank`).
//!
//! The banks are built off-RT (during `activate()` or in the loader worker)
//! and handed to the audio thread, which never allocates a bank itself.
//!
//! # Scope (D1)
//!
//! `SriModelBank` holds `M` independent native model instances (one per
//! polyphase class). It covers mono `(1,1)` models, True Dual-Mono
//! (`1×1 + 1×1`) pairs, and coupled mono-to-stereo `(1,2)` models (with two
//! independent half-band decimators inside the bank). Multi-input coupled
//! topologies — `(2,1)` and `(2,2)` — fall back to `Off` (bypass of the
//! oversampling without rate-shift), with an explicit warning and telemetry.
//!
//! The fallback is *fail-safe*: the plugin keeps running, but the applied
//! oversampling factor is the one the bank actually applied, so the UI never
//! advertises a factor that was not in effect.
//!
//! # Zero-Touch
//!
//! `OversampleFactor::Off` never builds a bank: the whole path is skipped, so
//! the plugin keeps exactly the same allocation footprint it had before SRI
//! was adopted.

use neural_amp_modeler_rs::dsp::oversample::{OversampleFactor, SriModelBank};
use neural_amp_modeler_rs::loader::nam_json::NamModelData;

/// The outcome of an off-RT oversampling-bank build.
///
/// The banks are always present in a successful build: the left bank is
/// mandatory and the right bank is present only for a True Dual-Mono pair.
pub(crate) struct SriBankBuild {
    /// Left-channel bank.
    pub(crate) l: Box<SriModelBank>,
    /// Right-channel bank (`None` for mono models).
    pub(crate) r: Option<Box<SriModelBank>>,
}

/// Why a bank could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SriBuildSkip {
    /// The requested factor is `Off` — the Zero-Touch path.
    FactorOff,
    /// The model is a multi-input coupled topology (`(2,1)`, `(2,2)`) that the
    /// bank cannot represent. The applied factor degrades to `Off` (bypass
    /// without rate-shift).
    CoupledTopology,
    /// The model is `Linear`: oversampling a linear system is an identity
    /// operation, so the bank degenerates to `Off` inside the engine
    /// (intelligent bypass). The applied factor degrades to `Off`, so no
    /// half-band filter runs in the hot-path and the latency is `0 spl`.
    LinearBypass,
    /// The retained parsed model data is unavailable (the model was loaded
    /// before the retention feature, or it was dropped).
    NoModelData,
    /// The allocation failed (D4). The caller keeps the previous state.
    OutOfMemory,
}

impl SriBuildSkip {
    /// A short, stable reason code for the diagnostic message.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            SriBuildSkip::FactorOff => "oversampling factor is Off",
            SriBuildSkip::CoupledTopology => {
                "model has an unsupported multi-input coupled topology"
            }
            SriBuildSkip::LinearBypass => "model is Linear (oversampling is an identity)",
            SriBuildSkip::NoModelData => "no retained model data",
            SriBuildSkip::OutOfMemory => "allocation failed",
        }
    }

    /// `true` when the skip must degrade the *applied* factor to `Off`.
    ///
    /// The model-driven degradations (coupled topology, `Linear` model, OOM)
    /// must degrade the factor to `Off`: the requested rate-shift cannot be
    /// honored, so the host must run without any oversampling instead of
    /// silently rate-shifting a model that was not trained for it (D1 /
    /// `Linear` / D4).
    ///
    /// The Zero-Touch path ([`SriBuildSkip::FactorOff`]) is not a degradation —
    /// the factor already *is* `Off` — and missing retained data is not a
    /// model-driven degradation either, so both preserve the factor.
    pub(crate) fn degrades_to_off(self) -> bool {
        matches!(
            self,
            SriBuildSkip::CoupledTopology | SriBuildSkip::LinearBypass | SriBuildSkip::OutOfMemory
        )
    }
}

/// Result of an off-RT bank build: either a pair of banks or the reason the
/// build was skipped.
pub(crate) type SriBuildOutcome = Result<SriBankBuild, SriBuildSkip>;

/// Builds the polyphase banks for `factor` from the retained model data.
///
/// `model_data` is the parsed root data kept alive by the main thread. When it
/// is absent, or when the factor is `Off`, no bank is built (Zero-Touch) and
/// the caller keeps the legacy half-band path.
///
/// `is_dual_mono` selects whether a right-channel bank is built. It must only
/// be `true` for a True Dual-Mono pair (two independent mono models).
///
/// # Errors
///
/// Returns [`SriBuildSkip::OutOfMemory`] when the bank allocation fails. The
/// caller must then roll back to the previous state (D4) — never install a
/// half-built bank.
pub(crate) fn build_sri_banks(
    model_data: Option<&NamModelData>,
    factor: OversampleFactor,
    max_block: usize,
    is_dual_mono: bool,
) -> SriBuildOutcome {
    if factor == OversampleFactor::Off {
        return Err(SriBuildSkip::FactorOff);
    }
    let Some(data) = model_data else {
        return Err(SriBuildSkip::NoModelData);
    };

    let bank_l = SriModelBank::from_config(data, factor, max_block)
        .map_err(|_| SriBuildSkip::OutOfMemory)?;
    // The bank supports mono `(1, 1)` and coupled mono-to-stereo `(1, 2)`
    // models. Topologies with multiple inputs (`(2, 1)`, `(2, 2)`) mix channels
    // before the model runs and fall back to `Off` (bypass without rate-shift).
    if !bank_l.is_sri_supported() {
        return Err(SriBuildSkip::CoupledTopology);
    }
    // A `Linear` model degenerates to `Off` inside the bank itself (the
    // intelligent bypass): oversampling a linear system is an identity
    // operation. The skip is reported as `LinearBypass` (not `FactorOff`) so
    // the caller can tell a *degradation* apart from the Zero-Touch path and
    // degrade the applied factor to `Off` — no half-band filter may run in
    // the hot-path, and the reported latency must be `0 spl`.
    if bank_l.is_bypass() {
        return Err(SriBuildSkip::LinearBypass);
    }

    let bank_r = if is_dual_mono && !bank_l.is_coupled_1x2() {
        Some(
            SriModelBank::from_config(data, factor, max_block)
                .map_err(|_| SriBuildSkip::OutOfMemory)?,
        )
    } else {
        None
    };

    Ok(SriBankBuild {
        l: Box::new(bank_l),
        r: bank_r.map(Box::new),
    })
}

/// Total heap footprint of a built pair, in bytes.
///
/// Reported in the OOM diagnostic so the operator can size the host's memory
/// budget (D4).
pub(crate) fn sri_memory_bytes(build: &SriBankBuild) -> usize {
    build.l.memory_bytes() + build.r.as_ref().map_or(0, |b| b.memory_bytes())
}

/// `true` when the retained model data describes a `Linear` architecture.
///
/// Oversampling a linear system is an identity operation, so the polyphase
/// bank degenerates to `Off` on its own (the engine's intelligent bypass).
/// Detecting it from the retained data lets the caller degrade the applied
/// factor *before* any bank is built, so the previous session's banks are
/// dropped and no half-band filter can end up in the hot-path.
pub(crate) fn is_linear_model(model_data: Option<&NamModelData>) -> bool {
    model_data.is_some_and(|data| data.architecture == "Linear")
}

/// The outcome of resolving the effective oversampling factor for a session.
pub(crate) struct SriFactorResolution {
    /// The factor that will actually be in effect.
    pub(crate) factor: OversampleFactor,
    /// The built banks, when the requested factor could be honored.
    pub(crate) build: Option<SriBankBuild>,
    /// Why the requested factor was degraded, when it was.
    pub(crate) degraded: Option<SriBuildSkip>,
}

/// Resolves the effective oversampling factor for a session.
///
/// This is the single decision point shared by the activation path and the
/// runtime rebuild path, so the two can never disagree about which factor is
/// in effect (and therefore about the declared latency).
///
/// The rules are:
///
/// * `Off` — Zero-Touch. Nothing is built and the legacy half-band engines
///   stay bypassed.
/// * A coupled topology (D1), a `Linear` model (intelligent bypass) or an
///   allocation failure (D4) — the applied factor degrades to `Off`: no
///   rate-shift, no half-band filter in the hot-path and `0 spl` of
///   oversampling latency. The host keeps running with the model in its
///   native rate, which is the only rate the model was trained for.
/// * The retained data is missing — the factor is preserved and the legacy
///   half-band engines carry the oversampling, because the degradation is not
///   caused by the model itself.
///
/// A degraded session never reaches the legacy half-band path: that path
/// rate-shifts a model that was *not* trained for the shifted rate, which is
/// exactly the tonal shift of rate-shifted nonlinear models.
pub(crate) fn resolve_effective_factor(
    model_data: Option<&NamModelData>,
    requested: OversampleFactor,
    max_block: usize,
    is_dual_mono: bool,
) -> SriFactorResolution {
    if requested == OversampleFactor::Off {
        return SriFactorResolution {
            factor: OversampleFactor::Off,
            build: None,
            degraded: None,
        };
    }
    match build_sri_banks(model_data, requested, max_block, is_dual_mono) {
        Ok(build) => SriFactorResolution {
            factor: requested,
            build: Some(build),
            degraded: None,
        },
        Err(skip) => {
            if skip.degrades_to_off() {
                SriFactorResolution {
                    factor: OversampleFactor::Off,
                    build: None,
                    degraded: Some(skip),
                }
            } else {
                // The model itself is fine — only the retained data is
                // missing. The legacy half-band engines carry the
                // oversampling so the requested factor is still honored.
                SriFactorResolution {
                    factor: requested,
                    build: None,
                    degraded: None,
                }
            }
        }
    }
}

/// Builds the [`SriSwapPayload`] bundled with a model load, clear, or restore.
///
/// Mirrors [`resolve_effective_factor`] so hot-swaps, restarts, and state
/// restores agree on the effective oversampling factor and latency:
///
/// * No model (`has_model == false`) or `OversampleFactor::Off` — Zero-Touch:
///   returns `banks: None, applied_factor: Off` (`0 spl`).
/// * Multi-input coupled topology (`(2,1)`/`(2,2)` with `is_coupled == true`
///   and unsupported by `SriModelBank`), `Linear` model, or OOM — degrades to
///   `banks: None, applied_factor: Off` (`0 spl`).
/// * Coupled mono-to-stereo `(1,2)` model with retained `model_data` — builds a
///   single polyphase bank (`r: None`) with `applied_factor: requested`.
/// * Missing retained `model_data` with a valid non-coupled model — preserves
///   `applied_factor: requested` with `banks: None` so the legacy half-band
///   engines carry the oversampling.
/// * Valid mono or True Dual-Mono model with `requested != Off` — builds the
///   polyphase bank pair off-RT and returns `banks: Some(build), applied_factor: requested`.
pub(crate) fn build_sri_swap_payload(
    model_data: Option<&NamModelData>,
    requested: OversampleFactor,
    max_block: usize,
    is_dual_mono: bool,
    is_coupled: bool,
    has_model: bool,
) -> crate::clap::plugin::shared::SriSwapPayload {
    use crate::clap::plugin::shared::SriSwapPayload;

    if !has_model || requested == OversampleFactor::Off {
        return SriSwapPayload::off();
    }
    if is_coupled && model_data.is_none() {
        log::warn!(
            "NAM-Plug: oversampling factor {} requested but the model has a coupled \
             topology with no retained data; degrading to Off",
            requested.to_f32()
        );
        return SriSwapPayload::off();
    }
    if is_linear_model(model_data) {
        log::warn!(
            "NAM-Plug: oversampling factor {} requested but the model is Linear \
             (oversampling is an identity); degrading to Off (0 spl)",
            requested.to_f32()
        );
        return SriSwapPayload::off();
    }
    let resolution = resolve_effective_factor(model_data, requested, max_block, is_dual_mono);
    if let Some(skip) = resolution.degraded {
        log::warn!(
            "NAM-Plug: SRI oversampling bank skipped ({}); the applied factor degrades to Off \
             (zero rate-shift, 0 spl of oversampling latency)",
            skip.reason()
        );
    }
    SriSwapPayload {
        banks: resolution.build,
        applied_factor: resolution.factor,
    }
}
