// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Host sample rates above the DSP limit.
//!
//! The engine is built at `MAX_DSP_SAMPLE_RATE`; a host stream above it must not be
//! processed by the engine. Such activations succeed and pass audio through the
//! latency-compensated dry path, with a diagnostic at activation time.

#[cfg(test)]
mod tests {
    use crate::clap::processor::MAX_DSP_SAMPLE_RATE;
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_host::prelude::*;

    const BLOCK: usize = 64;
    const BLOCKS: usize = 64;
    const MAX_DELAY: usize = 512;

    fn audio_config(sample_rate: f64) -> PluginAudioConfiguration {
        PluginAudioConfiguration {
            sample_rate,
            min_frames_count: BLOCK as u32,
            max_frames_count: BLOCK as u32,
        }
    }

    fn input_sample(index: usize, channel: usize) -> f32 {
        let k = index as f32;
        if channel == 0 {
            0.3 * (k * 0.05).sin() + 0.1 * (k * 0.71).sin()
        } else {
            0.25 * (k * 0.037 + 0.3).sin() - 0.05 * (k * 0.53).cos()
        }
    }

    fn process_one(
        started: &mut StartedPluginAudioProcessor<test_util::TestHost>,
        bufs: &mut StereoTestBuffers,
    ) -> Result<ProcessStatus, PluginInstanceError> {
        let mut input_channels = [bufs.in_l.as_mut_slice(), bufs.in_r.as_mut_slice()];
        let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_channels.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let output_channels = [bufs.out_l.as_mut_slice(), bufs.out_r.as_mut_slice()];
        let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
        }]);
        let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
        started.process(
            &input_audio,
            &mut output_audio,
            &InputEvents::empty(),
            &mut output_events,
            None,
            None,
        )
    }

    /// Renders `BLOCKS` consecutive blocks of the deterministic test signal and
    /// returns the (input, output) left-channel streams.
    fn render(sample_rate: f64) -> (Vec<f32>, Vec<f32>) {
        let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
        let params = test_util::make_default_params(Some(test_util::model_path("lstm.nam")));
        test_util::load_plugin_state(&mut instance, &params);
        let stopped = instance
            .activate(|_, _| (), audio_config(sample_rate))
            .expect("activate");
        let mut started = stopped.start_processing().expect("start_processing");

        let mut inputs = Vec::with_capacity(BLOCK * BLOCKS);
        let mut outputs = Vec::with_capacity(BLOCK * BLOCKS);
        for block in 0..BLOCKS {
            let base = block * BLOCK;
            let mut bufs = StereoTestBuffers::new(BLOCK, 0.0, 0.0);
            for k in 0..BLOCK {
                bufs.in_l[k] = input_sample(base + k, 0);
                bufs.in_r[k] = input_sample(base + k, 1);
            }
            process_one(&mut started, &mut bufs).expect("process");
            assert!(
                bufs.out_l
                    .iter()
                    .chain(bufs.out_r.iter())
                    .all(|s| s.is_finite()),
                "output must stay finite"
            );
            inputs.extend_from_slice(&bufs.in_l);
            outputs.extend_from_slice(&bufs.out_l);
        }

        let stopped = started.stop_processing();
        instance.deactivate(stopped);
        (inputs, outputs)
    }

    /// Smallest mean-squared mismatch between `outputs[d..]` and `inputs[..len-d]`
    /// over every delay `d` up to `MAX_DELAY`.
    fn best_dry_delay_error(inputs: &[f32], outputs: &[f32]) -> (usize, f64) {
        (0..=MAX_DELAY)
            .map(|d| {
                let len = inputs.len() - MAX_DELAY;
                let err: f64 = (0..len)
                    .map(|k| {
                        let diff = f64::from(outputs[k + d]) - f64::from(inputs[k]);
                        diff * diff
                    })
                    .sum::<f64>()
                    / len as f64;
                (d, err)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("delay search range is non-empty")
    }

    #[test]
    fn test_host_rate_above_dsp_limit_passes_audio_through_dry() {
        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _logger_ready = test_util::make_test_plugin();
        let (captured, _sink) = test_util::register_test_sink();

        let (inputs, outputs) = render(768_000.0);
        assert!(
            captured
                .lock()
                .unwrap()
                .iter()
                .any(|(_, msg)| msg.contains("DSP limit")),
            "activation above {MAX_DSP_SAMPLE_RATE} Hz must log a diagnostic"
        );

        let (delay, err) = best_dry_delay_error(&inputs, &outputs);
        assert!(
            err <= 1e-10,
            "above-limit output must equal the delayed dry input: delay={delay} mse={err:.2e}"
        );
    }

    #[test]
    fn test_host_rate_within_dsp_limit_still_runs_the_engine() {
        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let (inputs, outputs) = render(f64::from(MAX_DSP_SAMPLE_RATE));
        let (delay, err) = best_dry_delay_error(&inputs, &outputs);
        assert!(
            err > 1e-6,
            "at the limit the engine must shape the signal, not pass it dry: delay={delay} mse={err:.2e}"
        );
    }
}
