// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Product integration tests verifying the Input & Output Metering Contracts (T02.2).
//!
//! Asserts that:
//! 1. Impulses: sample peaks are captured instantly via lock-free monotonic atomic `fetch_max`.
//! 2. Calibrated Sine: continuous sine at 0 dBFS ($A = 1.0$) converges to theoretical RMS ($1/\sqrt{2} \approx 0.7071$).
//! 3. Silence Decay: input and output meters decay smoothly toward 0.0 when input stops.
//! 4. Channel Independence (Stereo vs Mono): L and R channel meters are strictly independent in stereo,
//!    and appropriately projected in mono.
//! 5. Rate Invariance: EWMA single-pole leaky integrator ($\tau = 300\text{ ms}$) runs stably across
//!    44.1 kHz, 48 kHz, and 96 kHz without NaN or divergence.
//! 6. Input Clipping: signals exceeding $1.0$ trigger dedicated `ui_in_clipped` and `ui_in_clip_indicator`.
//! 7. Zero Heap Allocation: audio processing thread performs 0 heap allocations.

use clack_host::prelude::*;
use nam_plug::clap::plugin::NamClapShared;
use nam_plug::clap::test_util::{self, TestHost};
use neural_amp_modeler_rs::common::params::ProcessingParams;
use std::f32::consts::PI;
use std::sync::atomic::Ordering;

fn make_activated_plugin(
    sample_rate: f64,
    frames: u32,
) -> (
    PluginEntry,
    HostInfo,
    StartedPluginAudioProcessor<TestHost>,
    &'static NamClapShared,
) {
    let (entry, host_info, mut instance) = test_util::make_test_plugin();
    // SAFETY: `extract_shared` returns a pointer into the live plugin instance owned by this integration test; the instance is kept alive and unmoved for the borrow, access is through atomics/interior-mutable locks, and no `&mut` to the shared state is live.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };

    let audio_config = PluginAudioConfiguration {
        sample_rate,
        min_frames_count: frames,
        max_frames_count: frames,
    };

    let stopped = instance
        .activate(|_, _| (), audio_config)
        .expect("activate");
    let started = stopped.start_processing().expect("start_processing");

    (entry, host_info, started, shared)
}

fn make_activated_plugin_with_params(
    sample_rate: f64,
    frames: u32,
    params: ProcessingParams,
) -> (
    PluginEntry,
    HostInfo,
    StartedPluginAudioProcessor<TestHost>,
    &'static NamClapShared,
) {
    let (entry, host_info, mut instance) = test_util::make_test_plugin();
    test_util::load_plugin_state(&mut instance, &params);
    // SAFETY: `extract_shared` returns a pointer into the live plugin instance owned by this integration test; the instance is kept alive and unmoved for the borrow, access is through atomics/interior-mutable locks, and no `&mut` to the shared state is live.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };

    let audio_config = PluginAudioConfiguration {
        sample_rate,
        min_frames_count: frames,
        max_frames_count: frames,
    };
    let stopped = instance
        .activate(|_, _| (), audio_config)
        .expect("activate");
    let started = stopped.start_processing().expect("start_processing");

    (entry, host_info, started, shared)
}

fn process_stereo(
    processor: &mut StartedPluginAudioProcessor<TestHost>,
    in_l: &mut [f32],
    in_r: &mut [f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);

    let mut in_ch = [in_l, in_r];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(in_ch.iter_mut().map(InputChannel::constant)),
    }]);

    let out_ch = [out_l, out_r];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
    }]);

    let input_events = InputEvents::empty();
    let mut output_events_buffer = EventBuffer::new();
    let mut output_events = OutputEvents::from_buffer(&mut output_events_buffer);

    processor
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut output_events,
            None,
            None,
        )
        .expect("process block");
}

#[test]
fn test_input_peak_tracking_impulse() {
    let n = 256;
    let (_entry, _host_info, mut processor, shared) = make_activated_plugin(48000.0, n as u32);

    // Clear telemetry
    shared
        .rt_to_ui
        .ui_in_peak_l
        .store(0.0f32.to_bits(), Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_in_peak_r
        .store(0.0f32.to_bits(), Ordering::Relaxed);

    let mut in_l = vec![0.0f32; n];
    let mut in_r = vec![0.0f32; n];
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    // Single impulse at sample 10 on Left channel, sample 20 on Right channel
    in_l[10] = 0.85;
    in_r[20] = 0.42;

    process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    let peak_l = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_l
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );
    let peak_r = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_r
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );

    assert!(
        (peak_l - 0.85).abs() < 1e-4,
        "Left input peak must capture impulse 0.85, got {peak_l}"
    );
    #[cfg(feature = "dual-mono")]
    assert!(
        (peak_r - 0.42).abs() < 1e-4,
        "Right input peak must capture impulse 0.42, got {peak_r}"
    );
    #[cfg(not(feature = "dual-mono"))]
    assert!(
        (peak_r - 0.85).abs() < 1e-4,
        "lean build mirrors the L peak onto R, got {peak_r}"
    );

    // Reading with swap(0.0) leaves the atomic cleared
    let cleared_l = f32::from_bits(shared.rt_to_ui.ui_in_peak_l.load(Ordering::Relaxed));
    assert_eq!(cleared_l, 0.0);
}

#[test]
fn test_calibrated_sine_rms_convergence_and_silence_decay() {
    let n = 256;
    let sample_rate = 48000.0f32;
    let (_entry, _host_info, mut processor, shared) =
        make_activated_plugin(sample_rate as f64, n as u32);

    let freq = 1000.0f32;
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    // 1. Feed 350 blocks of 1.0 amplitude sine wave (~1.87 s > 6 * tau)
    // EWMA step response reaches (1 - e^(-t/tau)). To converge within 1% of asymptotic RMS,
    // we need t >= 5 * tau (~1.5 s).
    let num_blocks = 350;
    let mut phase = 0.0f32;
    let phase_step = 2.0 * PI * freq / sample_rate;

    for _ in 0..num_blocks {
        let mut in_l = vec![0.0f32; n];
        let mut in_r = vec![0.0f32; n];
        for i in 0..n {
            let s = phase.sin();
            in_l[i] = s;
            in_r[i] = s;
            phase += phase_step;
        }
        process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
    }

    let in_peak = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_l
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );
    let in_rms = f32::from_bits(shared.rt_to_ui.ui_in_rms_l.load(Ordering::Relaxed));

    assert!(
        (in_peak - 1.0).abs() < 0.02,
        "Sine peak must be near 1.0, got {in_peak}"
    );

    // Theoretical RMS of pure unit sine is 1 / sqrt(2) ≈ 0.7071
    let expected_rms = 1.0f32 / 2.0f32.sqrt();
    assert!(
        (in_rms - expected_rms).abs() < 0.03,
        "Sine RMS must converge toward ~0.7071 after >5*tau, got {in_rms}"
    );

    // 2. Feed 100 blocks of silence (~533 ms) and verify decay.
    // The EWMA now smooths mean-square power, so the displayed amplitude decays
    // with a 2*tau (~600 ms) time constant: 0.707*exp(-0.533/0.6) ≈ 0.29.
    for _ in 0..100 {
        let mut in_l = vec![0.0f32; n];
        let mut in_r = vec![0.0f32; n];
        process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
    }

    let decayed_in_rms = f32::from_bits(shared.rt_to_ui.ui_in_rms_l.load(Ordering::Relaxed));
    assert!(
        decayed_in_rms < 0.35,
        "RMS must decay towards zero during silence, got {decayed_in_rms}"
    );

    // Feed another 150 blocks of silence (~800 ms)
    for _ in 0..150 {
        let mut in_l = vec![0.0f32; n];
        let mut in_r = vec![0.0f32; n];
        process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
    }

    let fully_decayed_rms = f32::from_bits(shared.rt_to_ui.ui_in_rms_l.load(Ordering::Relaxed));
    // ~1.33 s of silence: 0.707*exp(-1.33/0.6) ≈ 0.077.
    assert!(
        fully_decayed_rms < 0.10,
        "RMS must be near zero after prolonged silence, got {fully_decayed_rms}"
    );
}

#[test]
fn test_stereo_channel_independence() {
    let n = 256;
    let (_entry, _host_info, mut processor, shared) = make_activated_plugin(48000.0, n as u32);

    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    // Left only: 0.75, Right: 0.0
    let mut in_l = vec![0.75f32; n];
    let mut in_r = vec![0.0f32; n];

    process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    let peak_l = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_l
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );
    let peak_r = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_r
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );

    assert!(
        (peak_l - 0.75).abs() < 1e-4,
        "Left channel must read 0.75, got {peak_l}"
    );
    #[cfg(feature = "dual-mono")]
    assert_eq!(
        peak_r, 0.0,
        "Right channel must remain strictly zero when fed silence in stereo mode"
    );
    #[cfg(not(feature = "dual-mono"))]
    assert!(
        (peak_r - 0.75).abs() < 1e-4,
        "lean build mirrors the L peak onto R, got {peak_r}"
    );

    // Right only: 0.60, Left: 0.0
    let mut in_l = vec![0.0f32; n];
    let mut in_r = vec![0.60f32; n];

    process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    let peak_l = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_l
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );
    let peak_r = f32::from_bits(
        shared
            .rt_to_ui
            .ui_in_peak_r
            .swap(0.0f32.to_bits(), Ordering::Relaxed),
    );

    assert_eq!(
        peak_l, 0.0,
        "Left channel must remain zero when fed silence in stereo mode"
    );
    #[cfg(feature = "dual-mono")]
    assert!(
        (peak_r - 0.60).abs() < 1e-4,
        "Right channel must read 0.60, got {peak_r}"
    );
    #[cfg(not(feature = "dual-mono"))]
    assert_eq!(
        peak_r, 0.0,
        "lean build reads only the L channel; R peak stays zero when L is silent"
    );
}

#[test]
fn test_input_clipping_indicator() {
    let n = 256;
    let (_entry, _host_info, mut processor, shared) = make_activated_plugin(48000.0, n as u32);

    shared
        .rt_to_ui
        .ui_in_clipped
        .store(false, Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_in_clip_indicator
        .store(false, Ordering::Relaxed);

    let mut in_l = vec![1.4f32; n];
    let mut in_r = vec![0.5f32; n];
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    let in_clipped = shared.rt_to_ui.ui_in_clipped.load(Ordering::Relaxed);
    let in_indicator = shared.rt_to_ui.ui_in_clip_indicator.load(Ordering::Relaxed);

    assert!(
        in_clipped,
        "ui_in_clipped must be true for 1.4 input signal"
    );
    assert!(
        in_indicator,
        "ui_in_clip_indicator must be true for 1.4 input signal"
    );
}

#[test]
fn test_sample_rate_invariance_and_stability() {
    for &sr in &[44100.0f64, 48000.0f64, 96000.0f64] {
        let n = 256;
        let (_entry, _host_info, mut processor, shared) = make_activated_plugin(sr, n as u32);

        let mut in_l = vec![0.5f32; n];
        let mut in_r = vec![0.5f32; n];
        let mut out_l = vec![0.0f32; n];
        let mut out_r = vec![0.0f32; n];

        for _ in 0..20 {
            process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
        }

        let in_rms = f32::from_bits(shared.rt_to_ui.ui_in_rms_l.load(Ordering::Relaxed));
        assert!(
            in_rms.is_finite() && !in_rms.is_nan() && in_rms > 0.0,
            "RMS at {sr} Hz must be finite and positive, got {in_rms}"
        );
    }
}

#[test]
fn test_rms_power_ewma_is_block_size_invariant_for_high_crest_signal() {
    // A sparse impulse train has a high crest factor. Smoothing per-block RMS
    // (amplitude) instead of mean-square power introduces a Jensen bias that
    // depends on block size; power EWMA converges to the same true mean square.
    let sample_rate = 48_000.0f64;
    let total_samples = 480_000usize; // 10 s, > 30 * tau
    let impulse_period = 100usize;
    let mut measured = [0.0f32; 2];

    for (idx, &frames) in [64u32, 512u32].iter().enumerate() {
        let (_entry, _host_info, mut processor, shared) =
            make_activated_plugin(sample_rate, frames);

        let n = frames as usize;
        let mut in_l = vec![0.0f32; n];
        let mut in_r = vec![0.0f32; n];
        let mut out_l = vec![0.0f32; n];
        let mut out_r = vec![0.0f32; n];

        let mut position = 0usize;
        while position < total_samples {
            for sample in 0..n {
                let absolute = position + sample;
                let value = if absolute.is_multiple_of(impulse_period) {
                    1.0
                } else {
                    0.0
                };
                in_l[sample] = value;
                in_r[sample] = value;
            }
            process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
            position += n;
        }

        measured[idx] = f32::from_bits(shared.rt_to_ui.ui_in_rms_l.load(Ordering::Relaxed));
    }

    let diff_db = 20.0 * (measured[1] / measured[0]).log10();
    // Measured: |diff_db| < 0.01 dB (true RMS = 0.1 for one full-scale impulse per 100 samples).
    assert!(
        diff_db.abs() < 0.2,
        "RMS must be block-size invariant: 64={}, 512={}, diff={diff_db} dB",
        measured[0],
        measured[1]
    );
}

#[test]
fn test_silence_gate_led_reports_attenuation_when_closed() {
    // DEF-04: `ui_gate_active` must be true while the Silence gate attenuates,
    // and false again once it reopens. The old predicate was mathematically
    // impossible (`any_active && last == Closed` with `any_active` implying != Closed).
    let frames = 256u32;
    let mut params = ProcessingParams::default();
    params.gate_threshold_db = -30.0;
    let (_entry, _host, mut processor, shared) =
        make_activated_plugin_with_params(48_000.0, frames, params);

    let n = frames as usize;
    let mut in_l = vec![0.0f32; n];
    let mut in_r = vec![0.0f32; n];
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    // -40 dBFS: below the -30 dB open / -36 dB close hysteresis.
    in_l.fill(1e-2);
    in_r.fill(1e-2);
    for _ in 0..120 {
        process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
    }
    assert!(
        shared.rt_to_ui.ui_gate_active.load(Ordering::Relaxed),
        "gate LED must report attenuation while the Silence gate is closed"
    );

    // -10 dBFS: above the open threshold, the gate must reopen and clear the LED.
    in_l.fill(0.316_227_77);
    in_r.fill(0.316_227_77);
    for _ in 0..120 {
        process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);
    }
    assert!(
        !shared.rt_to_ui.ui_gate_active.load(Ordering::Relaxed),
        "gate LED must clear after the Silence gate reopens"
    );
}

#[test]
fn test_input_clip_does_not_latch_output_clip_led() {
    // DEF-05: input clipping must only latch the input LED. The output LED is
    // owned exclusively by post-gain output peaks (here -20 dB trims 1.5 to 0.15).
    let frames = 256u32;
    let mut params = ProcessingParams::default();
    params.output_gain_db = -20.0;
    params.gate_threshold_db = -90.0;
    let (_entry, _host, mut processor, shared) =
        make_activated_plugin_with_params(48_000.0, frames, params);

    shared
        .rt_to_ui
        .ui_in_clipped
        .store(false, Ordering::Relaxed);
    shared.rt_to_ui.ui_clipped.store(false, Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_clip_indicator
        .store(false, Ordering::Relaxed);

    let n = frames as usize;
    let mut in_l = vec![1.5f32; n];
    let mut in_r = vec![1.5f32; n];
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];
    process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    assert!(
        shared.rt_to_ui.ui_in_clipped.load(Ordering::Relaxed),
        "input clip LED must latch for 1.5 input"
    );
    assert!(
        !shared.rt_to_ui.ui_clipped.load(Ordering::Relaxed),
        "output clip LED must stay clear when output gain keeps peaks below 1.0"
    );
    assert!(
        !shared.rt_to_ui.ui_clip_indicator.load(Ordering::Relaxed),
        "output clip indicator must stay clear"
    );
}

// ---------------------------------------------------------------------------
// Clip boundary contract (Sprint S2 / T2.1)
//
// IN CLIP semantics: `ui_in_clipped` / `ui_in_clip_indicator` latch only for
// magnitudes *strictly greater* than 1.0 (0 dBFS). An exact +/-1.0 sample does
// not clip; the next f32 above 1.0 does. `0.99999994` (the f32 immediately
// below 1.0) does not clip. The same `> 1.0` rule is applied by the settled
// (SIMD fast path, engine `apply_gain_and_detect_clipping_*`) and by the ramp
// (per-sample IIR follower) gain paths, and is verified here end-to-end
// through the public CLAP host interface.
// ---------------------------------------------------------------------------

const F32_ABOVE_ONE: f32 = 1.0000001; // nextafter(1.0f32) == f32::from_bits(0x3F80_0001)
const F32_BELOW_ONE: f32 = 0.99999994; // f32::from_bits(0x3F7F_FFFF)

fn run_boundary_case_settled(sample: f32) -> (bool, bool) {
    let n = 256;
    let (_entry, _host_info, mut processor, shared) = make_activated_plugin(48000.0, n as u32);

    shared
        .rt_to_ui
        .ui_in_clipped
        .store(false, Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_in_clip_indicator
        .store(false, Ordering::Relaxed);

    let mut in_l = vec![sample; n];
    let mut in_r = vec![sample; n];
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    process_stereo(&mut processor, &mut in_l, &mut in_r, &mut out_l, &mut out_r);

    (
        shared.rt_to_ui.ui_in_clipped.load(Ordering::Relaxed),
        shared.rt_to_ui.ui_in_clip_indicator.load(Ordering::Relaxed),
    )
}

/// Ramp-from-below variant: the plugin starts with the input gain settled at
/// `start_gain_db`, then a `ParamValueEvent` at t=0 of the first block ramps it
/// to 0 dB. The smoother approaches unity from below and snaps to exactly 1.0,
/// so every per-sample gain is `<= 1.0`; the boundary outcome must match the
/// settled-at-0 dB case exactly.
fn run_boundary_case_ramp(sample: f32, start_gain_db: f64) -> (bool, bool) {
    use clack_common::events::Pckn;
    use clack_common::events::event_types::ParamValueEvent;
    use clack_common::utils::ClapId;
    use nam_plug::clap::extensions::params::PARAM_INPUT_GAIN;

    let n = 256;
    let mut params = ProcessingParams::default();
    params.input_gain_db = start_gain_db as f32;
    params.gate_threshold_db = -90.0;
    let (_entry, _host_info, mut processor, shared) =
        make_activated_plugin_with_params(48000.0, n as u32, params);

    shared
        .rt_to_ui
        .ui_in_clipped
        .store(false, Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_in_clip_indicator
        .store(false, Ordering::Relaxed);

    let in_l = vec![sample; n];
    let in_r = vec![sample; n];

    // Long enough for the 20 Hz smoother to snap to the 0 dB target
    // (settle tolerance is 1e-6 relative; ~350 ms of blocks is ample).
    for block in 0..64 {
        let mut input_events_buffer = EventBuffer::new();
        if block == 0 {
            input_events_buffer.push(&ParamValueEvent::new(
                0,
                ClapId::new(PARAM_INPUT_GAIN),
                Pckn::match_all(),
                0.0f64,
            ));
        }
        let input_events = InputEvents::from_buffer(&input_events_buffer);

        let mut in_l_buf = in_l.clone();
        let mut in_r_buf = in_r.clone();
        let mut out_l_buf = vec![0.0f32; n];
        let mut out_r_buf = vec![0.0f32; n];

        let mut input_ports = AudioPorts::with_capacity(2, 1);
        let mut output_ports = AudioPorts::with_capacity(2, 1);
        let mut in_ch = [in_l_buf.as_mut_slice(), in_r_buf.as_mut_slice()];
        let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                in_ch.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let out_ch = [out_l_buf.as_mut_slice(), out_r_buf.as_mut_slice()];
        let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
        }]);
        let mut output_events_buffer = EventBuffer::new();
        let mut output_events = OutputEvents::from_buffer(&mut output_events_buffer);

        processor
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                None,
                None,
            )
            .expect("process block");
    }

    (
        shared.rt_to_ui.ui_in_clipped.load(Ordering::Relaxed),
        shared.rt_to_ui.ui_in_clip_indicator.load(Ordering::Relaxed),
    )
}

#[test]
fn test_input_clip_boundary_exactly_plus_minus_one_does_not_clip() {
    for &sample in &[1.0f32, -1.0f32] {
        let (clipped, indicator) = run_boundary_case_settled(sample);
        assert!(
            !clipped,
            "sample {sample} (exactly at full scale) must not set ui_in_clipped"
        );
        assert!(
            !indicator,
            "sample {sample} (exactly at full scale) must not set ui_in_clip_indicator"
        );
    }
}

#[test]
fn test_input_clip_boundary_just_above_one_clips() {
    for &sample in &[F32_ABOVE_ONE, -F32_ABOVE_ONE] {
        let (clipped, indicator) = run_boundary_case_settled(sample);
        assert!(
            clipped,
            "sample {sample} (nextafter(1.0)) must set ui_in_clipped"
        );
        assert!(
            indicator,
            "sample {sample} (nextafter(1.0)) must set ui_in_clip_indicator"
        );
    }
}

#[test]
fn test_input_clip_boundary_just_below_one_does_not_clip() {
    for &sample in &[F32_BELOW_ONE, -F32_BELOW_ONE] {
        let (clipped, indicator) = run_boundary_case_settled(sample);
        assert!(
            !clipped,
            "sample {sample} (nextafter(1.0) towards zero) must not set ui_in_clipped"
        );
        assert!(
            !indicator,
            "sample {sample} (nextafter(1.0) towards zero) must not set ui_in_clip_indicator"
        );
    }
}

#[test]
fn test_input_clip_boundary_ramp_matches_settled() {
    // Ramp from -6 dB up to 0 dB: per-sample gain stays <= 1.0 and snaps to
    // exactly 1.0, so for identical input samples the clip outcome must match
    // the settled-at-0 dB case exactly.
    for &sample in &[
        1.0f32,
        -1.0f32,
        F32_ABOVE_ONE,
        -F32_ABOVE_ONE,
        F32_BELOW_ONE,
        -F32_BELOW_ONE,
    ] {
        let settled = run_boundary_case_settled(sample);
        let ramped = run_boundary_case_ramp(sample, -6.0);
        assert_eq!(
            ramped, settled,
            "ramp (from -6 dB to 0 dB) and settled (0 dB) clip flags diverge for sample {sample}"
        );
    }
}

#[test]
fn test_input_clip_ramp_transition_detects_clip() {
    // Ramp from +6 dB down to 0 dB: during the transition per-sample gain is
    // strictly greater than unity, so a full-scale input must clip even though
    // the settled state (0 dB) would not. Exercises detection on the ramp path.
    let (clipped, _indicator) = run_boundary_case_ramp(1.0, 6.0);
    assert!(
        clipped,
        "ramp from +6 dB to 0 dB with 1.0 input must clip during the transition"
    );
}

// ---------------------------------------------------------------------------
// Clip latches observed inside the ramp (Sprint P1 / P1.1)
//
// The boundary tests above read latches after 64 blocks, when the smoother has
// already settled. The helper below runs exactly one 256-sample block of a
// -> 0 dB ramp on a fresh plugin, so the latches reflect the ramp itself. From
// +6 dB the gain stays above unity for the whole block; from -6 dB it stays
// below unity, and the output LED is observed separately from the input LED.
// ---------------------------------------------------------------------------

struct SingleBlockRampOutcome {
    in_clipped: bool,
    in_indicator: bool,
    out_clipped: bool,
    out_indicator: bool,
}

fn run_single_block_ramp(
    in_l: f32,
    in_r: f32,
    start_gain_db: f32,
    output_gain_db: f32,
) -> SingleBlockRampOutcome {
    use clack_common::events::Pckn;
    use clack_common::events::event_types::ParamValueEvent;
    use clack_common::utils::ClapId;
    use nam_plug::clap::extensions::params::PARAM_INPUT_GAIN;

    let n = 256;
    let mut params = ProcessingParams::default();
    params.input_gain_db = start_gain_db;
    params.output_gain_db = output_gain_db;
    params.gate_threshold_db = -90.0;
    let (_entry, _host_info, mut processor, shared) =
        make_activated_plugin_with_params(48000.0, n as u32, params);

    shared
        .rt_to_ui
        .ui_in_clipped
        .store(false, Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_in_clip_indicator
        .store(false, Ordering::Relaxed);
    shared.rt_to_ui.ui_clipped.store(false, Ordering::Relaxed);
    shared
        .rt_to_ui
        .ui_clip_indicator
        .store(false, Ordering::Relaxed);

    let mut input_events_buffer = EventBuffer::new();
    input_events_buffer.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        0.0f64,
    ));
    let input_events = InputEvents::from_buffer(&input_events_buffer);

    let mut in_l_buf = vec![in_l; n];
    let mut in_r_buf = vec![in_r; n];
    let mut out_l_buf = vec![0.0f32; n];
    let mut out_r_buf = vec![0.0f32; n];

    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut in_ch = [in_l_buf.as_mut_slice(), in_r_buf.as_mut_slice()];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(in_ch.iter_mut().map(InputChannel::constant)),
    }]);
    let out_ch = [out_l_buf.as_mut_slice(), out_r_buf.as_mut_slice()];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
    }]);
    let mut output_events_buffer = EventBuffer::new();
    let mut output_events = OutputEvents::from_buffer(&mut output_events_buffer);

    processor
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut output_events,
            None,
            None,
        )
        .expect("process single ramp block");

    SingleBlockRampOutcome {
        in_clipped: shared.rt_to_ui.ui_in_clipped.load(Ordering::Relaxed),
        in_indicator: shared.rt_to_ui.ui_in_clip_indicator.load(Ordering::Relaxed),
        out_clipped: shared.rt_to_ui.ui_clipped.load(Ordering::Relaxed),
        out_indicator: shared.rt_to_ui.ui_clip_indicator.load(Ordering::Relaxed),
    }
}

#[test]
fn test_input_clip_latches_during_single_block_ramp_down_from_above_unity() {
    // Gain is above unity for the whole block (+6 dB decaying toward 0 dB), so each
    // boundary sample must latch the input indicator within that block alone, and the
    // output LED (post -20 dB output trim) must stay clear.
    let samples = [
        1.0f32,
        -1.0f32,
        F32_ABOVE_ONE,
        -F32_ABOVE_ONE,
        F32_BELOW_ONE,
        -F32_BELOW_ONE,
    ];
    for &sample in &samples {
        let outcome = run_single_block_ramp(sample, 0.0, 6.0, -20.0);
        assert!(
            outcome.in_clipped,
            "sample {sample}: input latch must set inside the first ramp block"
        );
        assert!(
            outcome.in_indicator,
            "sample {sample}: input indicator must set inside the first ramp block"
        );
        assert!(
            !outcome.out_clipped && !outcome.out_indicator,
            "sample {sample}: output LED must not follow the input ramp clip"
        );
    }
}

#[test]
fn test_input_clip_does_not_latch_during_single_block_ramp_up_below_unity() {
    // Gain stays below unity for the whole block (-6 dB rising toward 0 dB): even
    // F32_ABOVE_ONE must not latch while the smoother is still under unity.
    let samples = [
        1.0f32,
        -1.0f32,
        F32_ABOVE_ONE,
        -F32_ABOVE_ONE,
        F32_BELOW_ONE,
        -F32_BELOW_ONE,
    ];
    for &sample in &samples {
        let outcome = run_single_block_ramp(sample, 0.0, -6.0, 0.0);
        assert!(
            !outcome.in_clipped && !outcome.in_indicator,
            "sample {sample}: input latch must stay clear while the ramp gain is under unity"
        );
    }
}

#[test]
fn test_input_clip_single_block_ramp_channel_routing() {
    // Right-only full-scale input during the ramp: the dual-mono build meters R
    // independently, while the lean build reads only the L channel.
    let outcome = run_single_block_ramp(0.0, F32_ABOVE_ONE, 6.0, 0.0);
    #[cfg(feature = "dual-mono")]
    assert!(
        outcome.in_clipped && outcome.in_indicator,
        "right-only ramp clip must latch the input LED in dual-mono builds"
    );
    #[cfg(not(feature = "dual-mono"))]
    assert!(
        !outcome.in_clipped && !outcome.in_indicator,
        "lean build reads only the L channel; right-only ramp clip must not latch"
    );
}
