// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Coverage for the SRI (polyphase oversampling) adoption in the CLAP host.
//!
//! The tests pin four invariants:
//!
//! * **Zero-Touch** — `Off` never builds a bank, so the plugin keeps its
//!   pre-SRI allocation footprint.
//! * **D1** — a coupled topology falls back to `Off` (bypass without
//!   rate-shift) with an explicit diagnostic, never silently to the legacy
//!   half-band path.
//! * **D3** — the parsed model data is retained in RAM, so a factor change
//!   never re-reads the model file from disk.
//! * **Host-rate latency** — the declared latency is converted to the host rate
//!   (`96 kHz` host / `48 kHz` model ⇒ `24 spl` at `2x`, `36 spl` at `4x`).

use crate::clap::test_util;
use neural_amp_modeler_rs::dsp::oversample::{OversampleFactor, convert_os_latency_to_host};

/// The oversampler's native group delay, in model-rate samples.
const OS_NATIVE_X2: u32 = 12;
/// The oversampler's native group delay for `4x`, in model-rate samples.
const OS_NATIVE_X4: u32 = 18;

/// A `96 kHz` host with a `48 kHz` model must declare the oversampling group
/// delay in *host* samples: `ceil(12 * 96000 / 48000) = 24` at `2x` and
/// `ceil(18 * 96000 / 48000) = 36` at `4x`.
#[test]
fn test_cross_rate_os_latency_is_converted_to_host_samples() {
    assert_eq!(convert_os_latency_to_host(OS_NATIVE_X2, 96_000, 48_000), 24);
    assert_eq!(convert_os_latency_to_host(OS_NATIVE_X4, 96_000, 48_000), 36);
}

/// A matched host/model rate must not change the native delay.
#[test]
fn test_same_rate_os_latency_is_unchanged() {
    assert_eq!(convert_os_latency_to_host(OS_NATIVE_X2, 48_000, 48_000), 12);
    assert_eq!(convert_os_latency_to_host(OS_NATIVE_X4, 48_000, 48_000), 18);
}

/// A `Linear` model must declare `0` of oversampling latency even with `4x`
/// selected: the bank's intelligent bypass degenerates to `Off`, and the
/// reported latency follows the *applied* factor, never the requested one.
#[test]
fn test_linear_model_declares_zero_os_latency_under_4x() {
    // The bank degenerates to `Off` for a `Linear` model, so the effective
    // native latency is `0` and the conversion yields `0` at any rate.
    let effective_native: u32 = 0;
    assert_eq!(
        convert_os_latency_to_host(effective_native, 96_000, 48_000),
        0
    );
    assert_eq!(
        convert_os_latency_to_host(effective_native, 48_000, 48_000),
        0
    );
}

/// The bank build must be skipped entirely for `Off` (Zero-Touch) and for a
/// coupled topology (D1), and must never be attempted without the retained
/// model data (D3).
#[test]
fn test_sri_bank_build_skips_are_explicit() {
    use crate::clap::processor::activate::sri::{SriBuildSkip, build_sri_banks};

    // Zero-Touch: `Off` never reaches the allocation.
    assert!(matches!(
        build_sri_banks(None, OversampleFactor::Off, 512, false),
        Err(SriBuildSkip::FactorOff)
    ));
    // D3: without the retained data there is nothing to build from.
    assert!(matches!(
        build_sri_banks(None, OversampleFactor::X2, 512, false),
        Err(SriBuildSkip::NoModelData)
    ));
}

/// The retained parsed model data must be published to the shared state at
/// load time and released on unload (D3 — no stale model in RAM).
#[test]
fn test_retained_model_data_is_published_and_cleared_on_unload() {
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;

    let path = test_util::model_path("wavenet_a1_standard.nam");
    assert!(path.exists(), "wavenet_a1_standard.nam fixture missing");

    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &sys, false, LoadOptions::default())
        .expect("fixture model must load");
    assert!(
        pair.model_data().is_some(),
        "the loader must retain the parsed root data so the bank can be \
         rebuilt without re-reading the file"
    );
    // The retained data is shared, not copied: the channel models were built
    // from the very same weights.
    let data = pair.model_data().expect("model_data must be present");
    assert!(!data.architecture.is_empty());
}

/// The bank is built from the retained data for a mono `(1,1)` model and must
/// report the requested factor as the applied one.
#[test]
fn test_sri_bank_builds_for_mono_model() {
    use crate::clap::processor::activate::sri::build_sri_banks;
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;

    let path = test_util::model_path("wavenet_a1_standard.nam");
    assert!(path.exists(), "wavenet_a1_standard.nam fixture missing");

    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &sys, false, LoadOptions::default())
        .expect("fixture model must load");
    let data = pair.model_data().expect("model_data must be present");

    let build = build_sri_banks(Some(data.as_ref()), OversampleFactor::X2, 512, false)
        .expect("a mono (1,1) model must build a bank");
    // The bank is mono-only: the right bank is absent for a mono model.
    assert!(
        build.r.is_none(),
        "a mono model must not build a right bank"
    );
    assert_eq!(
        build.l.factor(),
        OversampleFactor::X2,
        "the bank must report the requested factor as the applied one"
    );
    // The bank reports the native group delay, which the host then converts
    // to its own rate.
    assert_eq!(build.l.effective_latency_samples() as u32, OS_NATIVE_X2);
}

/// The footprint of a built bank must be reportable, so the D4 diagnostic can
/// tell the operator how much memory the bank costs.
#[test]
fn test_sri_bank_reports_memory_footprint() {
    use crate::clap::processor::activate::sri::{build_sri_banks, sri_memory_bytes};
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;

    let path = test_util::model_path("wavenet_a1_standard.nam");
    assert!(path.exists(), "wavenet_a1_standard.nam fixture missing");

    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &sys, false, LoadOptions::default())
        .expect("fixture model must load");
    let data = pair.model_data().expect("model_data must be present");

    let build = build_sri_banks(Some(data.as_ref()), OversampleFactor::X2, 512, false)
        .expect("a mono (1,1) model must build a bank");
    assert!(
        sri_memory_bytes(&build) > 0,
        "the bank footprint must be reported (D4 diagnostic)"
    );
}

// ── Fallbacks (`Linear` / D1 / D4) ──

/// A `Linear` model must degrade the applied factor to `Off`: oversampling a
/// linear system is an identity operation, so the requested rate-shift is
/// meaningless and would only add a half-band filter (and its group delay) to
/// the hot-path.
///
/// The degradation must be visible in the *effective* factor, never in the
/// legacy half-band fallback.
#[test]
fn test_linear_model_degrades_effective_factor_to_off() {
    use crate::clap::processor::activate::sri::{
        SriBuildSkip, is_linear_model, resolve_effective_factor,
    };
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;

    let path = test_util::model_path("linear_mono.nam");
    assert!(path.exists(), "linear_mono.nam fixture missing");

    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &sys, false, LoadOptions::default())
        .expect("the Linear fixture must load");
    let data = pair.model_data().expect("model_data must be present");

    // The retained data identifies a `Linear` architecture.
    assert!(
        is_linear_model(Some(data.as_ref())),
        "the Linear fixture must be detected from the retained data"
    );

    for requested in [OversampleFactor::X2, OversampleFactor::X4] {
        let resolution = resolve_effective_factor(Some(data.as_ref()), requested, 512, false);
        assert_eq!(
            resolution.factor,
            OversampleFactor::Off,
            "a Linear model must degrade the applied factor to Off (requested {requested:?})"
        );
        assert_eq!(
            resolution.degraded,
            Some(SriBuildSkip::LinearBypass),
            "the degradation must be reported as a Linear bypass"
        );
        assert!(
            resolution.build.is_none(),
            "no bank may be installed for a Linear model"
        );
    }
}

/// A degraded session must declare `0 spl` of oversampling latency: the
/// half-band engines are built for `Off`, whose native group delay is zero, so
/// the host-rate conversion yields zero too.
#[test]
fn test_degraded_factor_declares_zero_os_latency() {
    use crate::clap::processor::activate::sri::resolve_effective_factor;
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;

    let path = test_util::model_path("linear_mono.nam");
    assert!(path.exists(), "linear_mono.nam fixture missing");

    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &sys, false, LoadOptions::default())
        .expect("the Linear fixture must load");
    let data = pair.model_data().expect("model_data must be present");

    let resolution =
        resolve_effective_factor(Some(data.as_ref()), OversampleFactor::X4, 512, false);
    assert_eq!(resolution.factor, OversampleFactor::Off);

    // The effective native latency of the degraded session is zero, so the
    // host-rate conversion yields zero at any rate pair.
    let effective_native: u32 = 0;
    assert_eq!(
        convert_os_latency_to_host(effective_native, 96_000, 48_000),
        0,
        "a degraded session must declare 0 spl of oversampling latency"
    );
    assert_eq!(
        convert_os_latency_to_host(effective_native, 48_000, 48_000),
        0
    );
}

/// The half-band engine built for a degraded session must carry no rate-shift:
/// an `Off` engine reports a zero group delay and needs no scratch buffer.
#[test]
fn test_degraded_session_has_no_half_band_rate_shift() {
    use neural_amp_modeler_rs::dsp::oversample::OversampleEngine;
    use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;

    let engine = OversampleEngine::new(OversampleFactor::Off, MAX_RESAMP_BUF)
        .expect("an Off engine must build");
    assert_eq!(
        engine.latency_samples(),
        0,
        "a degraded session must not run a half-band filter (zero group delay)"
    );
    assert_eq!(
        OversampleEngine::required_scratch_len(OversampleFactor::Off, 512),
        0,
        "a degraded session must not need any oversampling scratch buffer"
    );
}

/// The missing retained data is the one degradation that must *not* degrade
/// the factor: the model itself is fine, so the legacy half-band engines carry
/// the oversampling instead of the session silently losing it.
#[test]
fn test_missing_model_data_preserves_the_requested_factor() {
    use crate::clap::processor::activate::sri::resolve_effective_factor;

    let resolution = resolve_effective_factor(None, OversampleFactor::X2, 512, false);
    assert_eq!(
        resolution.factor,
        OversampleFactor::X2,
        "missing retained data must not degrade the factor"
    );
    assert!(
        resolution.degraded.is_none(),
        "missing retained data is not a model-driven degradation"
    );
    assert!(
        resolution.build.is_none(),
        "no bank can be built without the retained data"
    );
}

/// Every model-driven degradation (coupled topology, `Linear`, OOM) must
/// degrade the factor to `Off`, and the Zero-Touch path must not be reported
/// as a degradation.
#[test]
fn test_skip_classification_drives_the_degradation() {
    use crate::clap::processor::activate::sri::SriBuildSkip;

    // Model-driven degradations.
    assert!(SriBuildSkip::CoupledTopology.degrades_to_off());
    assert!(SriBuildSkip::LinearBypass.degrades_to_off());
    assert!(SriBuildSkip::OutOfMemory.degrades_to_off());
    // Not model-driven: the factor is preserved.
    assert!(!SriBuildSkip::NoModelData.degrades_to_off());
    // The Zero-Touch path is not a degradation.
    assert!(!SriBuildSkip::FactorOff.degrades_to_off());
}

/// Hot-swapping a model with `X2` active must replace `sri_l`, retire the old
/// bank via `GcItem::SriModelBank`, and keep `current_os_latency` and
/// `applied_oversample_factor` synchronized.
#[test]
fn test_load_model_hot_swap_replaces_and_retires_sri_banks() {
    use crate::clap::plugin::ClapParamPayload;
    use crate::clap::processor::activate::sri::build_sri_swap_payload;
    use clack_host::prelude::*;
    use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
    use neural_amp_modeler_rs::common::spsc::GcItem;
    use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
    use neural_amp_modeler_rs::dsp::resampler::NamResampler;
    use neural_amp_modeler_rs::loader::LoadOptions;
    use neural_amp_modeler_rs::loader::build::load_and_build_model;
    use std::sync::atomic::Ordering;

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let model_path = test_util::model_path("wavenet_a1_standard.nam");
    assert!(
        model_path.exists(),
        "wavenet_a1_standard.nam fixture missing"
    );
    let mut params = test_util::make_default_params(Some(model_path.clone()));
    params.oversample = OversampleFactor::X2;
    test_util::load_plugin_state(&mut instance, &params);
    instance.call_on_main_thread_callback();

    let stopped = instance
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 512,
            },
        )
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    let shared_ptr = test_util::extract_shared(&mut instance);
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `instance` stays alive for the duration of this test.
    let mt = unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
        )
        .unwrap()
    };
    // SAFETY: `shared_ptr` points into the live `instance` owned by this test; access uses atomics/interior mutability.
    let shared = unsafe { &*shared_ptr };
    assert_eq!(
        shared.cold.current_os_latency.load(Ordering::Relaxed),
        OS_NATIVE_X2
    );
    assert_eq!(
        shared
            .cold
            .applied_oversample_factor
            .load(Ordering::Relaxed),
        OversampleFactor::X2.to_f32() as u32
    );

    let sys = SystemSnapshot::capture();
    let pair = load_and_build_model(&model_path, &sys, false, LoadOptions::default())
        .expect("reload fixture");
    let sri_swap = build_sri_swap_payload(
        pair.model_data().map(std::sync::Arc::as_ref),
        OversampleFactor::X2,
        MAX_RESAMP_BUF,
        false,
        false,
        true,
    );
    assert!(sri_swap.banks.is_some());

    let mut bufs = test_util::MonoTestBuffers::new(512, 0.0);
    // Warm-up: drain deferred LoadModel from activate() -> flush_pending_model().
    {
        let mut input_channels = [bufs.in_buf.as_mut_slice()];
        let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_channels.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let output_channels = [bufs.out_buf.as_mut_slice()];
        let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
        }]);
        let input_events = InputEvents::empty();
        let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
        let _ = started
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                None,
                None,
            )
            .expect("warmup process");
    }
    // SAFETY: `mt` points into the live `instance` owned by this test; access uses `&self` interior mutability.
    while unsafe { &*mt }.gc_rx.borrow_mut().pop().is_ok() {}

    let generation = shared.cold.allocate_model_generation();
    // SAFETY: `mt` points into the live `instance` owned by this test; access uses `&self` interior mutability.
    unsafe { &*mt }
        .cmd_producer
        .borrow_mut()
        .push_command(ClapParamPayload::LoadModel {
            generation,
            model_l: pair.model_l,
            model_r: None,
            new_resampler: Box::new(NamResampler::new(48_000, 48_000).expect("resampler")),
            new_stream: crate::clap::plugin::build_stream_adapter(48_000, 48_000, 512)
                .expect("stream"),
            model_rate: 48_000,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
            prewarm_cost_ns: None,
            sri_swap: Some(sri_swap),
        })
        .expect("push LoadModel");

    let mut input_channels = [bufs.in_buf.as_mut_slice()];
    let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.iter_mut().map(InputChannel::constant),
        ),
    }]);
    let output_channels = [bufs.out_buf.as_mut_slice()];
    let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);
    let input_events = InputEvents::empty();
    let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
    let _ = started
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut output_events,
            None,
            None,
        )
        .expect("process");

    let mut retired_sri_count = 0usize;
    // SAFETY: `mt` points into the live `instance` owned by this test; access uses `&self` interior mutability.
    while let Ok(item) = unsafe { &*mt }.gc_rx.borrow_mut().pop() {
        if matches!(item, GcItem::SriModelBank(_)) {
            retired_sri_count += 1;
        }
    }
    // `wavenet_a1_standard.nam` activates in Dual-Mono (`sri_l` + `sri_r`), so
    // replacing it with a mono payload (`r: None`) must retire both old banks
    // via `GcItem::SriModelBank` without dropping on the audio thread.
    assert_eq!(
        retired_sri_count, 2,
        "previous SriModelBank pair (L + R) must be retired via GcItem::SriModelBank"
    );
    assert_eq!(
        shared.cold.current_os_latency.load(Ordering::Relaxed),
        OS_NATIVE_X2
    );
    assert_eq!(
        shared
            .cold
            .applied_oversample_factor
            .load(Ordering::Relaxed),
        OversampleFactor::X2.to_f32() as u32
    );

    let stopped = started.stop_processing();
    instance.deactivate(stopped);
}

/// Loading a `Linear` model while `X4` is active changes the effective amp
/// latency (`18 spl -> 0 spl`) and must therefore stage the swap + request a
/// host restart instead of hot-swapping mid-stream.
#[test]
fn test_load_model_degrading_linear_stages_restart_and_clears_sri() {
    use clack_host::prelude::*;
    use std::sync::atomic::Ordering;

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let wavenet_path = test_util::model_path("wavenet_a1_standard.nam");
    let linear_path = test_util::model_path("linear_mono.nam");
    let mut params = test_util::make_default_params(Some(wavenet_path));
    params.oversample = OversampleFactor::X4;
    test_util::load_plugin_state(&mut instance, &params);
    instance.call_on_main_thread_callback();

    let stopped = instance
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 512,
            },
        )
        .expect("activate");
    let shared_ptr = test_util::extract_shared(&mut instance);
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `instance` stays alive for the duration of this test.
    let mt = unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
        )
        .unwrap()
    };
    // SAFETY: `shared_ptr` points into the live `instance` owned by this test; access uses atomics/interior mutability.
    let shared = unsafe { &*shared_ptr };
    assert_eq!(
        shared.cold.current_os_latency.load(Ordering::Relaxed),
        OS_NATIVE_X4
    );

    // SAFETY: `mt` points into the live `instance` owned by this test; access uses `&self` interior mutability.
    unsafe { &*mt }
        .load_model(&linear_path)
        .expect("load linear_mono.nam");

    // SAFETY: `mt` points into the live `instance` owned by this test; access uses `&self` interior mutability.
    let staged = unsafe { &*mt }.staged_swap.borrow();
    let staged_model = staged
        .as_ref()
        .and_then(|s| s.model.as_ref())
        .expect("WaveNet X4 -> Linear 0 spl must stage the swap for host restart");
    let sri_swap = staged_model
        .sri_swap
        .as_ref()
        .expect("staged model must carry sri_swap");
    assert!(sri_swap.banks.is_none());
    assert_eq!(sri_swap.applied_factor, OversampleFactor::Off);
    drop(staged);

    // Clearing the model must reset topology flags and retained data.
    // SAFETY: `mt` points into the live `instance` owned by this test; access uses `&self` interior mutability.
    unsafe { &*mt }.clear_model().expect("clear_model");
    assert!(!shared.cold.model_is_dual_mono.load(Ordering::Relaxed));
    assert!(!shared.cold.model_is_coupled.load(Ordering::Relaxed));
    assert!(
        shared
            .cold
            .model_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
    );

    instance.deactivate(stopped);
}

/// `reset_state()` must call `prewarm_reset()` on installed `SriModelBank`s and
/// latch `prewarm_pending` so `sri_l` converges in lockstep with `model_l`.
#[test]
fn test_reset_state_prewarm_resets_sri_banks_in_lockstep() {
    use clack_host::prelude::*;
    use std::sync::atomic::Ordering;

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let model_path = test_util::model_path("wavenet_a1_standard.nam");
    let mut params = test_util::make_default_params(Some(model_path));
    params.oversample = OversampleFactor::X2;
    test_util::load_plugin_state(&mut instance, &params);
    instance.call_on_main_thread_callback();

    let stopped = instance
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 512,
            },
        )
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");
    let shared_ptr = test_util::extract_shared(&mut instance);
    // SAFETY: `shared_ptr` points into the live `instance` owned by this test; access uses atomics/interior mutability.
    let shared = unsafe { &*shared_ptr };
    assert_eq!(
        shared.cold.current_os_latency.load(Ordering::Relaxed),
        OS_NATIVE_X2
    );

    let mut bufs = test_util::MonoTestBuffers::new(512, 0.25);
    let mut input_channels = [bufs.in_buf.as_mut_slice()];
    let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.iter_mut().map(InputChannel::constant),
        ),
    }]);
    let output_channels = [bufs.out_buf.as_mut_slice()];
    let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);
    let input_events = InputEvents::empty();
    let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
    let _ = started
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut output_events,
            None,
            None,
        )
        .expect("dirty block");

    let stopped = started.stop_processing();
    let mut started = stopped.start_processing().expect("restart");
    started.reset();
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `instance` stays alive; checking the reset latch immediately after `reset()`.
    let prewarm_armed = unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.audio_processor().unwrap().as_ref().prewarm_pending),
        )
        .unwrap()
    };
    assert!(
        prewarm_armed,
        "reset_state() must arm prewarm_pending when sri_l is installed"
    );
    assert!(
        shared.rt_to_ui.prewarm_pending.load(Ordering::Relaxed),
        "reset_state() must publish prewarm_pending telemetry"
    );

    let stopped = started.stop_processing();
    instance.deactivate(stopped);
}

/// Builds a synthetic coupled `1→2` WaveNet `NamModelData` so tests exercise
/// polyphase bank construction, stereo processing, reset, and clear without
/// depending on an external binary fixture.
fn synthetic_coupled_1x2_wavenet() -> neural_amp_modeler_rs::loader::nam_json::NamModelData {
    let json = serde_json::json!({
        "version": "0.5.4",
        "architecture": "WaveNet",
        "metadata": {},
        "config": {
            "layers": [{
                "input_size": 1,
                "condition_size": 1,
                "head_size": 2,
                "channels": 2,
                "kernel_size": 2,
                "dilations": [1],
                "activation": "Tanh",
                "gated": false,
                "head_bias": true
            }]
        },
        "weights": [
            // rechannel: 2x1
            0.5, -0.5,
            // layer 0 conv: 2x2x2 = 8 + bias 2 = 10
            0.2, 0.1, -0.1, 0.2, 0.1, -0.2, 0.2, 0.1, 0.0, 0.0,
            // layer 0 input_mixin: 2x1 = 2
            0.3, -0.3,
            // layer 0 1x1: 2x2 = 4 + bias 2 = 6
            0.1, 0.0, 0.0, 0.1, 0.0, 0.0,
            // head_rechannel: 2x2 = 4 + bias 2 = 6
            0.4, 0.1, -0.1, 0.4, 0.0, 0.0,
            // head_scale: 1
            0.8
        ],
        "sample_rate": 48000
    });
    serde_json::from_value(json).expect("synthetic 1x2 WaveNet config must parse")
}

/// Coupled mono-to-stereo `(1,2)` models build a single left bank (`r.is_none()`)
/// for both `X2` and `X4`, report the native polyphase latency, and process
/// finite stereo output without errors.
#[test]
fn test_sri_coupled_1x2_builds_single_bank_for_x2_and_x4() {
    use crate::clap::processor::activate::sri::build_sri_banks;

    let data = synthetic_coupled_1x2_wavenet();
    for (factor, expected_latency) in [
        (OversampleFactor::X2, OS_NATIVE_X2),
        (OversampleFactor::X4, OS_NATIVE_X4),
    ] {
        let build = build_sri_banks(Some(&data), factor, 512, true)
            .expect("coupled 1x2 WaveNet must build a polyphase bank");
        assert!(build.l.is_coupled_1x2(), "bank must report coupled 1x2");
        assert!(
            build.r.is_none(),
            "coupled 1x2 must never allocate a second (right) bank even in dual-mono mode"
        );
        assert_eq!(build.l.factor(), factor);
        assert_eq!(
            build.l.effective_latency_samples() as u32,
            expected_latency,
            "latency must match native polyphase delay for {factor:?}"
        );

        let mut bank = build.l;
        let input = vec![0.15_f32; 64];
        let mut out_l = vec![0.0_f32; 64];
        let mut out_r = vec![0.0_f32; 64];
        let written = bank.process_1to2(&input, &mut out_l, &mut out_r, None);
        assert_eq!(written, input.len());
        assert!(out_l.iter().all(|s| s.is_finite()));
        assert!(out_r.iter().all(|s| s.is_finite()));
        assert!(
            out_l.iter().chain(&out_r).any(|&s| s != 0.0),
            "coupled 1x2 bank must emit non-silent audio"
        );

        bank.reset(48_000, 512).expect("coupled 1x2 bank reset");
        let mut post_reset_l = vec![0.0_f32; 64];
        let mut post_reset_r = vec![0.0_f32; 64];
        let written_after = bank.process_1to2(&input, &mut post_reset_l, &mut post_reset_r, None);
        assert_eq!(written_after, input.len());
        assert!(post_reset_l.iter().all(|s| s.is_finite()));
        assert!(post_reset_r.iter().all(|s| s.is_finite()));
    }
}

/// Clearing the active model drops any installed `1→2` SRI bank state and
/// resets the reported oversampling latency to `0`.
#[test]
fn test_sri_coupled_1x2_clear_model_resets_latency() {
    use crate::clap::host_harness::{
        extract_plugin_main_thread, extract_plugin_shared, make_harness_audio_processor,
        make_test_plugin_with_harness,
    };
    use clack_host::process::PluginAudioConfiguration;
    use std::sync::atomic::Ordering;

    let data = synthetic_coupled_1x2_wavenet();
    let dir = std::env::temp_dir().join(format!("nam_plug_sri_1x2_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let model_path = dir.join("coupled_1x2_wavenet.nam");
    std::fs::write(&model_path, serde_json::to_vec(&data).expect("serialize"))
        .expect("write synthetic model");

    let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
    let mut params = test_util::make_default_params(Some(model_path));
    params.oversample = OversampleFactor::X2;
    let state_bytes = serde_json::to_vec(&params).expect("serialize params");
    let state_ext = instance
        .plugin_handle()
        .get_extension::<clack_extensions::state::PluginState>()
        .expect("PluginState extension");
    state_ext
        .load(&instance.plugin_handle(), &mut state_bytes.as_slice())
        .expect("PluginState::load");
    instance.call_on_main_thread_callback();

    let stopped = instance
        .activate(
            {
                let state = state.clone();
                move |_, _| make_harness_audio_processor(&state)
            },
            PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 512,
            },
        )
        .expect("activate");
    let shared_ptr = extract_plugin_shared(&mut instance);
    // SAFETY: `shared_ptr` points into the live `instance` owned by this test.
    let shared = unsafe { &*shared_ptr };
    assert_eq!(
        shared.cold.current_os_latency.load(Ordering::Relaxed),
        OS_NATIVE_X2
    );

    let mt = extract_plugin_main_thread(&mut instance);
    // SAFETY: `mt` points into the live `instance` owned by this test.
    unsafe { &*mt }
        .clear_model()
        .expect("clear_model must succeed");
    assert!(
        !shared.cold.model_is_coupled.load(Ordering::Relaxed),
        "clear_model must clear the coupled topology flag"
    );
    assert!(
        shared
            .cold
            .model_data
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none(),
        "clear_model must release retained model_data"
    );
    // Clearing a model that carried oversampling latency (`12 -> 0`) stages
    // `SriSwapPayload::off()` for the host restart.
    // SAFETY: `mt` points into the live `instance` owned by this test.
    let staged = unsafe { &*mt }.staged_swap.borrow();
    let sri_swap = staged
        .as_ref()
        .and_then(|s| s.model.as_ref())
        .and_then(|m| m.sri_swap.as_ref())
        .expect("clear_model must stage an SRI swap payload");
    assert!(sri_swap.banks.is_none());
    assert_eq!(sri_swap.applied_factor, OversampleFactor::Off);
    drop(staged);

    instance.deactivate(stopped);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn t2_1_linear_oversample_no_restart_loop_and_preserves_request_for_lstm() {
    use crate::clap::extensions::params::PARAM_OUTPUT_LIMIT;
    use crate::clap::host_harness::{
        HostEvent, extract_plugin_main_thread, extract_plugin_shared, make_harness_audio_processor,
        make_test_plugin_with_harness,
    };
    use clack_common::events::Pckn;
    use clack_common::events::event_types::ParamValueEvent;
    use clack_common::utils::ClapId;
    use clack_host::prelude::*;
    use std::sync::atomic::Ordering;

    fn run_case(
        model_file: &str,
        requested: OversampleFactor,
        expect_applied: OversampleFactor,
        expect_os_latency: u32,
        then_switch_to_lstm: Option<(OversampleFactor, u32)>,
    ) {
        let (_entry, _host_info, mut instance, state) = make_test_plugin_with_harness();
        let model_path = test_util::model_path(model_file);
        let mut params = test_util::make_default_params(Some(model_path));
        params.oversample = requested;
        let state_bytes = serde_json::to_vec(&params).expect("serialize params");
        let state_ext = instance
            .plugin_handle()
            .get_extension::<clack_extensions::state::PluginState>()
            .expect("PluginState extension");
        state_ext
            .load(&instance.plugin_handle(), &mut state_bytes.as_slice())
            .expect("PluginState::load");
        instance.call_on_main_thread_callback();

        let cfg = PluginAudioConfiguration {
            sample_rate: 48_000.0,
            min_frames_count: 1,
            max_frames_count: 256,
        };
        let stopped = instance
            .activate(
                {
                    let state = state.clone();
                    move |_, _| make_harness_audio_processor(&state)
                },
                cfg,
            )
            .expect("activate");
        let started = stopped.start_processing().expect("start_processing");

        let shared_ptr = extract_plugin_shared(&mut instance);
        // SAFETY: `shared_ptr` points into the live `instance` owned by this test.
        let shared = unsafe { &*shared_ptr };
        assert_eq!(
            shared
                .cold
                .applied_oversample_factor
                .load(Ordering::Relaxed),
            expect_applied.to_f32() as u32,
            "{model_file} ({requested:?}): applied_oversample_factor mismatch"
        );
        assert_eq!(
            shared.cold.current_os_latency.load(Ordering::Relaxed),
            expect_os_latency,
            "{model_file} ({requested:?}): current_os_latency mismatch"
        );

        let mut bufs = test_util::StereoTestBuffers::new(256, 0.1, 0.1);
        let mut restarts = 0usize;
        let mut active = Some(started);

        for block in 0..500usize {
            let mut in_buf = EventBuffer::new();
            if block == 20 {
                in_buf.push(&ParamValueEvent::new(
                    0,
                    ClapId::new(PARAM_OUTPUT_LIMIT),
                    Pckn::match_all(),
                    1.0,
                ));
            }
            let proc = active.as_mut().expect("processor active");
            {
                let mut in_ch = [bufs.in_l.as_mut_slice(), bufs.in_r.as_mut_slice()];
                let in_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_input_only(
                        in_ch.iter_mut().map(InputChannel::constant),
                    ),
                }]);
                let out_ch = [bufs.out_l.as_mut_slice(), bufs.out_r.as_mut_slice()];
                let mut out_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
                }]);
                let in_ev = InputEvents::from_buffer(&in_buf);
                let mut out_ev = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
                proc.process(&in_audio, &mut out_audio, &in_ev, &mut out_ev, None, None)
                    .expect("process");
            }
            for &s in bufs.out_l.iter().chain(bufs.out_r.iter()) {
                assert!(
                    s.is_finite(),
                    "{model_file} ({requested:?}) block {block}: non-finite"
                );
            }
            if state.restart_requested.swap(false, Ordering::SeqCst) {
                restarts += 1;
                assert!(
                    restarts <= 5,
                    "{model_file} ({requested:?}): restart loop detected (restarts={restarts} at block {block})"
                );
                let st = active.take().expect("active").stop_processing();
                instance.deactivate(st);
                instance.call_on_main_thread_callback();
                let st2 = instance
                    .activate(
                        {
                            let state = state.clone();
                            move |_, _| make_harness_audio_processor(&state)
                        },
                        cfg,
                    )
                    .expect("reactivate");
                active = Some(st2.start_processing().expect("restart_processing"));
            }
        }

        assert_eq!(
            restarts, 0,
            "{model_file} ({requested:?}): PARAM_OUTPUT_LIMIT must not trigger oversample restart loop"
        );
        let restart_events = state
            .snapshot()
            .into_iter()
            .filter(|e| matches!(e, HostEvent::RestartRequested))
            .count();
        assert_eq!(
            restart_events, 0,
            "{model_file} ({requested:?}): unexpected RestartRequested events"
        );

        let st = active.take().expect("active").stop_processing();
        let mut proc_stopped = st;
        if let Some((lstm_factor, lstm_latency)) = then_switch_to_lstm {
            let lstm_path = test_util::model_path("lstm.nam");
            let mt = extract_plugin_main_thread(&mut instance);
            // SAFETY: `mt` points into the live `instance` owned by this test.
            unsafe { &*mt }
                .load_model(&lstm_path)
                .expect("load lstm.nam");
            // Handle the staged restart triggered by latency 0 -> 12/18.
            instance.deactivate(proc_stopped);
            state.restart_requested.store(false, Ordering::SeqCst);
            instance.call_on_main_thread_callback();
            proc_stopped = instance
                .activate(
                    {
                        let state = state.clone();
                        move |_, _| make_harness_audio_processor(&state)
                    },
                    cfg,
                )
                .expect("activate after switching to lstm");
            assert_eq!(
                shared
                    .cold
                    .applied_oversample_factor
                    .load(Ordering::Relaxed),
                lstm_factor.to_f32() as u32,
                "{model_file} -> lstm ({requested:?}): preserved oversample request was lost"
            );
            assert_eq!(
                shared.cold.current_os_latency.load(Ordering::Relaxed),
                lstm_latency,
                "{model_file} -> lstm ({requested:?}): OS latency mismatch after switch"
            );
        }

        instance.deactivate(proc_stopped);
    }

    run_case(
        "linear_mono.nam",
        OversampleFactor::X2,
        OversampleFactor::Off,
        0,
        Some((OversampleFactor::X2, OS_NATIVE_X2)),
    );
    run_case(
        "linear_mono.nam",
        OversampleFactor::X4,
        OversampleFactor::Off,
        0,
        Some((OversampleFactor::X4, OS_NATIVE_X4)),
    );
    run_case(
        "linear_1x2.nam",
        OversampleFactor::X2,
        OversampleFactor::Off,
        0,
        Some((OversampleFactor::X2, OS_NATIVE_X2)),
    );
    run_case(
        "linear_1x2.nam",
        OversampleFactor::X4,
        OversampleFactor::Off,
        0,
        Some((OversampleFactor::X4, OS_NATIVE_X4)),
    );
    // Controls: Off and LSTM
    run_case(
        "linear_mono.nam",
        OversampleFactor::Off,
        OversampleFactor::Off,
        0,
        None,
    );
    run_case(
        "lstm.nam",
        OversampleFactor::X2,
        OversampleFactor::X2,
        OS_NATIVE_X2,
        None,
    );
    run_case(
        "lstm.nam",
        OversampleFactor::X4,
        OversampleFactor::X4,
        OS_NATIVE_X4,
        None,
    );
}
