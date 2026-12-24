// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Activation-precision scoping tests.
//!
//! The activation-precision slot is per thread, so instances sharing an audio
//! thread must not observe each other's mode:
//!
//! * Guard unit: entering a scope installs the mode and restores the prior slot
//!   value verbatim on normal exit and on unwind, including nested scopes.
//! * Caller slot: `process()` installs the instance mode for the block and leaves
//!   the caller's slot untouched.
//! * Isolation: a Standard and a Fast instance interleaved on one thread render
//!   exactly what each renders alone.

#[cfg(test)]
mod tests {
    use crate::clap::plugin::RENDER_MODE_OFFLINE;
    use crate::clap::processor::ActivationTlsGuard;
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_host::prelude::*;
    use neural_amp_modeler_rs::math::activations::{
        ActivationPrecision, clear_activation_tls, set_activation_tls,
        thread_local_activation_precision,
    };
    use std::sync::atomic::Ordering;

    const BLOCK: usize = 64;
    const WARMUP_BLOCKS: usize = 16;
    const MEASURED_BLOCKS: usize = 16;

    fn audio_config_48k() -> PluginAudioConfiguration {
        PluginAudioConfiguration {
            sample_rate: 48000.0,
            min_frames_count: BLOCK as u32,
            max_frames_count: BLOCK as u32,
        }
    }

    fn signal(start: usize, n: usize) -> (Vec<f32>, Vec<f32>) {
        let left = (0..n)
            .map(|k| 0.3 * ((start + k) as f32 * 0.02).sin())
            .collect();
        let right = (0..n)
            .map(|k| 0.25 * ((start + k) as f32 * 0.031 + 0.4).sin())
            .collect();
        (left, right)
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

    /// Processes the `block`-th chunk of the shared test signal and returns its left output.
    fn render_block(
        started: &mut StartedPluginAudioProcessor<test_util::TestHost>,
        block: usize,
    ) -> Vec<f32> {
        let (in_l, in_r) = signal(block * BLOCK, BLOCK);
        let mut bufs = StereoTestBuffers::new(BLOCK, 0.0, 0.0);
        bufs.in_l.copy_from_slice(&in_l);
        bufs.in_r.copy_from_slice(&in_r);
        process_one(started, &mut bufs).expect("process() failed");
        assert!(
            bufs.out_l.iter().all(|s| s.is_finite()),
            "left output must stay finite"
        );
        bufs.out_l
    }

    type Harness = (PluginEntry, HostInfo, PluginInstance<test_util::TestHost>);

    fn new_instance(precision: ActivationPrecision) -> Harness {
        let (entry, host_info, mut instance) = test_util::make_test_plugin();
        let mut params = test_util::make_default_params(Some(test_util::model_path("lstm.nam")));
        params.activation_precision = precision;
        test_util::load_plugin_state(&mut instance, &params);
        (entry, host_info, instance)
    }

    fn max_abs_diff(a: &[f32], b: &[f32]) -> f32 {
        a.iter()
            .zip(b.iter())
            .map(|(x, y)| (x - y).abs())
            .fold(0.0f32, f32::max)
    }

    #[test]
    fn test_activation_guard_restores_prior_slot_on_exit_and_unwind() {
        let before = thread_local_activation_precision();
        {
            let _outer = ActivationTlsGuard::enter(ActivationPrecision::Fast);
            assert_eq!(
                thread_local_activation_precision(),
                Some(ActivationPrecision::Fast)
            );
            {
                let _inner = ActivationTlsGuard::enter(ActivationPrecision::Standard);
                assert_eq!(
                    thread_local_activation_precision(),
                    Some(ActivationPrecision::Standard)
                );
            }
            assert_eq!(
                thread_local_activation_precision(),
                Some(ActivationPrecision::Fast),
                "inner scope must restore the outer scope's mode"
            );
        }
        assert_eq!(thread_local_activation_precision(), before);

        set_activation_tls(ActivationPrecision::Standard);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _scope = ActivationTlsGuard::enter(ActivationPrecision::Fast);
            panic!("unwind through the activation scope");
        }));
        assert!(unwound.is_err());
        assert_eq!(
            thread_local_activation_precision(),
            Some(ActivationPrecision::Standard),
            "unwinding must restore the caller's slot value"
        );

        match before {
            Some(mode) => set_activation_tls(mode),
            None => clear_activation_tls(),
        }
    }

    #[test]
    fn test_process_leaves_callers_activation_slot_untouched() {
        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (_entry, _host_info, mut instance) = new_instance(ActivationPrecision::Fast);
        let stopped = instance
            .activate(|_, _| (), audio_config_48k())
            .expect("activate");
        let mut started = stopped.start_processing().expect("start_processing");

        set_activation_tls(ActivationPrecision::Standard);
        let mut slot_after_block = None;
        for block in 0..WARMUP_BLOCKS {
            render_block(&mut started, block);
            let slot = thread_local_activation_precision();
            if slot != Some(ActivationPrecision::Standard) {
                slot_after_block = Some((block, slot));
                break;
            }
        }
        clear_activation_tls();

        let stopped = started.stop_processing();
        instance.deactivate(stopped);
        assert_eq!(
            slot_after_block, None,
            "process() must restore the caller's slot after every block"
        );
    }

    fn start_lane(
        precision: ActivationPrecision,
        offline: bool,
    ) -> (Harness, StartedPluginAudioProcessor<test_util::TestHost>) {
        let (entry, host_info, mut instance) = new_instance(precision);
        let stopped = instance
            .activate(|_, _| (), audio_config_48k())
            .expect("activate");
        if offline {
            // SAFETY: `extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, and the render mode is an atomic written before `start_processing`.
            let shared = unsafe { &*test_util::extract_shared(&mut instance) };
            shared
                .cold
                .render_mode
                .store(RENDER_MODE_OFFLINE, Ordering::Release);
        }
        let started = stopped.start_processing().expect("start_processing");
        ((entry, host_info, instance), started)
    }

    fn finish_lane(harness: Harness, started: StartedPluginAudioProcessor<test_util::TestHost>) {
        let (_entry, _host_info, mut instance) = harness;
        let stopped = started.stop_processing();
        instance.deactivate(stopped);
    }

    fn render_alone(precision: ActivationPrecision, offline: bool) -> Vec<f32> {
        let (harness, mut started) = start_lane(precision, offline);
        for block in 0..WARMUP_BLOCKS {
            render_block(&mut started, block);
        }
        let mut out = Vec::with_capacity(BLOCK * MEASURED_BLOCKS);
        for block in WARMUP_BLOCKS..WARMUP_BLOCKS + MEASURED_BLOCKS {
            out.extend(render_block(&mut started, block));
        }
        finish_lane(harness, started);
        out
    }

    #[test]
    fn test_opposite_precision_instances_stay_isolated_on_one_thread() {
        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let reference_standard = render_alone(ActivationPrecision::Standard, false);
        let reference_fast = render_alone(ActivationPrecision::Fast, false);

        let mode_gap = max_abs_diff(&reference_standard, &reference_fast);
        assert!(
            mode_gap > 1e-5,
            "fixture must be precision-sensitive for the isolation check: max_diff={mode_gap:.2e}"
        );

        let (harness_std, mut started_std) = start_lane(ActivationPrecision::Standard, false);
        let (harness_fast, mut started_fast) = start_lane(ActivationPrecision::Fast, false);

        // Alternate the first mover every block so both ring orders are exercised.
        let mut interleaved_std = Vec::with_capacity(BLOCK * MEASURED_BLOCKS);
        let mut interleaved_fast = Vec::with_capacity(BLOCK * MEASURED_BLOCKS);
        for block in 0..WARMUP_BLOCKS + MEASURED_BLOCKS {
            let (std_out, fast_out) = if block % 2 == 0 {
                let s = render_block(&mut started_std, block);
                let f = render_block(&mut started_fast, block);
                (s, f)
            } else {
                let f = render_block(&mut started_fast, block);
                let s = render_block(&mut started_std, block);
                (s, f)
            };
            if block >= WARMUP_BLOCKS {
                interleaved_std.extend(std_out);
                interleaved_fast.extend(fast_out);
            }
        }

        finish_lane(harness_std, started_std);
        finish_lane(harness_fast, started_fast);

        let std_drift = max_abs_diff(&interleaved_std, &reference_standard);
        let fast_drift = max_abs_diff(&interleaved_fast, &reference_fast);
        assert!(
            std_drift <= 1e-6,
            "Standard instance must not observe the Fast sibling: max_diff={std_drift:.2e}"
        );
        assert!(
            fast_drift <= 1e-6,
            "Fast instance must not observe the Standard sibling: max_diff={fast_drift:.2e}"
        );
    }

    #[test]
    fn test_offline_instance_stays_isolated_from_realtime_fast_sibling() {
        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let reference_offline = render_alone(ActivationPrecision::Fast, true);
        let reference_fast = render_alone(ActivationPrecision::Fast, false);

        let (harness_offline, mut offline) = start_lane(ActivationPrecision::Fast, true);
        let (harness_fast, mut realtime) = start_lane(ActivationPrecision::Fast, false);

        let mut interleaved_offline = Vec::with_capacity(BLOCK * MEASURED_BLOCKS);
        let mut interleaved_fast = Vec::with_capacity(BLOCK * MEASURED_BLOCKS);
        for block in 0..WARMUP_BLOCKS + MEASURED_BLOCKS {
            let (offline_out, fast_out) = if block % 2 == 0 {
                let o = render_block(&mut offline, block);
                let f = render_block(&mut realtime, block);
                (o, f)
            } else {
                let f = render_block(&mut realtime, block);
                let o = render_block(&mut offline, block);
                (o, f)
            };
            if block >= WARMUP_BLOCKS {
                interleaved_offline.extend(offline_out);
                interleaved_fast.extend(fast_out);
            }
        }

        finish_lane(harness_offline, offline);
        finish_lane(harness_fast, realtime);

        let offline_drift = max_abs_diff(&interleaved_offline, &reference_offline);
        let fast_drift = max_abs_diff(&interleaved_fast, &reference_fast);
        assert!(
            offline_drift <= 1e-6,
            "offline instance must render as if alone beside a realtime sibling: max_diff={offline_drift:.2e}"
        );
        assert!(
            fast_drift <= 1e-6,
            "realtime Fast instance must not observe the offline sibling: max_diff={fast_drift:.2e}"
        );
    }
}
