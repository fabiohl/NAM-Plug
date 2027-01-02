// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Off-RT activation helpers.

use super::*;
use neural_amp_modeler_rs::models::NamModel;

/// Standardized pre-allocation error constructor for intermediate audio scratch buffers.
pub(super) fn buffer_prealloc_error(stage: &str, error: impl std::fmt::Debug) -> PluginError {
    static_plugin_error(
        errors::activation::BUFFER_PREALLOC_FAILED,
        format_args!("Failed to allocate intermediate {stage} buffers: {error:?}"),
    )
}

/// Rollback guard that restores staged restore and staged swap items back to
/// `NamClapMainThread` if `activate()` fails or early-returns with an error.
pub(super) struct StagedItemsRollbackGuard<'m, 'a> {
    pub(super) main_thread: &'m NamClapMainThread<'a>,
    pub(super) staged_restore: Option<StagedRestore>,
    pub(super) staged_swap: Option<StagedSwap>,
    pub(super) disarmed: bool,
}

impl Drop for StagedItemsRollbackGuard<'_, '_> {
    fn drop(&mut self) {
        if !self.disarmed {
            if let Some(r) = self.staged_restore.take() {
                *self.main_thread.staged_restore.borrow_mut() = Some(r);
            }
            if let Some(s) = self.staged_swap.take() {
                *self.main_thread.staged_swap.borrow_mut() = Some(s);
            }
        }
    }
}

/// Snapshot of cold/telemetry metadata restored on drop if `activate()` fails
/// after publishing the new host-visible configuration.
pub(super) struct MetadataRollbackGuard<'s> {
    pub(super) shared: &'s NamClapShared,
    stream_latency: u32,
    os_latency: u32,
    applied_os: u32,
    cab_latency: u32,
    cab_tail: u32,
    current_latency: u32,
    sample_rate: u32,
    buffer_size: u32,
    pub(super) disarmed: bool,
}

impl<'s> MetadataRollbackGuard<'s> {
    pub(super) fn snapshot(shared: &'s NamClapShared) -> Self {
        Self {
            shared,
            stream_latency: shared.cold.current_stream_latency.load(Ordering::Relaxed),
            os_latency: shared.cold.current_os_latency.load(Ordering::Relaxed),
            applied_os: shared
                .cold
                .applied_oversample_factor
                .load(Ordering::Relaxed),
            cab_latency: shared.cold.current_cabsim_latency.load(Ordering::Relaxed),
            cab_tail: shared.rt_to_ui.cabsim_tail_samples.load(Ordering::Relaxed),
            current_latency: shared.rt_to_ui.current_latency.load(Ordering::Relaxed),
            sample_rate: shared.cold.sample_rate.load(Ordering::Relaxed),
            buffer_size: shared.cold.buffer_size.load(Ordering::Relaxed),
            disarmed: false,
        }
    }
}

impl Drop for MetadataRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            self.shared
                .cold
                .current_stream_latency
                .store(self.stream_latency, Ordering::Relaxed);
            self.shared
                .cold
                .current_os_latency
                .store(self.os_latency, Ordering::Relaxed);
            self.shared
                .cold
                .applied_oversample_factor
                .store(self.applied_os, Ordering::Relaxed);
            self.shared
                .cold
                .current_cabsim_latency
                .store(self.cab_latency, Ordering::Relaxed);
            self.shared
                .rt_to_ui
                .cabsim_tail_samples
                .store(self.cab_tail, Ordering::Relaxed);
            self.shared
                .rt_to_ui
                .current_latency
                .store(self.current_latency, Ordering::Relaxed);
            self.shared
                .cold
                .sample_rate
                .store(self.sample_rate, Ordering::Relaxed);
            self.shared
                .cold
                .buffer_size
                .store(self.buffer_size, Ordering::Relaxed);
        }
    }
}

/// Constructs a new CabSimPair adapter directly from raw IR samples or fallback storage.
pub(super) fn build_cab_sim_from_raw_samples(
    shared: &NamClapShared,
    override_samples: Option<(&[f32], u32)>,
    partition_size: usize,
    host_rate: u32,
) -> Result<Option<Box<CabSimPair>>, PluginError> {
    use crate::clap::extensions::ir_level_policy::{
        IrLevelPolicy, apply_ir_level_policy, resample_ir_unit_dc,
    };
    use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimPair;

    if partition_size == 0 {
        return Ok(None);
    }

    // Step 1: Acquire raw IR samples from caller override or ColdShared fallback storage.
    let (samples_cow, stored_rate) = match override_samples {
        Some((samples, rate)) => (std::borrow::Cow::Borrowed(samples), rate),
        None => {
            let raw_guard = shared.cold.ir_raw_samples.lock().map_err(|e| {
                static_plugin_error(
                    errors::dsp_resources::CABSIM_STORAGE_LOCK_POISONED,
                    format_args!("{e}"),
                )
            })?;
            let Some(ref samples) = *raw_guard else {
                return Ok(None);
            };
            (
                std::borrow::Cow::Owned(samples.clone()),
                shared.cold.ir_raw_sample_rate.load(Ordering::Relaxed),
            )
        }
    };

    if samples_cow.is_empty() {
        return Ok(None);
    }

    // Step 2: High-fidelity sample rate conversion if stored IR sample rate differs from the host DAW rate.
    let mut resolved_samples: Vec<f32> = if stored_rate > 0 && stored_rate != host_rate {
        resample_ir_unit_dc(&samples_cow, stored_rate, host_rate).map_err(|e| {
            static_plugin_error(
                errors::dsp_resources::CABSIM_IR_RESAMPLE_FAILED,
                format_args!("{stored_rate} Hz → {host_rate} Hz: {e}"),
            )
        })?
    } else {
        samples_cow.into_owned()
    };

    // Step 2b: Apply active IR level policy non-destructively to the convolution kernel.
    let policy = IrLevelPolicy::from_u8(shared.cold.ir_level_policy.load(Ordering::Relaxed));
    let _ = apply_ir_level_policy(&mut resolved_samples, policy, host_rate);

    // Step 3: Instantiate Uniform-Partitioned Overlap-Save (UPOLS) frequency-domain convolution engines for L/R channels.
    let pair = CabSimPair::from_samples(&resolved_samples, None, host_rate, partition_size)
        .map_err(|e| {
            static_plugin_error(
                errors::dsp_resources::CABSIM_BUILD_FAILED,
                format_args!("CabSimPair::from_samples failed: {e:?}"),
            )
        })?;

    Ok(Some(pair))
}

pub(super) fn build_cab_slot_from_cold_storage(
    shared: &NamClapShared,
    override_wav: Option<(&[f32], u32)>,
    override_nam: Option<(CabAssetKind, &[u8])>,
    partition_size: usize,
    host_rate: u32,
) -> Result<Option<CabSlotDsp>, PluginError> {
    if let Some(slot) = build_cab_nam_from_shared(shared, override_nam, partition_size, host_rate)?
    {
        return Ok(Some(slot));
    }
    Ok(
        build_cab_sim_from_raw_samples(shared, override_wav, partition_size, host_rate)?
            .map(CabSlotDsp::WavIr),
    )
}

pub(super) fn adapt_staged_model_for_host_config(
    m: &mut crate::clap::plugin::shared::LoadModelPayload,
    host_rate: u32,
    host_buffer: u32,
    kind_label: &str,
) -> Result<(), PluginError> {
    if m.new_stream.host_rate() == host_rate && m.new_stream.max_block() == host_buffer as usize {
        return Ok(());
    }
    log::info!(
        "NAM-Plug: adapting {kind_label} for new audio config \
         (staged: {} Hz/{} frames -> host: {} Hz/{} frames)",
        m.new_stream.host_rate(),
        m.new_stream.max_block(),
        host_rate,
        host_buffer
    );
    let model_rate = m.new_stream.model_rate();
    let new_res = NamResampler::new(host_rate, model_rate).map_err(|e| {
        static_plugin_error(
            errors::dsp_resources::RESAMPLER_BUILD_FAILED,
            format_args!("{e:?}"),
        )
    })?;
    let new_stream =
        crate::clap::plugin::build_stream_adapter(host_rate, model_rate, host_buffer as usize)
            .map_err(|e| {
                static_plugin_error(
                    errors::dsp_resources::STREAM_BUILD_FAILED,
                    format_args!("{e:?}"),
                )
            })?;
    let max_amp_frames =
        crate::clap::extensions::state_transaction::validate::compute_amp_model_max_buffer_size(
            host_buffer as usize,
            host_rate,
            model_rate,
        );
    if let Some(ref mut model) = m.model_l {
        model.set_max_buffer_size(max_amp_frames).map_err(|e| {
            static_plugin_error(
                errors::activation::MODEL_RESIZE_FAILED,
                format_args!("{e:?}"),
            )
        })?;
        m.prewarm_cost_ns = if prewarm_policy::ADAPTIVE_COST_ENABLED {
            let measure_frames =
                prewarm_policy::PREWARM_MEASURE_FRAMES.min((host_buffer as usize).max(1));
            Some(model.measure_cost_ns_per_sample(measure_frames))
        } else {
            None
        };
    }
    if let Some(ref mut model) = m.model_r {
        model.set_max_buffer_size(max_amp_frames).map_err(|e| {
            static_plugin_error(
                errors::activation::MODEL_RESIZE_FAILED,
                format_args!("{e:?}"),
            )
        })?;
    }
    *m.new_resampler = new_res;
    m.new_stream = new_stream;
    Ok(())
}

pub(super) fn drain_model_prewarm_off_rt(
    model: &mut Option<Box<neural_amp_modeler_rs::models::StaticModel>>,
    label: &str,
) {
    let Some(model) = model else {
        return;
    };
    for _ in 0..64 {
        if model.prewarm_complete() {
            break;
        }
        model.prewarm_step(usize::MAX);
    }
    debug_assert!(
        model.prewarm_complete(),
        "{label} stabilization pass must complete in activate()"
    );
    if !model.prewarm_complete() {
        log::warn!("NAM-Plug: {label} stabilization pass did not complete during activate()");
    }
}

/// The polyphase banks preserved from the previous session: the left bank and
/// the right bank (absent for a mono model).
pub(super) type PreservedSriBanks = (Option<Box<SriModelBank>>, Option<Box<SriModelBank>>);

/// Resolves the effective oversampling factor and the polyphase banks (SRI)
/// for this session.
///
/// Returns the factor that will actually be in effect together with the
/// built banks:
///
/// * `Off` — the Zero-Touch path. Nothing is built and the legacy half-band
///   engines keep carrying the (bypassed) oversampling.
/// * Coupled topology (D1), `Linear` model or OOM (D4) — the factor degrades
///   to `Off`: no rate-shift and no half-band filter in the hot-path, so the
///   declared oversampling latency is `0 spl`. The plugin keeps running with
///   the model in its native rate.
/// * Missing retained data — the factor is preserved and the legacy half-band
///   engines carry the oversampling, because the degradation is not caused by
///   the model itself.
///
/// The banks are built from the retained parsed model data, so
/// the model file is never re-read from disk on a factor change. `preserved`
/// carries the banks kept from the previous session: they are reused as-is
/// when the factor did not change, so a reactivation never re-allocates the
/// `M` phase instances.
pub(super) fn resolve_sri_for_session(
    shared: &NamClapShared,
    requested: OversampleFactor,
    preserved: Option<PreservedSriBanks>,
) -> super::sri::SriFactorResolution {
    if requested == OversampleFactor::Off {
        return super::sri::resolve_effective_factor(None, requested, MAX_RESAMP_BUF, false);
    }

    let model_data = shared
        .cold
        .model_data
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let data_ref = model_data.as_deref();

    // A `Linear` model is an identity under oversampling, so the requested
    // rate-shift is meaningless: the factor degrades to `Off` *before* any
    // bank is built, so the previous session's banks are dropped too and no
    // half-band filter can end up in the hot-path.
    if super::sri::is_linear_model(data_ref) {
        log::warn!(
            "NAM-Plug: oversampling factor {} requested but the model is Linear \
             (oversampling is an identity); degrading to Off (0 spl)",
            requested.to_f32()
        );
        return super::sri::SriFactorResolution {
            factor: OversampleFactor::Off,
            build: None,
            degraded: Some(super::sri::SriBuildSkip::LinearBypass),
        };
    }

    // The banks kept from the previous session match the requested factor and
    // are reused as-is: a reactivation never re-allocates the phase instances.
    if let Some((l, r)) = preserved
        && let Some(l) = l
    {
        return super::sri::SriFactorResolution {
            factor: requested,
            build: Some(super::sri::SriBankBuild { l, r }),
            degraded: None,
        };
    }

    let Some(model_data) = model_data else {
        // An unloaded plugin keeps the requested factor so a pre-load choice
        // persists, without spamming a degradation warning when no model exists.
        let has_loaded_model =
            crate::clap::plugin::lock::lock_cold(&shared.cold.ui_model_info, "ui_model_info")
                .is_some();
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
        return super::sri::resolve_effective_factor(None, requested, MAX_RESAMP_BUF, false);
    };
    // True Dual-Mono: the right-channel bank is only built when the loaded
    // model pair actually has two independent channels.
    let is_dual_mono = shared.cold.model_is_dual_mono.load(Ordering::Relaxed);
    let resolution = super::sri::resolve_effective_factor(
        Some(model_data.as_ref()),
        requested,
        MAX_RESAMP_BUF,
        is_dual_mono,
    );
    match resolution.degraded {
        Some(skip) => log::warn!(
            "NAM-Plug: SRI oversampling bank skipped ({}); the applied factor degrades to Off \
             (zero rate-shift, 0 spl of oversampling latency)",
            skip.reason()
        ),
        None => {
            if let Some(build) = resolution.build.as_ref() {
                log::info!(
                    "NAM-Plug: SRI oversampling bank built (factor {}, footprint {} bytes)",
                    requested.to_f32(),
                    super::sri::sri_memory_bytes(build),
                );
            }
        }
    }
    resolution
}
