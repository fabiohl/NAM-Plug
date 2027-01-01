// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Product integration matrix exercising real neural inference (`lstm.nam` +
//! 1→2 neural cabinet `linear_1x2.nam`) strictly through the public CLAP ABI.
//!
//! Covers:
//! - Sample rates `8_000..=384_000` Hz and block sizes `1..=16_384` frames
//!   (recording any explicitly refused extreme rather than assuming support).
//! - Null transport, in-place processing, sample-accurate automation, and
//!   reset / reactivation cycles.
//! - Sensitivity controls against bypassed and empty (model-free) instances so
//!   silenced wet output or dropped inference cannot pass vacuously.
//! - `PARAM_IR_LEVEL_POLICY` changed inside `process()` notifies the host via
//!   `request_callback()`.
//! - Bounded activation rejection at `(4721 Hz, model 48 kHz, block 7249)`
//!   (`MAX_MODEL_CAP = 65536`) without crash, followed by clean recovery.

use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use clack_extensions::state::PluginState;
use clack_host::prelude::*;
use nam_plug::clap::extensions::params::{
    PARAM_BYPASS, PARAM_DC_BLOCKER, PARAM_INPUT_GAIN, PARAM_IR_LEVEL_POLICY, PARAM_OUTPUT_GAIN,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct TestHostShared {
    restart_called: Arc<AtomicBool>,
    callback_called: Arc<AtomicBool>,
}

impl<'a> SharedHandler<'a> for TestHostShared {
    fn request_restart(&self) {
        self.restart_called.store(true, Ordering::Relaxed);
    }
    fn request_process(&self) {}
    fn request_callback(&self) {
        self.callback_called.store(true, Ordering::Relaxed);
    }
}

struct TestHost;
impl HostHandlers for TestHost {
    type Shared<'a> = TestHostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

fn create_plugin_instance() -> (PluginInstance<TestHost>, Arc<AtomicBool>, Arc<AtomicBool>) {
    let artifact = super::artifact_validator::TestedArtifact::resolve_and_hash();
    // SAFETY: `PluginEntry::load` dynamically loads the freshly built CLAP
    // artifact validated by `artifact_validator`; the entry stays owned by the
    // returned `PluginInstance` lifetime in this test.
    let entry = unsafe {
        PluginEntry::load(&artifact.path).expect("Failed to load plugin entry from build artifact")
    };
    let host_info = HostInfo::new(
        "NAM-Plug-Matrix-Test",
        "NAM",
        "https://github.com/fabiohl/NAM-Plug",
        "0.1.0",
    )
    .expect("HostInfo");
    let restart_called = Arc::new(AtomicBool::new(false));
    let callback_called = Arc::new(AtomicBool::new(false));
    let restart_clone = Arc::clone(&restart_called);
    let callback_clone = Arc::clone(&callback_called);

    let instance = PluginInstance::<TestHost>::new(
        move |_| TestHostShared {
            restart_called: Arc::clone(&restart_clone),
            callback_called: Arc::clone(&callback_clone),
        },
        |_| (),
        &entry,
        c"br.eti.fabiolima.nam-plug",
        &host_info,
    )
    .expect("Failed to instantiate plugin");
    (instance, restart_called, callback_called)
}

fn load_model_and_cab_state(
    instance: &mut PluginInstance<TestHost>,
    model_path: Option<&std::path::Path>,
    cab_path: Option<&std::path::Path>,
    bypass: bool,
) {
    let model_hash = model_path.and_then(nam_plug::clap::test_util::asset_hash);
    let cab_hash = cab_path.and_then(nam_plug::clap::test_util::asset_hash);
    let cab_kind = cab_path.map(|_| "nam-model");

    let envelope = serde_json::json!({
        "version": 4,
        "params": {
            "input_gain_db": 0.0,
            "output_gain_db": 0.0,
            "gate_threshold_db": -90.0,
            "model_path": model_path.map(|p| p.to_string_lossy().into_owned()),
            "model_hash": model_hash,
            "ir_path": cab_path.map(|p| p.to_string_lossy().into_owned()),
            "ir_hash": cab_hash,
            "bypass": bypass,
        },
        "ir_level_policy": "loudness-normalized",
        "cab_bypass": false,
        "cab_kind": cab_kind,
        "dc_blocker": true,
        "gate_active": false,
        "output_limit": "Off",
        "gate_profile": false,
    });
    let bytes = serde_json::to_vec(&envelope).expect("serialize v4 envelope");
    let state_ext = instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("PluginState extension not found");
    let handle = instance.plugin_handle();
    state_ext
        .load(&handle, &mut bytes.as_slice())
        .expect("state load should succeed");
}

fn fill_asymmetric_sine(l: &mut [f32], r: &mut [f32], sr: f64, phase_offset: usize) {
    for i in 0..l.len() {
        let t = (phase_offset + i) as f64 / sr;
        l[i] = 0.4 * (2.0 * std::f64::consts::PI * 220.0 * t).sin() as f32;
        r[i] = 0.3 * (2.0 * std::f64::consts::PI * 330.0 * t).sin() as f32;
    }
}

fn rms_f64(buf: &[f32]) -> f64 {
    if buf.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = buf.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    (sum_sq / buf.len() as f64).sqrt()
}

fn process_out_of_place(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    in_l: &[f32],
    in_r: &[f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    events: &InputEvents<'_>,
) {
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut il = in_l.to_vec();
    let mut ir = in_r.to_vec();
    let in_ch = [il.as_mut_slice(), ir.as_mut_slice()];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            in_ch.into_iter().map(InputChannel::constant),
        ),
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

fn process_in_place(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    buf_l: &mut [f32],
    buf_r: &mut [f32],
) {
    let n = buf_l.len();
    assert_eq!(n, buf_r.len());
    let mut ch_ptrs = [buf_l.as_mut_ptr(), buf_r.as_mut_ptr()];
    let mut in_buf = clap_sys::audio_buffer::clap_audio_buffer {
        data32: ch_ptrs.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let mut out_buf = clap_sys::audio_buffer::clap_audio_buffer {
        data32: ch_ptrs.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let empty_in_events = InputEvents::empty();
    let mut out_ev_buf = EventBuffer::new();
    let mut out_ev = OutputEvents::from_buffer(&mut out_ev_buf);
    let clap_proc = clap_sys::process::clap_process {
        steady_time: -1,
        frames_count: n as u32,
        transport: std::ptr::null(),
        audio_inputs: &mut in_buf,
        audio_inputs_count: 1,
        audio_outputs: &mut out_buf,
        audio_outputs_count: 1,
        in_events: empty_in_events.as_raw(),
        out_events: out_ev.as_raw(),
    };
    // SAFETY: `raw_plugin` is the live started plugin handle owned by
    // `started`; `audio_inputs` and `audio_outputs` share `ch_ptrs` per the
    // CLAP in-place contract without forming aliased Rust `&mut` references.
    let status = unsafe {
        let raw_plugin = started.plugin_handle().as_raw_ptr();
        let process_fn = (*raw_plugin).process.expect("process fn missing");
        process_fn(raw_plugin, &clap_proc)
    };
    assert_ne!(
        status,
        clap_sys::process::CLAP_PROCESS_ERROR,
        "in-place process() with null transport returned CLAP_PROCESS_ERROR"
    );
}

#[test]
fn t10_1_real_model_and_cab_1to2_abi_matrix() {
    let model = crate::common::fixtures::model_path("lstm.nam");
    let cab = crate::common::fixtures::model_path("linear_1x2.nam");
    assert!(model.exists(), "lstm.nam fixture missing");
    assert!(cab.exists(), "linear_1x2.nam fixture missing");

    // ── 1. Sample-rate matrix (8 kHz .. 384 kHz) ──
    let mut accepted_rates = Vec::new();
    let mut refused_rates = Vec::new();
    for &sr in &[
        8_000.0, 22_050.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0, 384_000.0,
    ] {
        let (mut instance, _, _) = create_plugin_instance();
        load_model_and_cab_state(&mut instance, Some(&model), Some(&cab), false);
        let cfg = PluginAudioConfiguration {
            sample_rate: sr,
            min_frames_count: 1,
            max_frames_count: 256,
        };
        let Ok(stopped) = instance.activate(|_, _| (), cfg) else {
            refused_rates.push(sr);
            continue;
        };
        let mut started = stopped.start_processing().expect("start_processing");
        let n = 256usize;
        let mut in_l = vec![0.0f32; n];
        let mut in_r = vec![0.0f32; n];
        let mut out_l = vec![f32::NAN; n];
        let mut out_r = vec![f32::NAN; n];
        for blk in 0..8 {
            fill_asymmetric_sine(&mut in_l, &mut in_r, sr, blk * n);
            process_out_of_place(
                &mut started,
                &in_l,
                &in_r,
                &mut out_l,
                &mut out_r,
                &InputEvents::empty(),
            );
            assert!(
                out_l.iter().chain(out_r.iter()).all(|s| s.is_finite()),
                "non-finite output at sr={sr} blk={blk}"
            );
        }
        let rms_l = rms_f64(&out_l);
        let rms_r = rms_f64(&out_r);
        assert!(
            rms_l > 1e-4 && rms_r > 1e-4,
            "silent output at sr={sr}: rms_l={rms_l:.6} rms_r={rms_r:.6}"
        );
        instance.deactivate(started.stop_processing());
        accepted_rates.push(sr);
    }
    assert!(
        accepted_rates.contains(&44_100.0)
            && accepted_rates.contains(&48_000.0)
            && accepted_rates.contains(&96_000.0),
        "core rates must be accepted: accepted={accepted_rates:?} refused={refused_rates:?}"
    );
    if !refused_rates.is_empty() {
        eprintln!("T10.1 explicitly refused sample rates: {refused_rates:?}");
    }

    // ── 2. Block-size matrix (1 .. 16384 frames at 48 kHz) ──
    let mut accepted_blocks = Vec::new();
    let mut refused_blocks = Vec::new();
    for &blk_sz in &[1u32, 64, 256, 512, 4_096, 8_192, 16_384] {
        let (mut instance, _, _) = create_plugin_instance();
        load_model_and_cab_state(&mut instance, Some(&model), Some(&cab), false);
        let cfg = PluginAudioConfiguration {
            sample_rate: 48_000.0,
            min_frames_count: 1,
            max_frames_count: blk_sz,
        };
        let Ok(stopped) = instance.activate(|_, _| (), cfg) else {
            refused_blocks.push(blk_sz);
            continue;
        };
        let mut started = stopped.start_processing().expect("start_processing");
        let n = blk_sz as usize;
        let mut in_l = vec![0.0f32; n];
        let mut in_r = vec![0.0f32; n];
        let mut out_l = vec![f32::NAN; n];
        let mut out_r = vec![f32::NAN; n];
        let warm_blocks = if n >= 256 { 2 } else { 16 };
        for blk in 0..warm_blocks {
            fill_asymmetric_sine(&mut in_l, &mut in_r, 48_000.0, blk * n);
            process_out_of_place(
                &mut started,
                &in_l,
                &in_r,
                &mut out_l,
                &mut out_r,
                &InputEvents::empty(),
            );
            assert!(
                out_l.iter().chain(out_r.iter()).all(|s| s.is_finite()),
                "non-finite output at block={blk_sz} blk={blk}"
            );
        }
        assert!(
            rms_f64(&out_l) > 1e-4 && rms_f64(&out_r) > 1e-4,
            "silent output at block={blk_sz}"
        );
        instance.deactivate(started.stop_processing());
        accepted_blocks.push(blk_sz);
    }
    assert!(
        accepted_blocks.contains(&64)
            && accepted_blocks.contains(&256)
            && accepted_blocks.contains(&8_192),
        "core block sizes must be accepted: accepted={accepted_blocks:?} refused={refused_blocks:?}"
    );
    if !refused_blocks.is_empty() {
        eprintln!("T10.1 explicitly refused block sizes: {refused_blocks:?}");
    }

    // ── 3. In-place, sample-accurate automation, conditioning toggles, IR policy callback, reset/reactivation & sensitivity ──
    let (mut wet_inst, _, callback_called) = create_plugin_instance();
    load_model_and_cab_state(&mut wet_inst, Some(&model), Some(&cab), false);
    let cfg = PluginAudioConfiguration {
        sample_rate: 48_000.0,
        min_frames_count: 1,
        max_frames_count: 256,
    };
    let mut started = wet_inst
        .activate(|_, _| (), cfg)
        .expect("activate wet")
        .start_processing()
        .expect("start wet");

    let n = 256usize;
    let mut in_l = vec![0.0f32; n];
    let mut in_r = vec![0.0f32; n];
    let mut wet_l = vec![0.0f32; n];
    let mut wet_r = vec![0.0f32; n];
    for blk in 0..8 {
        fill_asymmetric_sine(&mut in_l, &mut in_r, 48_000.0, blk * n);
        process_out_of_place(
            &mut started,
            &in_l,
            &in_r,
            &mut wet_l,
            &mut wet_r,
            &InputEvents::empty(),
        );
    }
    let steady_wet_l = wet_l.clone();

    // In-place run must stay finite and non-trivial.
    let mut ip_l = in_l.clone();
    let mut ip_r = in_r.clone();
    process_in_place(&mut started, &mut ip_l, &mut ip_r);
    assert!(
        ip_l.iter().chain(ip_r.iter()).all(|s| s.is_finite()),
        "in-place output must be finite"
    );
    assert!(rms_f64(&ip_l) > 1e-4, "in-place output must be non-silent");

    // Mid-block automation + two DC_BLOCKER toggles + IR policy change inside process().
    let mut ev_buf = EventBuffer::new();
    ev_buf.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_DC_BLOCKER),
        Pckn::match_all(),
        0.0,
    ));
    ev_buf.push(&ParamValueEvent::new(
        64,
        ClapId::new(PARAM_INPUT_GAIN),
        Pckn::match_all(),
        6.0,
    ));
    ev_buf.push(&ParamValueEvent::new(
        128,
        ClapId::new(PARAM_OUTPUT_GAIN),
        Pckn::match_all(),
        -3.0,
    ));
    ev_buf.push(&ParamValueEvent::new(
        192,
        ClapId::new(PARAM_DC_BLOCKER),
        Pckn::match_all(),
        1.0,
    ));
    ev_buf.push(&ParamValueEvent::new(
        192,
        ClapId::new(PARAM_IR_LEVEL_POLICY),
        Pckn::match_all(),
        2.0, // Preserved (distinct from LoudnessNormalized = 0)
    ));
    let events = InputEvents::from_buffer(&ev_buf);
    process_out_of_place(&mut started, &in_l, &in_r, &mut wet_l, &mut wet_r, &events);
    assert!(
        wet_l.iter().chain(wet_r.iter()).all(|s| s.is_finite()),
        "automated block must produce finite output"
    );
    assert!(
        callback_called.load(Ordering::Relaxed),
        "PARAM_IR_LEVEL_POLICY change in process() must trigger host request_callback()"
    );

    // Reset + stop/start reactivation cycle.
    started.reset();
    let stopped = started.stop_processing();
    let mut started = stopped.start_processing().expect("restart processing");
    process_out_of_place(
        &mut started,
        &in_l,
        &in_r,
        &mut wet_l,
        &mut wet_r,
        &InputEvents::empty(),
    );
    assert!(
        wet_l.iter().chain(wet_r.iter()).all(|s| s.is_finite()),
        "post-reset/restart output must be finite"
    );

    // Measure bypassed and empty (no-model) sensitivity references on the same signal.
    let mut bypass_ev_buf = EventBuffer::new();
    bypass_ev_buf.push(&ParamValueEvent::new(
        0,
        ClapId::new(PARAM_BYPASS),
        Pckn::match_all(),
        1.0,
    ));
    let mut bypass_l = vec![0.0f32; n];
    let mut bypass_r = vec![0.0f32; n];
    let bypass_ev = InputEvents::from_buffer(&bypass_ev_buf);
    let empty_ev = InputEvents::empty();
    for blk in 0..8 {
        fill_asymmetric_sine(&mut in_l, &mut in_r, 48_000.0, blk * n);
        process_out_of_place(
            &mut started,
            &in_l,
            &in_r,
            &mut bypass_l,
            &mut bypass_r,
            if blk == 0 { &bypass_ev } else { &empty_ev },
        );
    }
    wet_inst.deactivate(started.stop_processing());

    let (mut empty_inst, _, _) = create_plugin_instance();
    load_model_and_cab_state(&mut empty_inst, None, None, false);
    let mut empty_started = empty_inst
        .activate(|_, _| (), cfg)
        .expect("activate empty")
        .start_processing()
        .expect("start empty");
    let mut empty_l = vec![0.0f32; n];
    let mut empty_r = vec![0.0f32; n];
    for blk in 0..8 {
        fill_asymmetric_sine(&mut in_l, &mut in_r, 48_000.0, blk * n);
        process_out_of_place(
            &mut empty_started,
            &in_l,
            &in_r,
            &mut empty_l,
            &mut empty_r,
            &InputEvents::empty(),
        );
    }
    empty_inst.deactivate(empty_started.stop_processing());

    let diff_vs_bypass: f32 = steady_wet_l
        .iter()
        .zip(bypass_l.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    let diff_vs_empty: f32 = steady_wet_l
        .iter()
        .zip(empty_l.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    assert!(
        diff_vs_bypass > 1e-3,
        "real model+cab output must differ from bypass (max_diff={diff_vs_bypass:.6})"
    );
    assert!(
        diff_vs_empty > 1e-3,
        "real model+cab output must differ from empty instance (max_diff={diff_vs_empty:.6})"
    );
}

#[test]
fn t10_1_v64_extreme_rate_block_fails_cleanly_without_crash() {
    let model = crate::common::fixtures::model_path("lstm.nam");
    assert!(model.exists(), "lstm.nam fixture missing");

    let (mut instance, _, _) = create_plugin_instance();
    load_model_and_cab_state(&mut instance, Some(&model), None, false);

    // Host 4721 Hz / model 48 kHz / block 7249 exceeds MAX_MODEL_CAP (65536).
    let extreme = PluginAudioConfiguration {
        sample_rate: 4_721.0,
        min_frames_count: 1,
        max_frames_count: 7_249,
    };
    let extreme_res = instance.activate(|_, _| (), extreme);
    assert!(
        extreme_res.is_err(),
        "extreme config exceeding MAX_MODEL_CAP must fail activate() cleanly"
    );

    // Plugin instance must remain usable for a subsequent supported activation.
    let valid = PluginAudioConfiguration {
        sample_rate: 48_000.0,
        min_frames_count: 1,
        max_frames_count: 256,
    };
    let stopped = instance
        .activate(|_, _| (), valid)
        .expect("plugin must recover cleanly on valid activate() after V64 rejection");
    let mut started = stopped.start_processing().expect("start_processing");
    let mut in_l = vec![0.0f32; 256];
    let mut in_r = vec![0.0f32; 256];
    let mut out_l = vec![0.0f32; 256];
    let mut out_r = vec![0.0f32; 256];
    fill_asymmetric_sine(&mut in_l, &mut in_r, 48_000.0, 0);
    process_out_of_place(
        &mut started,
        &in_l,
        &in_r,
        &mut out_l,
        &mut out_r,
        &InputEvents::empty(),
    );
    assert!(out_l.iter().chain(out_r.iter()).all(|s| s.is_finite()));
    instance.deactivate(started.stop_processing());
}
