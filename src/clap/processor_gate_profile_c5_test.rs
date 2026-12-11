// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Host blocks longer than `MAX_RESAMP_BUF` with gate-profile automation (sprint C5.1, A8).
//!
//! Automation splits the host block at every event that needs a boundary, so the overflow chunker
//! only runs on stretches longer than the trigger/resampler capacity without such events. The
//! timeline below places a threshold event exactly on the first `MAX_RESAMP_BUF` edge and a profile
//! release inside the third chunk, so the chunker runs over `[MAX_RESAMP_BUF, PROFILE_OFF_FRAME)`.
//! The same timeline delivered as short blocks must produce the same samples after the stereo
//! start-up window: no truncation of the gate trigger or of the streaming resampler, and no
//! duplicated or dropped tail.

use crate::clap::extensions::params::{
    PARAM_GATE_ACTIVE, PARAM_GATE_MODE, PARAM_GATE_PROFILE, PARAM_GATE_THRESH,
};
use crate::clap::test_util::{self, TempCleanupGuard, TestHost};
use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use clack_host::prelude::*;
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
use std::path::Path;

const SAMPLE_RATE: f64 = 48_000.0;
const PARTITION_BLOCK: usize = 256;
const LONG_BLOCK: usize = 2 * MAX_RESAMP_BUF + 777;
const ENVELOPE_PERIOD: usize = 3_000;
const STARTUP_FRAMES: usize = 2_048;

type Event = (usize, u32, f64);

const PROFILE_OFF_FRAME: usize = 2 * MAX_RESAMP_BUF + 300;

const TIMELINE: &[Event] = &[
    (0, PARAM_GATE_MODE, 1.0),
    (0, PARAM_GATE_THRESH, -70.0),
    (0, PARAM_GATE_ACTIVE, 1.0),
    (0, PARAM_GATE_PROFILE, 1.0),
    (MAX_RESAMP_BUF, PARAM_GATE_THRESH, -66.0),
    (PROFILE_OFF_FRAME, PARAM_GATE_PROFILE, 0.0),
];

fn input(total: usize) -> Vec<f32> {
    (0..total)
        .map(|i| {
            let envelope = if (i / ENVELOPE_PERIOD).is_multiple_of(2) {
                0.2
            } else {
                5e-4
            };
            envelope * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / SAMPLE_RATE).sin() as f32
        })
        .collect()
}

struct Session {
    started: StartedPluginAudioProcessor<TestHost>,
    _instance: PluginInstance<TestHost>,
    _host_info: HostInfo,
    _entry: PluginEntry,
}

fn activate(model: &Path, max_frames: usize) -> Session {
    let (entry, host_info, mut instance) = test_util::make_test_plugin();
    let params = test_util::make_default_params(Some(model.to_path_buf()));
    test_util::load_plugin_state(&mut instance, &params);
    let shared_ptr = test_util::extract_shared(&mut instance);
    // SAFETY: `extract_shared` points into the live `instance`, which stays borrowed for the whole drain and is not moved afterwards.
    let shared = unsafe { &*shared_ptr };
    test_util::drain_async_model_loading(&mut instance, shared);
    let audio = PluginAudioConfiguration {
        sample_rate: SAMPLE_RATE,
        min_frames_count: 1,
        max_frames_count: max_frames as u32,
    };
    let stopped = instance.activate(|_, _| (), audio).expect("activate");
    let started = stopped.start_processing().expect("start_processing");
    Session {
        started,
        _instance: instance,
        _host_info: host_info,
        _entry: entry,
    }
}

fn process_slice(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    x: &[f32],
    start: usize,
    out_l: &mut [f32],
    out_r: &mut [f32],
) {
    let n = x.len();
    let mut event_buffer = EventBuffer::new();
    for &(time, id, value) in TIMELINE {
        if time >= start && time < start + n {
            event_buffer.push(&ParamValueEvent::new(
                (time - start) as u32,
                ClapId::new(id),
                Pckn::match_all(),
                value,
            ));
        }
    }
    let input_events = InputEvents::from_buffer(&event_buffer);
    let mut in_l = x.to_vec();
    let mut in_r = x.to_vec();
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut out_events_buffer = EventBuffer::new();
    let input_channels = [in_l.as_mut_slice(), in_r.as_mut_slice()];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.into_iter().map(InputChannel::constant),
        ),
    }]);
    let output_channels = [out_l, out_r];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);
    let mut out_events = OutputEvents::from_buffer(&mut out_events_buffer);
    started
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut out_events,
            None,
            None,
        )
        .expect("process");
}

fn render_timeline(model: &Path, block_len: usize) -> (Vec<f32>, Vec<f32>) {
    let x = input(LONG_BLOCK);
    let mut session = activate(model, LONG_BLOCK);
    let mut out_l = vec![0.0f32; LONG_BLOCK];
    let mut out_r = vec![0.0f32; LONG_BLOCK];
    let mut start = 0;
    while start < LONG_BLOCK {
        let n = block_len.min(LONG_BLOCK - start);
        process_slice(
            &mut session.started,
            &x[start..start + n],
            start,
            &mut out_l[start..start + n],
            &mut out_r[start..start + n],
        );
        start += n;
    }
    (out_l, out_r)
}

fn max_abs_diff(a: &[f32], b: &[f32], from: usize) -> f32 {
    a[from..]
        .iter()
        .zip(&b[from..])
        .map(|(x, y)| (x - y).abs())
        .fold(0.0f32, f32::max)
}

fn rms(a: &[f32]) -> f32 {
    (a.iter().map(|x| x * x).sum::<f32>() / a.len() as f32).sqrt()
}

fn fixture_model_44k() -> (std::path::PathBuf, TempCleanupGuard) {
    let model_src = test_util::model_path("lstm.nam");
    assert!(model_src.exists(), "lstm.nam fixture missing");
    let model = test_util::write_model_with_rate(&model_src, 44_100);
    let guard = TempCleanupGuard::new(model.clone());
    (model, guard)
}

#[test]
fn c5_chunked_block_above_max_resamp_preserves_timeline_after_startup() {
    let (model, _guard) = fixture_model_44k();
    let (long_l, long_r) = render_timeline(&model, LONG_BLOCK);
    let (short_l, short_r) = render_timeline(&model, PARTITION_BLOCK);

    assert!(
        long_l.iter().chain(&long_r).all(|v| v.is_finite()),
        "non-finite sample in chunked output"
    );
    let tail_rms = rms(&long_l[2 * MAX_RESAMP_BUF..]);
    assert!(
        tail_rms > 1e-6,
        "third chunk must carry processed audio (tail rms={tail_rms:e})"
    );

    let diff_l = max_abs_diff(&long_l, &short_l, 0);
    let diff_r = max_abs_diff(&long_r, &short_r, STARTUP_FRAMES);
    eprintln!(
        "C5 A8: LONG_BLOCK={LONG_BLOCK} PARTITION_BLOCK={PARTITION_BLOCK} max|dL|={diff_l:e} max|dR|[{STARTUP_FRAMES}..]={diff_r:e} tail_rms={tail_rms:e}"
    );
    assert_eq!(
        diff_l, 0.0,
        "left channel: chunked block must match the short-block timeline bit for bit"
    );
    assert_eq!(
        diff_r, 0.0,
        "right channel after the start-up window must match the short-block timeline bit for bit"
    );
}

#[test]
fn repro_a8_partitioned_stereo_startup_right_equals_left() {
    let (model, _guard) = fixture_model_44k();
    let (short_l, short_r) = render_timeline(&model, PARTITION_BLOCK);
    let diff = max_abs_diff(&short_l, &short_r, 0);
    assert_eq!(
        diff, 0.0,
        "dual-mono input through a 1-to-1 model must keep R equal to L from the first frame"
    );
}
