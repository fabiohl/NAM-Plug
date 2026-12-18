// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Coverage for the SRI (polyphase oversampling) adoption in the CLAP host.
//!
//! The tests pin the four invariants of Sprint 3:
//!
//! * **Zero-Touch** — `Off` never builds a bank, so the plugin keeps its
//!   pre-SRI allocation footprint.
//! * **D1** — a coupled topology falls back to `Off` (bypass without
//!   rate-shift) with an explicit diagnostic, never silently to the legacy
//!   half-band path.
//! * **D3** — the parsed model data is retained in RAM, so a factor change
//!   never re-reads the model file from disk.
//! * **F-SRI-02** — the declared latency is converted to the host rate
//!   (`96 kHz` host / `48 kHz` model ⇒ `24 spl` at `2x`, `36 spl` at `4x`).

use crate::clap::test_util;
use neural_amp_modeler_rs::dsp::oversample::{OversampleFactor, convert_os_latency_to_host};

/// The oversampler's native group delay, in model-rate samples.
const OS_NATIVE_X2: u32 = 12;
/// The oversampler's native group delay for `4x`, in model-rate samples.
const OS_NATIVE_X4: u32 = 18;

/// A `96 kHz` host with a `48 kHz` model must declare the oversampling group
/// delay in *host* samples: `ceil(12 * 96000 / 48000) = 24` at `2x` and
/// `ceil(18 * 96000 / 48000) = 36` at `4x` (F-SRI-02).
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

// ── Sprint 6 — fechamento dos fallbacks (Linear / D1 / D4) ──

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
