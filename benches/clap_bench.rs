// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

mod common;

use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
use clack_extensions::state::PluginState;
use clack_host::prelude::*;
use criterion::measurement::WallTime;
use criterion::{BenchmarkGroup, Criterion, Throughput, criterion_group, criterion_main};
use nam_plug::clap::extensions::params::{PARAM_BYPASS, PARAM_CAB_BYPASS, PARAM_INPUT_GAIN};
use nam_plug::clap::plugin::NamClapPlugin;
use nam_plug::clap::plugin::shared::{CONFIG_ID_MONO, CONFIG_ID_STEREO};
use nam_plug::clap::test_util::{TempCleanupGuard, asset_hash};
use neural_amp_modeler_rs::common::params::{ProcessingParams, RtProcessingParams};
use std::hint::black_box;

const SAMPLE_RATE: f64 = 48_000.0;
const MICRO_BATCH: usize = 64;
const BLOCK_SIZE: usize = 64;
const SPSC_UPDATE_BURST: usize = 64;
const SPSC_PREFLIGHT_CYCLES: usize = 64;

struct BenchHostShared;

impl SharedHandler<'_> for BenchHostShared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

struct BenchHost;

impl HostHandlers for BenchHost {
    type Shared<'a> = BenchHostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

struct BenchAudio {
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    output_events: EventBuffer,
}

impl BenchAudio {
    fn new(in_l: Vec<f32>, in_r: Vec<f32>) -> Self {
        let block_size = in_l.len();
        assert_eq!(in_r.len(), block_size);
        Self {
            in_l,
            in_r,
            out_l: vec![0.0; block_size],
            out_r: vec![0.0; block_size],
            input_ports: AudioPorts::with_capacity(2, 1),
            output_ports: AudioPorts::with_capacity(2, 1),
            output_events: EventBuffer::with_capacity(10),
        }
    }

    fn stereo_sine(block_size: usize) -> Self {
        let (in_l, in_r) = common::generate_stereo_sine_440hz(block_size);
        Self::new(in_l, in_r)
    }

    fn process(
        &mut self,
        started: &mut StartedPluginAudioProcessor<BenchHost>,
        input_events_buffer: &EventBuffer,
    ) -> ProcessStatus {
        let input_events = InputEvents::from_buffer(input_events_buffer);
        let mut output_events = OutputEvents::from_buffer(&mut self.output_events);
        let mut input_channels = [self.in_l.as_mut_slice(), self.in_r.as_mut_slice()];
        let input_audio = self.input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_channels.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let output_channels = [self.out_l.as_mut_slice(), self.out_r.as_mut_slice()];
        let mut output_audio = self.output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
        }]);
        started
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                None,
                None,
            )
            .expect("CLAP process failed")
    }
}

fn create_and_activate_bench_plugin(
    block_size: usize,
    params: &ProcessingParams,
    port_config: u32,
) -> (
    PluginInstance<BenchHost>,
    StoppedPluginAudioProcessor<BenchHost>,
) {
    let entry =
        PluginEntry::load_from_clack::<clack_plugin::entry::SinglePluginEntry<NamClapPlugin>>(
            c"/bench",
        )
        .expect("Failed to load PluginEntry");
    let host_info = HostInfo::new(
        "NAM-Plug Bench Host",
        "NAM-Plug",
        "https://github.com/fabiohl/NAM-Plug",
        "0.1.0",
    )
    .expect("Failed to create host info");
    let mut plugin_instance = PluginInstance::<BenchHost>::new(
        |_| BenchHostShared,
        |_| (),
        &entry,
        c"br.eti.fabiolima.nam-plug",
        &host_info,
    )
    .expect("Failed to create plugin instance");

    let handle = plugin_instance.plugin_handle();
    if let Some(config_ext) = handle.get_extension::<PluginAudioPortsConfig>() {
        config_ext
            .select(&handle, ClapId::new(port_config))
            .expect("Failed to select audio port configuration");
    }

    let state_ext = plugin_instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("State extension not found");
    let state_bytes = serde_json::to_vec(params).expect("Failed to serialize ProcessingParams");
    let handle = plugin_instance.plugin_handle();
    state_ext
        .load(&handle, &mut state_bytes.as_slice())
        .expect("Failed to load plugin state");
    if params.model_path.is_some() {
        nam_plug::clap::test_util::bench_drain_async_model_loading(&mut plugin_instance);
    }

    let audio_config = PluginAudioConfiguration {
        sample_rate: SAMPLE_RATE,
        min_frames_count: block_size as u32,
        max_frames_count: block_size as u32,
    };
    let stopped_processor = plugin_instance
        .activate(|_, _| (), audio_config)
        .expect("Failed to activate plugin");
    (plugin_instance, stopped_processor)
}

fn model_params(filename: &str) -> ProcessingParams {
    let path = common::model_path(filename);
    assert!(
        path.exists(),
        "Mandatory fixture '{}' missing",
        path.display()
    );
    let mut params = ProcessingParams::default();
    params.model_path = Some(path.clone());
    params.model_hash = asset_hash(&path);
    params
}

fn make_param_events(block_size: usize, count: usize, param_id: u32) -> EventBuffer {
    let mut events = EventBuffer::new();
    for index in 0..count {
        let time = index * block_size / count;
        let value = (index % 13) as f64 - 6.0;
        events.push(&ParamValueEvent::new(
            time as u32,
            ClapId::new(param_id),
            Pckn::match_all(),
            value,
        ));
    }
    events
}

fn single_param_event(param_id: u32, value: f64) -> EventBuffer {
    let mut events = EventBuffer::new();
    events.push(&ParamValueEvent::new(
        0,
        ClapId::new(param_id),
        Pckn::match_all(),
        value,
    ));
    events
}

fn assert_output_finite(audio: &BenchAudio, name: &str) {
    assert!(
        audio
            .out_l
            .iter()
            .chain(&audio.out_r)
            .all(|sample| sample.is_finite()),
        "{name}: output contains a non-finite sample"
    );
}

fn assert_stereo_distinct(audio: &BenchAudio, name: &str) {
    assert!(
        audio
            .out_l
            .iter()
            .zip(&audio.out_r)
            .any(|(left, right)| (left - right).abs() > f32::EPSILON),
        "{name}: dual-mono output collapsed to identical channels: left={:?}, right={:?}",
        &audio.out_l[..4],
        &audio.out_r[..4]
    );
}

fn preflight(
    started: &mut StartedPluginAudioProcessor<BenchHost>,
    audio: &mut BenchAudio,
    events: &EventBuffer,
    name: &str,
    stereo: bool,
) {
    audio.out_l.fill(f32::NAN);
    audio.out_r.fill(f32::NAN);
    black_box(audio.process(started, events));
    assert_output_finite(audio, name);
    if stereo {
        assert_stereo_distinct(audio, name);
    }
}

fn warmup_model(started: &mut StartedPluginAudioProcessor<BenchHost>, audio: &mut BenchAudio) {
    let empty_events = EventBuffer::new();
    for _ in 0..64 {
        black_box(audio.process(started, &empty_events));
    }
}

fn bench_block(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    started: &mut StartedPluginAudioProcessor<BenchHost>,
    audio: &mut BenchAudio,
    events: &EventBuffer,
    stereo: bool,
) {
    preflight(started, audio, events, name, stereo);
    group.throughput(Throughput::Elements(audio.in_l.len() as u64));
    group.bench_function(name, |b| {
        b.iter(|| black_box(audio.process(started, events)));
    });
}

fn bench_micro_batch(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    started: &mut StartedPluginAudioProcessor<BenchHost>,
    audio: &mut BenchAudio,
    events: &EventBuffer,
    stereo: bool,
) {
    preflight(started, audio, events, name, stereo);
    group.throughput(Throughput::Elements(
        (audio.in_l.len() * MICRO_BATCH) as u64,
    ));
    group.bench_function(name, |b| {
        b.iter(|| {
            for _ in 0..MICRO_BATCH {
                black_box(audio.process(started, events));
            }
        });
    });
}

fn bench_toggle_block(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &str,
    started: &mut StartedPluginAudioProcessor<BenchHost>,
    audio: &mut BenchAudio,
    first: &EventBuffer,
    second: &EventBuffer,
) {
    preflight(started, audio, first, name, true);
    preflight(started, audio, second, name, true);
    group.throughput(Throughput::Elements(audio.in_l.len() as u64));
    let mut use_first = true;
    group.bench_function(name, |b| {
        b.iter(|| {
            let events = if use_first { first } else { second };
            use_first = !use_first;
            black_box(audio.process(started, events));
        });
    });
}

fn copy_current(
    host_out_l: &mut [f32],
    host_out_r: &mut [f32],
    buf_out_l: &mut [f32],
    buf_out_r: &mut [f32],
    process_mono: bool,
) -> (f32, f32, f32, f32) {
    let n_out = host_out_l.len();
    let mut output_l = Some(host_out_l);
    let mut output_r = Some(host_out_r);
    nam_plug::clap::test_util::bench_copy_output_current(
        &mut output_l,
        &mut output_r,
        buf_out_l,
        buf_out_r,
        n_out,
        0,
        process_mono,
    )
}

fn bench_clap_overhead(c: &mut Criterion) {
    let mut group = c.benchmark_group("CLAP_Overhead");
    for block_size in [16usize, 64, 256] {
        let params = ProcessingParams::default();
        let (mut instance, stopped) =
            create_and_activate_bench_plugin(block_size, &params, CONFIG_ID_STEREO);
        let mut started = stopped
            .start_processing()
            .expect("Failed to start processing");
        let mut audio = BenchAudio::stereo_sine(block_size);
        let empty_events = EventBuffer::new();
        bench_micro_batch(
            &mut group,
            &format!("Passthrough/{block_size}_samp"),
            &mut started,
            &mut audio,
            &empty_events,
            true,
        );
        instance.deactivate(started.stop_processing());
    }

    let block_size = BLOCK_SIZE;
    let mut params = ProcessingParams::default();
    params.bypass = true;
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(block_size, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(block_size);
    let empty_events = EventBuffer::new();
    bench_micro_batch(
        &mut group,
        "Bypass/64_samp",
        &mut started,
        &mut audio,
        &empty_events,
        true,
    );
    instance.deactivate(started.stop_processing());

    for (name, process_mono) in [
        ("CopyAndMeter_Current/mono_64_samp", true),
        ("CopyAndMeter_Current/stereo_64_samp", false),
    ] {
        let (in_l, in_r) = common::generate_stereo_sine_440hz(BLOCK_SIZE);
        let mut buf_out_l = in_l;
        let mut buf_out_r = in_r;
        let mut host_out_l = vec![0.0; BLOCK_SIZE];
        let mut host_out_r = vec![0.0; BLOCK_SIZE];
        let preflight_result = copy_current(
            &mut host_out_l,
            &mut host_out_r,
            &mut buf_out_l,
            &mut buf_out_r,
            process_mono,
        );
        assert!(
            preflight_result.0.is_finite()
                && preflight_result.1.is_finite()
                && preflight_result.2.is_finite()
                && preflight_result.3.is_finite(),
            "{name}: copy/meter preflight returned non-finite metrics"
        );
        assert!(
            host_out_l
                .iter()
                .chain(&host_out_r)
                .all(|sample| sample.is_finite()),
            "{name}: copy/meter preflight output contains a non-finite sample"
        );
        if !process_mono {
            assert!(
                host_out_l
                    .iter()
                    .zip(&host_out_r)
                    .any(|(left, right)| (left - right).abs() > f32::EPSILON),
                "{name}: stereo copy/meter collapsed to identical channels"
            );
        }
        group.throughput(Throughput::Elements((BLOCK_SIZE * MICRO_BATCH) as u64));
        group.bench_function(name, |b| {
            b.iter(|| {
                for _ in 0..MICRO_BATCH {
                    black_box(copy_current(
                        &mut host_out_l,
                        &mut host_out_r,
                        &mut buf_out_l,
                        &mut buf_out_r,
                        process_mono,
                    ));
                }
            });
        });
    }
    group.finish();
}

fn bench_clap_events(c: &mut Criterion) {
    let mut group = c.benchmark_group("CLAP_Events");
    for block_size in [64usize, 256] {
        for (label, count) in [("16ev", 16usize), ("1per1ev", block_size), ("1024ev", 1024)] {
            let params = ProcessingParams::default();
            let (mut instance, stopped) =
                create_and_activate_bench_plugin(block_size, &params, CONFIG_ID_STEREO);
            let mut started = stopped
                .start_processing()
                .expect("Failed to start processing");
            let mut audio = BenchAudio::stereo_sine(block_size);
            let events = make_param_events(block_size, count, PARAM_INPUT_GAIN);
            bench_block(
                &mut group,
                &format!("Passthrough/{block_size}_samp_{label}"),
                &mut started,
                &mut audio,
                &events,
                true,
            );
            instance.deactivate(started.stop_processing());
        }
    }

    let params = model_params("lstm.nam");
    for (label, count) in [("16ev", 16usize), ("1per1ev", BLOCK_SIZE)] {
        let (mut instance, stopped) =
            create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
        let mut started = stopped
            .start_processing()
            .expect("Failed to start processing");
        let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
        let events = make_param_events(BLOCK_SIZE, count, PARAM_INPUT_GAIN);
        warmup_model(&mut started, &mut audio);
        bench_block(
            &mut group,
            &format!("LSTM_64_samp_{label}"),
            &mut started,
            &mut audio,
            &events,
            true,
        );
        instance.deactivate(started.stop_processing());
    }
    group.finish();
}

fn bench_clap_plugin_paths(c: &mut Criterion) {
    let mut group = c.benchmark_group("CLAP_PluginPaths");
    let params = ProcessingParams::default();
    let (mut mono_instance, mono_stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_MONO);
    let mut mono_started = mono_stopped
        .start_processing()
        .expect("Failed to start processing");
    let mono_signal = common::generate_sine_440hz(BLOCK_SIZE);
    let mut mono_audio = BenchAudio::new(mono_signal.clone(), mono_signal);
    let empty_events = EventBuffer::new();
    bench_block(
        &mut group,
        "Mono_vs_TrueDualMono/Mono_L_eq_R_64_samp",
        &mut mono_started,
        &mut mono_audio,
        &empty_events,
        false,
    );
    mono_instance.deactivate(mono_started.stop_processing());

    let (mut dual_instance, dual_stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut dual_started = dual_stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut dual_audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    bench_block(
        &mut group,
        "Mono_vs_TrueDualMono/DualMono_L_neq_R_64_samp",
        &mut dual_started,
        &mut dual_audio,
        &empty_events,
        true,
    );
    dual_instance.deactivate(dual_started.stop_processing());

    let params = model_params("lstm.nam");
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    warmup_model(&mut started, &mut audio);
    let bypass_on = single_param_event(PARAM_BYPASS, 1.0);
    let bypass_off = single_param_event(PARAM_BYPASS, 0.0);
    bench_toggle_block(
        &mut group,
        "Bypass_Crossfade_64_samp",
        &mut started,
        &mut audio,
        &bypass_on,
        &bypass_off,
    );
    instance.deactivate(started.stop_processing());

    let ir_path = common::create_bench_ir_wav(SAMPLE_RATE as u32);
    assert!(
        ir_path.exists(),
        "Bench IR WAV missing at {}",
        ir_path.display()
    );
    let _ir_cleanup = TempCleanupGuard::new(ir_path.clone());
    let mut params = model_params("lstm.nam");
    params.ir_path = Some(ir_path.clone());
    params.ir_hash = asset_hash(&ir_path);
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    warmup_model(&mut started, &mut audio);
    let cab_on = single_param_event(PARAM_CAB_BYPASS, 1.0);
    let cab_off = single_param_event(PARAM_CAB_BYPASS, 0.0);
    bench_toggle_block(
        &mut group,
        "CabBypass_Crossfade_WAV_64_samp",
        &mut started,
        &mut audio,
        &cab_on,
        &cab_off,
    );
    instance.deactivate(started.stop_processing());

    let cab_nam = common::model_path("lstm.nam");
    assert!(
        cab_nam.exists(),
        "Cabinet NAM fixture missing at {}",
        cab_nam.display()
    );
    let mut params = model_params("lstm.nam");
    params.ir_path = Some(cab_nam.clone());
    params.ir_hash = asset_hash(&cab_nam);
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    warmup_model(&mut started, &mut audio);
    bench_toggle_block(
        &mut group,
        "CabBypass_Crossfade_NAM_64_samp",
        &mut started,
        &mut audio,
        &cab_on,
        &cab_off,
    );
    instance.deactivate(started.stop_processing());

    let ir_path = common::create_bench_ir_wav(SAMPLE_RATE as u32);
    let _ir_cleanup = TempCleanupGuard::new(ir_path.clone());
    let mut params = model_params("lstm.nam");
    params.ir_path = Some(ir_path.clone());
    params.ir_hash = asset_hash(&ir_path);
    params.gate_threshold_db = -40.0;
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    warmup_model(&mut started, &mut audio);
    audio.in_l.fill(0.0);
    audio.in_r.fill(0.0);
    audio.in_l[0] = 1.0;
    audio.in_r[0] = -0.7;
    let empty_events = EventBuffer::new();
    let drain_blocks = 512 / BLOCK_SIZE;
    preflight(
        &mut started,
        &mut audio,
        &empty_events,
        "RingOut_GateClosed_IR_64_samp impulse",
        true,
    );
    let mut stalls = 0usize;
    let mut drain_energy = 0.0f32;
    audio.in_l.fill(0.0);
    audio.in_r.fill(0.0);
    for _ in 0..drain_blocks {
        audio.out_l.fill(f32::NAN);
        audio.out_r.fill(f32::NAN);
        black_box(audio.process(&mut started, &empty_events));
        assert_output_finite(&audio, "RingOut_GateClosed_IR_64_samp drain");
        assert_stereo_distinct(&audio, "RingOut_GateClosed_IR_64_samp drain");
        let block_energy = audio
            .out_l
            .iter()
            .chain(&audio.out_r)
            .map(|sample| sample * sample)
            .sum::<f32>();
        if block_energy <= 1e-9 {
            stalls += 1;
        }
        drain_energy += block_energy;
    }
    assert!(
        drain_energy > 1e-9,
        "RingOut drain produced no effective tail energy"
    );
    assert_eq!(stalls, 0, "RingOut preflight detected stalled drain blocks");
    group.throughput(Throughput::Elements(
        ((1 + drain_blocks) * BLOCK_SIZE) as u64,
    ));
    group.bench_function("RingOut_GateClosed_IR_64_samp", |b| {
        b.iter(|| {
            audio.in_l.fill(0.0);
            audio.in_r.fill(0.0);
            audio.in_l[0] = 1.0;
            audio.in_r[0] = -0.7;
            black_box(audio.process(&mut started, &empty_events));
            audio.in_l.fill(0.0);
            audio.in_r.fill(0.0);
            for _ in 0..drain_blocks {
                black_box(audio.process(&mut started, &empty_events));
            }
        });
    });
    instance.deactivate(started.stop_processing());

    let params = ProcessingParams::default();
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    let updates: Vec<RtProcessingParams> = (0..SPSC_UPDATE_BURST)
        .map(|index| RtProcessingParams::builder().with_input_gain_db(index as f32 * 0.1))
        .collect();
    for _ in 0..SPSC_PREFLIGHT_CYCLES {
        let (batches, sequence) =
            nam_plug::clap::test_util::bench_queue_coalesced_params(&mut instance, &updates);
        assert_eq!(batches, 1, "SPSC burst did not coalesce to one command");
        assert!(sequence > 0, "SPSC burst was not published");
        black_box(audio.process(&mut started, &empty_events));
        instance.call_on_main_thread_callback();
    }
    preflight(
        &mut started,
        &mut audio,
        &empty_events,
        "SpscCommandDrain_64_samp",
        true,
    );
    group.throughput(Throughput::Elements(BLOCK_SIZE as u64));
    group.bench_function("SpscCommandDrain_64_samp", |b| {
        b.iter(|| {
            let (_, sequence) =
                nam_plug::clap::test_util::bench_queue_coalesced_params(&mut instance, &updates);
            black_box(sequence);
            black_box(audio.process(&mut started, &empty_events));
            instance.call_on_main_thread_callback();
        });
    });
    instance.deactivate(started.stop_processing());

    let params = model_params("lstm.nam");
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    warmup_model(&mut started, &mut audio);
    started.reset();
    preflight(
        &mut started,
        &mut audio,
        &empty_events,
        "PrewarmOrNanContainment_64_samp",
        true,
    );
    group.throughput(Throughput::Elements(BLOCK_SIZE as u64));
    group.bench_function("PrewarmOrNanContainment_64_samp", |b| {
        b.iter(|| {
            started.reset();
            black_box(audio.process(&mut started, &empty_events));
        });
    });
    instance.deactivate(started.stop_processing());
    group.finish();
}

fn bench_clap_anchor(c: &mut Criterion) {
    let mut group = c.benchmark_group("CLAP_Anchor");
    for (label, fixture) in [
        ("LSTM_TrueDualMono_64_samp", "lstm.nam"),
        ("WaveNet_A1_TrueDualMono_64_samp", "wavenet_a1_standard.nam"),
    ] {
        let params = model_params(fixture);
        let (mut instance, stopped) =
            create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
        let mut started = stopped
            .start_processing()
            .expect("Failed to start processing");
        let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
        let empty_events = EventBuffer::new();
        warmup_model(&mut started, &mut audio);
        bench_block(
            &mut group,
            label,
            &mut started,
            &mut audio,
            &empty_events,
            true,
        );
        instance.deactivate(started.stop_processing());
    }
    group.finish();
}

criterion_group! {
    name = clap_benches;
    config = Criterion::default().sample_size(30).noise_threshold(0.05);
    targets = bench_clap_overhead, bench_clap_events, bench_clap_plugin_paths, bench_clap_anchor
}
criterion_main!(clap_benches);
