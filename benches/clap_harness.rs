// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Shared CLAP plugin bench harness (host handlers, audio buffers, activation).
//!
//! Used by both `clap_bench.rs` (certified 24-target contract) and
//! `multichannel_clap.rs` (supplementary `1→2` evidence) so the two suites
//! cannot drift on how a plugin instance is configured, activated, or driven.

use clack_common::utils::ClapId;
use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
use clack_extensions::state::PluginState;
use clack_host::prelude::*;
use nam_plug::clap::plugin::NamClapPlugin;
use neural_amp_modeler_rs::common::params::ProcessingParams;

const SAMPLE_RATE: f64 = 48_000.0;

pub struct BenchHostShared;

impl SharedHandler<'_> for BenchHostShared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

pub struct BenchHost;

impl HostHandlers for BenchHost {
    type Shared<'a> = BenchHostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

pub struct BenchAudio {
    pub in_l: Vec<f32>,
    pub in_r: Vec<f32>,
    pub out_l: Vec<f32>,
    pub out_r: Vec<f32>,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    output_events: EventBuffer,
}

impl BenchAudio {
    pub fn new(in_l: Vec<f32>, in_r: Vec<f32>) -> Self {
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

    pub fn stereo_sine(block_size: usize) -> Self {
        let left = generate_sine_440hz(block_size);
        let right = left.iter().map(|sample| -0.7 * sample).collect();
        Self::new(left, right)
    }

    pub fn process(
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

fn generate_sine_440hz(num_samples: usize) -> Vec<f32> {
    const F0: f64 = 440.0;
    let omega = 2.0 * std::f64::consts::PI * F0 / SAMPLE_RATE;
    (0..num_samples)
        .map(|i| ((i as f64 * omega).sin()) as f32)
        .collect()
}

pub fn create_and_activate_bench_plugin(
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
