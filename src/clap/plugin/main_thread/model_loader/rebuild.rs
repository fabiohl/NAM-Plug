// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::types::{CabNamRebuildOutcome, OversampleRebuildOutcome, SlimmableRebuildOutcome};
use crate::clap::plugin::GuiSharedState;
use crate::clap::plugin::shared::{ColdShared, SlimmableRebuild};
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor, SriBankPair};
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
use neural_amp_modeler_rs::models::slimmable::slice_wavenet_model;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use std::sync::atomic::Ordering;

/// Builds a WaveNet slimmable rebuild payload off-thread.
///
/// Mirrors the historical main-thread `handle_slimmable_rebuild` body exactly:
/// `slice` → `prewarm` → `set_max_buffer_size`, boxed end-to-end. Returns
/// [`SlimmableRebuildOutcome::Skipped`] for the degenerate cases the inline path
/// resolves by merely clearing the flag.
pub(crate) fn build_slimmable(
    shared: &GuiSharedState,
    request_id: u64,
    target_ch: u32,
    generation: u64,
    dual: bool,
) -> SlimmableRebuildOutcome {
    if target_ch < 4 {
        return SlimmableRebuildOutcome::Skipped(request_id);
    }
    let buffer_size = shared.cold.buffer_size.load(Ordering::Relaxed) as usize;
    let storage = shared
        .cold
        .full_wavenet_model
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(model) = storage.as_ref() else {
        return SlimmableRebuildOutcome::Skipped(request_id);
    };
    let StaticModel::WavenetDyn(w) = model.as_ref() else {
        return SlimmableRebuildOutcome::Skipped(request_id);
    };
    let applied_os = OversampleFactor::from_f32(
        shared
            .cold
            .applied_oversample_factor
            .load(Ordering::Relaxed) as f32,
    );
    let prepare_model = |mut slimmed: neural_amp_modeler_rs::models::wavenet::WaveNetModelDyn| {
        slimmed.prewarm();
        if buffer_size > 0 {
            let _ = slimmed.set_max_buffer_size(buffer_size);
        }
        StaticModel::WavenetDyn(Box::new(slimmed))
    };
    let build_sri_bank = |w: &neural_amp_modeler_rs::models::wavenet::WaveNetModelDyn,
                          factor: OversampleFactor|
     -> Result<neural_amp_modeler_rs::dsp::oversample::SriModelBank, ()> {
        let m = factor.multiplier().max(1);
        let mut phases = Vec::with_capacity(m);
        for _ in 0..m {
            let mut slimmed = slice_wavenet_model(w, target_ch as usize).map_err(|_| ())?;
            slimmed.prewarm();
            let _ = slimmed.set_max_buffer_size(MAX_RESAMP_BUF);
            phases.push(StaticModel::WavenetDyn(Box::new(slimmed)));
        }
        neural_amp_modeler_rs::dsp::oversample::SriModelBank::from_models(
            factor,
            MAX_RESAMP_BUF,
            phases,
        )
        .map_err(|_| ())
    };
    match slice_wavenet_model(w.as_ref(), target_ch as usize) {
        Ok(slimmed) => {
            // A dual-mono request needs an independent R slice; both are
            // allocated and prewarmed here, off-RT, so the install stays
            // allocation-free.
            let model_r = if dual {
                match slice_wavenet_model(w.as_ref(), target_ch as usize) {
                    Ok(right) => Some(Box::new(prepare_model(right))),
                    Err(_) => return SlimmableRebuildOutcome::Failed(request_id),
                }
            } else {
                None
            };
            // Only build polyphase banks when the applied oversampling factor
            // is active (Zero-Touch when `Off`).
            let (sri_l, sri_r) = if applied_os != OversampleFactor::Off {
                let bank_l = match build_sri_bank(w.as_ref(), applied_os) {
                    Ok(b) => Some(Box::new(b)),
                    Err(_) => return SlimmableRebuildOutcome::Failed(request_id),
                };
                let bank_r = if dual {
                    match build_sri_bank(w.as_ref(), applied_os) {
                        Ok(b) => Some(Box::new(b)),
                        Err(_) => return SlimmableRebuildOutcome::Failed(request_id),
                    }
                } else {
                    None
                };
                (bank_l, bank_r)
            } else {
                (None, None)
            };
            SlimmableRebuildOutcome::Ready(
                request_id,
                Box::new(SlimmableRebuild {
                    request_id,
                    generation,
                    model: Some(Box::new(prepare_model(slimmed))),
                    model_r,
                    sri_l,
                    sri_r,
                }),
            )
        }
        Err(_) => SlimmableRebuildOutcome::Failed(request_id),
    }
}

/// Builds the two oversampling engines off-thread, together with the polyphase
/// banks (SRI) for the same factor.
///
/// The banks are built from the retained parsed model data, so
/// the factor change never re-reads the model file from disk.
///
/// The effective factor is resolved *before* the half-band engines are built
/// a coupled topology (D1), a `Linear` model or an OOM (D4)
/// degrades the factor to `Off`, so the engines carry no rate-shift and the
/// declared oversampling latency is `0 spl`. The engines are never built for
/// a factor that will not be in effect.
pub(super) fn build_oversample(
    shared: &GuiSharedState,
    factor_val: u32,
    generation: u64,
) -> OversampleRebuildOutcome {
    let requested = OversampleFactor::from_f32(factor_val as f32);
    let resolution = resolve_rebuild_factor(&shared.cold, requested);
    let factor = resolution.factor;
    let engines = match (
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
    ) {
        (Ok(l), Ok(r)) => (l, r),
        _ => return OversampleRebuildOutcome::Failed,
    };

    let sri = match resolution.build {
        Some(build) => Some(Box::new(Some(SriBankPair {
            generation,
            l: build.l,
            r: build.r,
        }))),
        None => None,
    };
    OversampleRebuildOutcome::Ready(Box::new(engines.0), Box::new(engines.1), sri)
}

/// The resolution of the effective oversampling factor for a runtime rebuild.
struct RebuildFactorResolution {
    /// The factor the engines are built for.
    factor: OversampleFactor,
    /// The built banks, when the requested factor could be honored.
    build: Option<crate::clap::processor::activate::sri::SriBankBuild>,
}

/// Resolves the effective oversampling factor for a runtime rebuild.
///
/// Mirrors the activation-side resolution (`activate::sri::resolve_effective_factor`)
/// so both paths agree on the factor that ends up in effect — and therefore on
/// the declared latency:
///
/// * Coupled topology (D1), a `Linear` model or an OOM (D4) — the factor
///   degrades to `Off`: no rate-shift, no half-band filter in the hot-path
///   and `0 spl` of oversampling latency.
/// * Missing retained data — the factor is preserved and the legacy half-band
///   engines carry the oversampling, because the degradation is not caused by
///   the model itself.
fn resolve_rebuild_factor(
    cold: &ColdShared,
    requested: OversampleFactor,
) -> RebuildFactorResolution {
    if requested == OversampleFactor::Off {
        return RebuildFactorResolution {
            factor: OversampleFactor::Off,
            build: None,
        };
    }
    let model_data = cold
        .model_data
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(model_data) = model_data else {
        if cold.model_is_coupled.load(Ordering::Relaxed) {
            log::warn!(
                "NAM-Plug: oversampling factor {} requested for a coupled model with no retained \
                 data; degrading to Off",
                requested.to_f32()
            );
            return RebuildFactorResolution {
                factor: OversampleFactor::Off,
                build: None,
            };
        }
        let has_loaded_model =
            crate::clap::plugin::lock::lock_cold(&cold.ui_model_info, "ui_model_info").is_some();
        if has_loaded_model {
            log::warn!(
                "NAM-Plug: SRI oversampling bank skipped — no retained model data; \
                 falling back to the half-band oversampler"
            );
        } else {
            log::debug!(
                "NAM-Plug: SRI oversampling bank deferred — no model loaded; \
                 keeping requested factor {}",
                requested.to_f32()
            );
        }
        return RebuildFactorResolution {
            factor: requested,
            build: None,
        };
    };
    // A `Linear` model is an identity under oversampling: the factor degrades
    // to `Off` before any bank is built, so no half-band filter can end up in
    // the hot-path.
    if crate::clap::processor::activate::sri::is_linear_model(Some(model_data.as_ref())) {
        log::warn!(
            "NAM-Plug: oversampling factor {} requested but the model is Linear \
             (oversampling is an identity); degrading to Off (0 spl)",
            requested.to_f32()
        );
        return RebuildFactorResolution {
            factor: OversampleFactor::Off,
            build: None,
        };
    }
    // True Dual-Mono: the right-channel bank is only built when the loaded
    // model pair actually has two independent channels.
    let is_dual_mono = cold.model_is_dual_mono.load(Ordering::Relaxed);
    let resolution = crate::clap::processor::activate::sri::resolve_effective_factor(
        Some(model_data.as_ref()),
        requested,
        MAX_RESAMP_BUF,
        is_dual_mono,
    );
    if let Some(skip) = resolution.degraded {
        log::warn!(
            "NAM-Plug: SRI oversampling bank skipped ({}); the applied factor degrades to Off \
             (zero rate-shift, 0 spl of oversampling latency)",
            skip.reason()
        );
    } else if let Some(build) = resolution.build.as_ref() {
        log::info!(
            "NAM-Plug: SRI oversampling bank built (factor {}, footprint {} bytes)",
            requested.to_f32(),
            crate::clap::processor::activate::sri::sri_memory_bytes(build),
        );
    }
    RebuildFactorResolution {
        factor: resolution.factor,
        build: resolution.build,
    }
}

/// Inline-fallback variant of the runtime rebuild, used when the loader worker
/// is unavailable and the main thread has to build the envelope itself.
///
/// It resolves the effective factor exactly like the worker path:
/// a coupled topology (D1), a `Linear` model or an OOM (D4) degrades the
/// factor to `Off`, so the engines carry no rate-shift and the declared
/// oversampling latency is `0 spl`.
pub(crate) fn build_oversample_inline(
    cold: &ColdShared,
    requested: OversampleFactor,
    generation: u64,
) -> OversampleRebuildOutcome {
    let resolution = resolve_rebuild_factor(cold, requested);
    let factor = resolution.factor;
    let sri = match resolution.build {
        Some(build) => Some(Box::new(Some(SriBankPair {
            generation,
            l: build.l,
            r: build.r,
        }))),
        None => None,
    };
    match (
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
        OversampleEngine::new(factor, MAX_RESAMP_BUF),
    ) {
        (Ok(l), Ok(r)) => OversampleRebuildOutcome::Ready(Box::new(l), Box::new(r), sri),
        _ => OversampleRebuildOutcome::Failed,
    }
}

/// Builds a freshly prewarmed neural cabinet slot off-thread for `generation`.
pub(crate) fn build_cab_nam_rebuild(
    shared: &GuiSharedState,
    generation: u64,
) -> CabNamRebuildOutcome {
    let raw_rate = shared.cold.sample_rate.load(Ordering::Relaxed);
    let host_rate = if raw_rate == 0 { 48_000 } else { raw_rate };
    let max_block = shared.cold.buffer_size.load(Ordering::Relaxed) as usize;
    let partition_size = if max_block == 0 { 512 } else { max_block };
    match crate::clap::extensions::cabinet::build_cab_nam_from_cold(
        &shared.cold,
        partition_size,
        host_rate,
    ) {
        Ok(Some(slot)) => CabNamRebuildOutcome::Ready(generation, slot),
        Ok(None) => CabNamRebuildOutcome::Skipped(generation),
        Err(err) => CabNamRebuildOutcome::Failed(format!("{err:?}")),
    }
}
