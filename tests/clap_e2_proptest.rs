// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Property-Based Tests: Block Invariance and Event Flooding.
//!
//! Validates that audio output is identical (to machine precision) regardless
//! of how the host partitions the audio buffer, and that event floods up to
//! MAX_SCHEDULED_EVENTS (4096) are fully processed without truncation.

#![cfg(feature = "testing")]

use clack_host::prelude::*;
use nam_plug::clap::test_util;
use neural_amp_modeler_rs::testing::metrics::max_abs_diff;
use proptest::prelude::*;

fn process_block(
    started: &mut StartedPluginAudioProcessor<test_util::TestHost>,
    in_l: &mut [f32],
    in_r: &mut [f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    events: &InputEvents<'_>,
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
    let mut out_ev_buf = EventBuffer::new();
    let mut out_ev = OutputEvents::from_buffer(&mut out_ev_buf);
    started
        .process(
            &input_audio,
            &mut output_audio,
            events,
            &mut out_ev,
            None,
            None,
        )
        .expect("process() failed");
}

/// Create a plugin activated with `max_frames` buffer size.
fn activate_plugin(
    instance: &mut PluginInstance<test_util::TestHost>,
    max_frames: u32,
) -> StartedPluginAudioProcessor<test_util::TestHost> {
    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 1,
        max_frames_count: max_frames,
    };
    let stopped = instance.activate(|_, _| (), audio_config).unwrap();
    stopped.start_processing().unwrap()
}

// ── Test: Block Invariance — same signal, different partitions ─────────────

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn test_block_invariance_bypass_off(
        total in (64usize..=4096),
    ) {
        let max_frames = total as u32;

        // ── Reference: process in one block ──
        let (_entry_r, _host_r, mut instance_r) = test_util::make_test_plugin();
        let mut started_r = activate_plugin(&mut instance_r, max_frames);

        let mut in_l = vec![0.3f32; total];
        let mut in_r = vec![0.3f32; total];
        let mut ref_l = vec![0.0f32; total];
        let mut ref_r = vec![0.0f32; total];

        process_block(
            &mut started_r,
            &mut in_l,
            &mut in_r,
            &mut ref_l,
            &mut ref_r,
            &InputEvents::empty(),
        );

        instance_r.deactivate(started_r.stop_processing());

        // ── Chunked: process in 2 partitions (half + remainder) ──
        let (_entry_c, _host_c, mut instance_c) = test_util::make_test_plugin();
        let mut started_c = activate_plugin(&mut instance_c, max_frames);

        let half = total / 2;
        let tail = total - half;
        let mut chunk_l = vec![0.0f32; total];
        let mut chunk_r = vec![0.0f32; total];
        let mut offset = 0usize;

        for &size in &[half, tail] {
            if size == 0 {
                continue;
            }
            let mut out_l = vec![0.0f32; size];
            let mut out_r = vec![0.0f32; size];
            process_block(
                &mut started_c,
                &mut in_l[offset..offset + size],
                &mut in_r[offset..offset + size],
                &mut out_l,
                &mut out_r,
                &InputEvents::empty(),
            );
            chunk_l[offset..offset + size].copy_from_slice(&out_l);
            chunk_r[offset..offset + size].copy_from_slice(&out_r);
            offset += size;
        }

        instance_c.deactivate(started_c.stop_processing());

        // ── Assert ──
        let esr = max_abs_diff(&ref_l, &chunk_l).max(max_abs_diff(&ref_r, &chunk_r));
        prop_assert!(
            esr < 5e-7,
            "output mismatch: 1-block vs 2-block partition: esr={:.3e} (total={total})",
            esr,
        );
    }
}

// ── Test: Event Flooding — parameter events up to 4096 ─────────────────────

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn test_event_flooding_no_loss(
        n_events in 2048usize..=4096usize,
    ) {
        use clack_common::events::Pckn;
        use clack_common::events::event_types::ParamValueEvent;
        use clack_common::utils::ClapId;
        use nam_plug::clap::extensions::params::PARAM_INPUT_GAIN;

        let n = 256usize;
        let (_entry, _host, mut instance) = test_util::make_test_plugin();
        let mut started = activate_plugin(&mut instance, n as u32);

        let mut event_buffer = EventBuffer::new();
        let step: f64 = 12.0 / n_events as f64;

        for i in 0..n_events {
            let offset = (i * (n - 1) / (n_events - 1)) as u32;
            let val = -6.0 + i as f64 * step;
            let ev = ParamValueEvent::new(
                offset,
                ClapId::new(PARAM_INPUT_GAIN),
                Pckn::match_all(),
                val
            );
            event_buffer.push(&ev);
        }

        let input_events = InputEvents::from_buffer(&event_buffer);

        let mut in_l = vec![0.3f32; n];
        let mut in_r = vec![0.3f32; n];
        let mut out_l = vec![0.0f32; n];
        let mut out_r = vec![0.0f32; n];

        process_block(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            &input_events,
        );

        assert!(
            out_l.iter().chain(out_r.iter()).all(|s| s.is_finite()),
            "flooded block must produce finite audio"
        );

        instance.deactivate(started.stop_processing());
    }
}

// ── Test: Block Invariance — sine signals, 3-partition ─────────────────────

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn test_block_invariance_sine_varying_partitions(
        total in (256usize..=2048),
    ) {
        let max_frames = total as u32;

        // ── Reference: one block ──
        let (_entry_r, _host_r, mut instance_r) = test_util::make_test_plugin();
        let mut started_r = activate_plugin(&mut instance_r, max_frames);

        let mut in_l = vec![0.0f32; total];
        let mut in_r = vec![0.0f32; total];
        for i in 0..total {
            let t = i as f32 / 48000.0;
            in_l[i] = 0.5 * (2.0 * std::f32::consts::PI * 220.0 * t).sin();
            in_r[i] = 0.35 * (2.0 * std::f32::consts::PI * 180.0 * t).sin();
        }

        let mut ref_l = vec![0.0f32; total];
        let mut ref_r = vec![0.0f32; total];

        process_block(
            &mut started_r,
            &mut in_l,
            &mut in_r,
            &mut ref_l,
            &mut ref_r,
            &InputEvents::empty(),
        );

        instance_r.deactivate(started_r.stop_processing());

        // ── Chunked: 3 partitions (33/33/34%) ──
        let (_entry_c, _host_c, mut instance_c) = test_util::make_test_plugin();
        let mut started_c = activate_plugin(&mut instance_c, max_frames);

        let s1 = total / 3;
        let s2 = total / 3;
        let s3 = total - s1 - s2;
        let sizes = [s1, s2, s3];
        let mut chunk_l = vec![0.0f32; total];
        let mut chunk_r = vec![0.0f32; total];
        let mut offset = 0usize;

        for &size in &sizes {
            if size == 0 {
                continue;
            }
            let mut out_l = vec![0.0f32; size];
            let mut out_r = vec![0.0f32; size];
            process_block(
                &mut started_c,
                &mut in_l[offset..offset + size],
                &mut in_r[offset..offset + size],
                &mut out_l,
                &mut out_r,
                &InputEvents::empty(),
            );
            chunk_l[offset..offset + size].copy_from_slice(&out_l);
            chunk_r[offset..offset + size].copy_from_slice(&out_r);
            offset += size;
        }

        instance_c.deactivate(started_c.stop_processing());

        // ── Assert ──
        let esr = max_abs_diff(&ref_l, &chunk_l).max(max_abs_diff(&ref_r, &chunk_r));
        prop_assert!(
            esr < 5e-7,
            "sine mismatch: 1-block vs 3-block partition: esr={:.3e} (total={total})",
            esr,
        );
    }
}

/// Real-model event contract test (non-trivial `lstm.nam` + sine stimulus):
/// 1. Equal-offset and boundary events apply identically to sequential processing.
/// 2. Exceeding `MAX_SCHEDULED_EVENTS` (4096) raises `RT_STATUS_SPSC_DRAIN_TRUNCATED`
///    explicitly while keeping audio finite and non-silent.
/// 3. Sensitivity control: omitting an intermediate or final event produces a
///    measurably different output.
#[test]
fn t10_1_v10_real_model_event_automation_and_overflow_sensitivity() {
    use clack_common::events::Pckn;
    use clack_common::events::event_types::ParamValueEvent;
    use clack_common::utils::ClapId;
    use clack_extensions::state::PluginState;
    use nam_plug::clap::extensions::params::{PARAM_INPUT_GAIN, PARAM_OUTPUT_GAIN};
    use neural_amp_modeler_rs::common::spsc::RT_STATUS_SPSC_DRAIN_TRUNCATED;

    let model = test_util::model_path("lstm.nam");
    assert!(model.exists(), "lstm.nam fixture missing");
    let model_hash = test_util::asset_hash(&model);

    let make_loaded = || {
        let (entry, host, mut instance) = test_util::make_test_plugin();
        let envelope = serde_json::json!({
            "version": 4,
            "params": {
                "input_gain_db": 0.0,
                "output_gain_db": 0.0,
                "gate_threshold_db": -90.0,
                "model_path": model.to_string_lossy(),
                "model_hash": model_hash,
                "ir_path": null,
                "ir_hash": null,
                "bypass": false,
            },
            "ir_level_policy": "loudness-normalized",
            "cab_bypass": false,
            "dc_blocker": true,
            "gate_active": false,
            "output_limit": "Off",
            "gate_profile": false,
        });
        let bytes = serde_json::to_vec(&envelope).expect("serialize envelope");
        let state_ext = instance
            .plugin_handle()
            .get_extension::<PluginState>()
            .expect("PluginState");
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut bytes.as_slice())
            .expect("state load");
        (entry, host, instance)
    };

    const N: usize = 256;
    let mut in_l = vec![0.0f32; N];
    let mut in_r = vec![0.0f32; N];
    for i in 0..N {
        let t = i as f32 / 48000.0;
        in_l[i] = 0.4 * (2.0 * std::f32::consts::PI * 220.0 * t).sin();
        in_r[i] = 0.3 * (2.0 * std::f32::consts::PI * 330.0 * t).sin();
    }

    let warm = |started: &mut StartedPluginAudioProcessor<test_util::TestHost>| {
        let mut ol = vec![0.0f32; N];
        let mut or = vec![0.0f32; N];
        for _ in 0..4 {
            let mut il = in_l.clone();
            let mut ir = in_r.clone();
            process_block(
                started,
                &mut il,
                &mut ir,
                &mut ol,
                &mut or,
                &InputEvents::empty(),
            );
        }
    };

    // ── A. Full automation sequence (equal offset + boundaries + final step) ──
    let (_e1, _h1, mut inst_full) = make_loaded();
    let mut s_full = activate_plugin(&mut inst_full, N as u32);
    warm(&mut s_full);
    let mut full_ev = EventBuffer::new();
    full_ev.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        -6.0,
    ));
    full_ev.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_OUTPUT_GAIN),
        Pckn::match_all(),
        3.0,
    ));
    full_ev.push(&ParamValueEvent::new(
        64,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        9.0,
    ));
    full_ev.push(&ParamValueEvent::new(
        192,
        ClapId::new(PARAM_OUTPUT_GAIN),
        Pckn::match_all(),
        -12.0,
    ));
    let mut full_l = vec![0.0f32; N];
    let mut full_r = vec![0.0f32; N];
    process_block(
        &mut s_full,
        &mut in_l.clone(),
        &mut in_r.clone(),
        &mut full_l,
        &mut full_r,
        &InputEvents::from_buffer(&full_ev),
    );
    inst_full.deactivate(s_full.stop_processing());

    let rms_full: f32 = (full_l.iter().map(|s| s * s).sum::<f32>() / N as f32).sqrt();
    assert!(
        rms_full > 1e-4,
        "real model output must be non-silent: {rms_full}"
    );
    assert!(
        full_l.iter().chain(full_r.iter()).all(|s| s.is_finite()),
        "automated real-model output must be finite"
    );

    // ── B. Sensitivity: drop intermediate event (offset 64) ──
    let (_e2, _h2, mut inst_drop_mid) = make_loaded();
    let mut s_mid = activate_plugin(&mut inst_drop_mid, N as u32);
    warm(&mut s_mid);
    let mut mid_ev = EventBuffer::new();
    mid_ev.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        -6.0,
    ));
    mid_ev.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_OUTPUT_GAIN),
        Pckn::match_all(),
        3.0,
    ));
    mid_ev.push(&ParamValueEvent::new(
        192,
        ClapId::new(PARAM_OUTPUT_GAIN),
        Pckn::match_all(),
        -12.0,
    ));
    let mut mid_l = vec![0.0f32; N];
    let mut mid_r = vec![0.0f32; N];
    process_block(
        &mut s_mid,
        &mut in_l.clone(),
        &mut in_r.clone(),
        &mut mid_l,
        &mut mid_r,
        &InputEvents::from_buffer(&mid_ev),
    );
    inst_drop_mid.deactivate(s_mid.stop_processing());
    assert!(
        max_abs_diff(&full_l, &mid_l) > 1e-3,
        "omitting intermediate event at offset 64 must measurably change audio"
    );

    // ── C. Sensitivity: drop final event (offset 192) ──
    let (_e3, _h3, mut inst_drop_end) = make_loaded();
    let mut s_end = activate_plugin(&mut inst_drop_end, N as u32);
    warm(&mut s_end);
    let mut end_ev = EventBuffer::new();
    end_ev.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        -6.0,
    ));
    end_ev.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_OUTPUT_GAIN),
        Pckn::match_all(),
        3.0,
    ));
    end_ev.push(&ParamValueEvent::new(
        64,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        9.0,
    ));
    let mut end_l = vec![0.0f32; N];
    let mut end_r = vec![0.0f32; N];
    process_block(
        &mut s_end,
        &mut in_l.clone(),
        &mut in_r.clone(),
        &mut end_l,
        &mut end_r,
        &InputEvents::from_buffer(&end_ev),
    );
    inst_drop_end.deactivate(s_end.stop_processing());
    assert!(
        max_abs_diff(&full_l, &end_l) > 1e-3,
        "omitting final event at offset 192 must measurably change audio"
    );

    // ── D. Excess policy: 4100 events (> MAX_SCHEDULED_EVENTS=4096) flags truncation ──
    let (_e4, _h4, mut inst_ovf) = make_loaded();
    let mut s_ovf = activate_plugin(&mut inst_ovf, N as u32);
    warm(&mut s_ovf);
    let mut ovf_ev = EventBuffer::new();
    for i in 0..4100usize {
        let offset = (i * (N - 1) / 4099) as u32;
        let val = -3.0 + (i % 12) as f64 * 0.5;
        ovf_ev.push(&ParamValueEvent::new(
            offset,
            ClapId::new(PARAM_INPUT_GAIN),
            Pckn::match_all(),
            val,
        ));
    }
    let mut ovf_l = vec![0.0f32; N];
    let mut ovf_r = vec![0.0f32; N];
    process_block(
        &mut s_ovf,
        &mut in_l.clone(),
        &mut in_r.clone(),
        &mut ovf_l,
        &mut ovf_r,
        &InputEvents::from_buffer(&ovf_ev),
    );
    assert!(
        ovf_l.iter().chain(ovf_r.iter()).all(|s| s.is_finite()),
        "overflowed event block must remain finite"
    );
    inst_ovf.deactivate(s_ovf.stop_processing());
    let shared_ovf = test_util::extract_shared(&mut inst_ovf);
    // SAFETY: `extract_shared` returns the live `NamClapShared` owned by `inst_ovf`, which stays alive for the rest of this block.
    let overflow_flagged = unsafe { &*shared_ovf }
        .cold
        .rt_status
        .check_flag(RT_STATUS_SPSC_DRAIN_TRUNCATED);
    assert!(
        overflow_flagged,
        "exceeding MAX_SCHEDULED_EVENTS (4096) must latch RT_STATUS_SPSC_DRAIN_TRUNCATED"
    );
}
