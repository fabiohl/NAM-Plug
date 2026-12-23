// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use clack_common::events::Pckn;
use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
use clack_extensions::state::PluginState;
use clack_host::events::event_types::ParamValueEvent;
use clack_host::prelude::*;
use std::path::Path;

use super::probe::{
    ScenarioConfig, ScenarioEventMode, build_state_payload, cabinet_label, evaluate_cab_probe_diff,
    evaluate_probe_output, fill_probe_signal, oversample_label, run_process_block,
};
use super::types::{
    CERTIFY_MEASUREMENT_CYCLES, CERTIFY_WARMUP_CYCLES, CONFIG_ID_STEREO, DEADLINE_GATE_FRACTION,
    PARAM_BYPASS, PARAM_CAB_BYPASS, PARAM_INPUT_GAIN, PerfHost, PerfHostShared,
    ScenarioPerfMetrics,
};

pub(crate) fn measure_scenario(
    clap_path: &Path,
    config: &ScenarioConfig,
) -> Result<ScenarioPerfMetrics, String> {
    measure_scenario_with(
        clap_path,
        config,
        CERTIFY_WARMUP_CYCLES,
        CERTIFY_MEASUREMENT_CYCLES,
    )
}

/// Runs one scenario with caller-controlled warmup and measurement lengths.
///
/// The certification gate uses the full 400/1000 cycle budget; the `smoke`
/// subcommand reuses the exact same load, activation, probe, and process paths
/// with a short run so CI proves the distributed artifact executes without
/// asserting any latency statistic on a shared runner.
pub(crate) fn measure_scenario_with(
    clap_path: &Path,
    config: &ScenarioConfig,
    warmup_cycles: usize,
    measurement_cycles: usize,
) -> Result<ScenarioPerfMetrics, String> {
    // 1. Dynamic plugin loading from the target distributed .clap
    // SAFETY: Loading dynamic CLAP plugin from certified artifact path.
    let entry = unsafe {
        PluginEntry::load(clap_path).map_err(|e| {
            format!(
                "Failed to load plugin entry from {}: {e:?}",
                clap_path.display()
            )
        })?
    };

    let host_info = HostInfo::new(
        "NAM-Plug Perf Guard Host",
        "Fabio Lima",
        "https://github.com/fabiohl/NAM-Plug",
        "0.1.0",
    )
    .map_err(|e| format!("Failed to create HostInfo: {e:?}"))?;

    let mut plugin_instance = PluginInstance::<PerfHost>::new(
        |_| PerfHostShared,
        |_| (),
        &entry,
        c"br.eti.fabiolima.nam-plug",
        &host_info,
    )
    .map_err(|e| format!("Failed to create plugin instance: {e:?}"))?;

    if config.stereo {
        let ports_cfg = plugin_instance
            .plugin_handle()
            .get_extension::<PluginAudioPortsConfig>()
            .ok_or_else(|| {
                "audio_ports_config_missing: PluginAudioPortsConfig extension unavailable"
                    .to_string()
            })?;
        let handle = plugin_instance.plugin_handle();
        ports_cfg
            .select(&handle, ClapId::new(CONFIG_ID_STEREO))
            .map_err(|e| format!("audio_ports_config_select_failed: {e:?}"))?;
    }

    let expects_model = config.fixture_file.is_some();
    let expects_cab = config.cab_fixture_file.is_some();
    let state_bytes = build_state_payload(
        config.fixture_file,
        config.cab_fixture_file,
        config.oversample,
    )?;
    let swap_state_bytes = if config.event_mode == ScenarioEventMode::ModelSwap {
        Some(build_state_payload(
            Some("a2_example.nam"),
            config.cab_fixture_file,
            config.oversample,
        )?)
    } else {
        None
    };

    match plugin_instance
        .plugin_handle()
        .get_extension::<PluginState>()
    {
        Some(state_ext) => {
            let handle = plugin_instance.plugin_handle();
            state_ext
                .load(&handle, &mut state_bytes.as_slice())
                .map_err(|e| format!("state_load_failed: {e:?}"))?;
        }
        None if expects_model || expects_cab => {
            return Err("state_extension_missing: PluginState extension unavailable".to_string());
        }
        None => {}
    }

    // 3. Activate audio processor
    let audio_config = PluginAudioConfiguration {
        sample_rate: config.sample_rate,
        min_frames_count: config.block_size as u32,
        max_frames_count: config.block_size as u32,
    };

    let stopped_processor = plugin_instance
        .activate(|_, _| (), audio_config)
        .map_err(|e| format!("Failed to activate plugin: {e:?}"))?;

    let mut started_processor = stopped_processor
        .start_processing()
        .map_err(|e| format!("Failed to start processing: {e:?}"))?;

    let n = config.block_size;
    let mut in_l = vec![0.0f32; n];
    let mut in_r = vec![0.0f32; n];
    fill_probe_signal(&mut in_l, &mut in_r, config.sample_rate, config.stereo);
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];

    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut output_events_buffer = EventBuffer::with_capacity(10);

    let mut process_errors = 0usize;
    let mut status_rejected = 0usize;

    // Warmup cycles settle branch predictors, caches, and P-state. The
    // certification gate uses 400 iterations; smoke uses a short prefix.
    for _ in 0..warmup_cycles {
        run_process_block(
            "warmup",
            &mut started_processor,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            &mut input_ports,
            &mut output_ports,
            None,
            &mut output_events_buffer,
            &mut process_errors,
            &mut status_rejected,
        )?;
    }

    // Activation probe block (outside timed interval): proves the loaded model
    // actually transformed the AC input (or passthrough stayed within the
    // DC-blocker tolerance), that all output channels remain finite, and that
    // stereo scenarios kept both inference chains distinct.
    let probe = {
        out_l.fill(f32::NAN);
        out_r.fill(f32::NAN);
        run_process_block(
            "probe",
            &mut started_processor,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            &mut input_ports,
            &mut output_ports,
            None,
            &mut output_events_buffer,
            &mut process_errors,
            &mut status_rejected,
        )?;
        evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, expects_model, config.stereo)?
    };
    let probe_max_abs_diff = probe.max_abs_diff;
    let probe_rms_diff = probe.rms_diff;
    let probe_stereo_max_diff = probe.stereo_max_diff;
    let probe_passed = true;
    let cab_wet_l = expects_cab.then(|| out_l.clone());
    let cab_wet_r = expects_cab.then(|| out_r.clone());

    let (ev_a, ev_b) = build_timed_event_buffers(config.event_mode, n);

    // Benchmark measurement (pre-allocated and prefaulted). The swap cadence is
    // derived from the run length so the short smoke loop still exercises four
    // model swaps while the certification loop keeps its historical 200-block
    // period (1000 / 5).
    let measurement_cycles = measurement_cycles.max(1);
    let swap_interval = (measurement_cycles / 5).max(1);
    let mut latencies_ns = vec![0.0_f64; measurement_cycles];
    let swap_state_ext = (config.event_mode == ScenarioEventMode::ModelSwap)
        .then(|| {
            plugin_instance
                .plugin_handle()
                .get_extension::<PluginState>()
        })
        .flatten();
    if config.event_mode == ScenarioEventMode::ModelSwap && swap_state_ext.is_none() {
        return Err(
            "state_extension_missing: PluginState extension unavailable for ModelSwap".to_string(),
        );
    }
    let mut swap_count = 0usize;

    for (idx, slot) in latencies_ns.iter_mut().enumerate() {
        let do_swap = config.event_mode == ScenarioEventMode::ModelSwap
            && idx > 0
            && idx.is_multiple_of(swap_interval);
        if do_swap {
            let mut next_slice: &[u8] = if swap_count.is_multiple_of(2) {
                swap_state_bytes.as_deref().unwrap_or(&state_bytes)
            } else {
                &state_bytes
            };
            let handle = plugin_instance.plugin_handle();
            swap_state_ext
                .as_ref()
                .expect("checked above")
                .load(&handle, &mut next_slice)
                .map_err(|e| format!("model_swap_load_failed_at_{idx}: {e:?}"))?;
            swap_count += 1;
        }

        let ev_buf = match config.event_mode {
            ScenarioEventMode::None | ScenarioEventMode::ModelSwap => None,
            ScenarioEventMode::GainAutomation
            | ScenarioEventMode::BypassToggle
            | ScenarioEventMode::CabBypassToggle => {
                if idx % 2 == 0 {
                    Some(&ev_a)
                } else {
                    Some(&ev_b)
                }
            }
        };
        let elapsed = run_process_block(
            "measurement",
            &mut started_processor,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            &mut input_ports,
            &mut output_ports,
            ev_buf,
            &mut output_events_buffer,
            &mut process_errors,
            &mut status_rejected,
        )?;
        *slot = elapsed.as_nanos() as f64;

        if do_swap {
            plugin_instance.call_on_main_thread_callback();
        }
    }

    let (cab_probe_passed, cab_probe_max_abs_diff) =
        if let (Some(wet_l), Some(wet_r)) = (cab_wet_l, cab_wet_r) {
            let mut cab_byp_ev = EventBuffer::with_capacity(2);
            let ev = ParamValueEvent::new(0, ClapId::new(PARAM_CAB_BYPASS), Pckn::match_all(), 1.0);
            cab_byp_ev.push(&ev);
            let settle_blocks = 128usize.div_ceil(n).max(4);
            for block_idx in 0..settle_blocks {
                let ev_ref = (block_idx == 0).then_some(&cab_byp_ev);
                run_process_block(
                    "cab_probe_settle",
                    &mut started_processor,
                    &mut in_l,
                    &mut in_r,
                    &mut out_l,
                    &mut out_r,
                    &mut input_ports,
                    &mut output_ports,
                    ev_ref,
                    &mut output_events_buffer,
                    &mut process_errors,
                    &mut status_rejected,
                )?;
            }
            out_l.fill(f32::NAN);
            out_r.fill(f32::NAN);
            run_process_block(
                "cab_probe",
                &mut started_processor,
                &mut in_l,
                &mut in_r,
                &mut out_l,
                &mut out_r,
                &mut input_ports,
                &mut output_ports,
                None,
                &mut output_events_buffer,
                &mut process_errors,
                &mut status_rejected,
            )?;
            let diff = evaluate_cab_probe_diff(&wet_l, &wet_r, &out_l, &out_r)?;
            (true, diff)
        } else {
            (true, 0.0)
        };

    let stopped_processor = started_processor.stop_processing();
    plugin_instance.deactivate(stopped_processor);

    let expected_swaps = measurement_cycles.saturating_sub(1) / swap_interval;
    if config.event_mode == ScenarioEventMode::ModelSwap && swap_count != expected_swaps {
        return Err(format!(
            "model_swap_count_mismatch: expected {expected_swaps} swaps across {measurement_cycles} blocks, observed {swap_count}"
        ));
    }

    // Compute statistics
    latencies_ns.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let count = latencies_ns.len();
    let sum: f64 = latencies_ns.iter().sum();
    let mean_ns = sum / count as f64;

    let p50_idx = ((count as f64) * 0.50).min((count - 1) as f64) as usize;
    let p95_idx = ((count as f64) * 0.95).min((count - 1) as f64) as usize;
    let p99_idx = ((count as f64) * 0.99).min((count - 1) as f64) as usize;

    let p50_ns = latencies_ns[p50_idx];
    let p95_ns = latencies_ns[p95_idx];
    let p99_ns = latencies_ns[p99_idx];
    let max_ns = *latencies_ns.last().unwrap_or(&0.0);

    let variance: f64 = latencies_ns
        .iter()
        .map(|v| (v - mean_ns).powi(2))
        .sum::<f64>()
        / count as f64;
    let stddev_ns = variance.sqrt();
    let ns_per_sample = mean_ns / n as f64;

    // Real-time deadline budget (e.g. at 48kHz, 64 samples = 1,333,333 ns) and
    // the certification gate derived from it: p99 must stay below 85% of the
    // budget, matching the audio callback's DSP overload threshold.
    let deadline_budget_ns = (n as f64 / config.sample_rate) * 1_000_000_000.0;
    let gate_threshold_ns = deadline_budget_ns * DEADLINE_GATE_FRACTION;
    let deadline_margin_percent = ((deadline_budget_ns - p99_ns) / deadline_budget_ns) * 100.0;
    let gate_headroom_percent = ((gate_threshold_ns - p99_ns) / gate_threshold_ns) * 100.0;
    let deadline_passed = p99_ns < gate_threshold_ns
        && process_errors == 0
        && status_rejected == 0
        && probe_passed
        && cab_probe_passed;

    Ok(ScenarioPerfMetrics {
        name: config.name.to_string(),
        topology: config.topology.to_string(),
        channels: if config.stereo {
            "stereo".to_string()
        } else {
            "mono".to_string()
        },
        sample_rate: config.sample_rate,
        block_size: config.block_size,
        oversample: oversample_label(config.oversample).to_string(),
        cabinet: cabinet_label(config.cab_fixture_file).to_string(),
        events: config.event_mode.label().to_string(),
        iterations: count,
        p50_ns,
        p95_ns,
        p99_ns,
        max_ns,
        mean_ns,
        stddev_ns,
        ns_per_sample,
        deadline_budget_ns,
        gate_threshold_ns,
        deadline_margin_percent,
        gate_headroom_percent,
        deadline_passed,
        process_errors,
        status_rejected,
        probe_passed,
        probe_max_abs_diff,
        probe_rms_diff,
        probe_stereo_max_diff,
        cab_probe_passed,
        cab_probe_max_abs_diff,
    })
}

pub(crate) fn build_timed_event_buffers(
    mode: ScenarioEventMode,
    n: usize,
) -> (EventBuffer, EventBuffer) {
    let mut ev_a = EventBuffer::with_capacity(4);
    let mut ev_b = EventBuffer::with_capacity(4);
    match mode {
        ScenarioEventMode::None | ScenarioEventMode::ModelSwap => {}
        ScenarioEventMode::GainAutomation => {
            // Distribute events across the block so the worker's gain-step
            // fusion runs on split points instead of only at the block head.
            let quarter = (n / 4) as u32;
            let mid = (n / 2) as u32;
            let three_quarters = ((3 * n) / 4) as u32;
            for (frame, value) in [
                (0, -3.0),
                (quarter, 3.0),
                (mid, -1.0),
                (three_quarters, 2.0),
            ] {
                ev_a.push(&ParamValueEvent::new(
                    frame,
                    ClapId::new(PARAM_INPUT_GAIN),
                    Pckn::match_all(),
                    value,
                ));
            }
            for (frame, value) in [
                (0, 0.0),
                (quarter, -1.5),
                (mid, 1.5),
                (three_quarters, -3.0),
            ] {
                ev_b.push(&ParamValueEvent::new(
                    frame,
                    ClapId::new(PARAM_INPUT_GAIN),
                    Pckn::match_all(),
                    value,
                ));
            }
        }
        ScenarioEventMode::BypassToggle => {
            ev_a.push(&ParamValueEvent::new(
                0,
                ClapId::new(PARAM_BYPASS),
                Pckn::match_all(),
                1.0,
            ));
            ev_b.push(&ParamValueEvent::new(
                0,
                ClapId::new(PARAM_BYPASS),
                Pckn::match_all(),
                0.0,
            ));
        }
        ScenarioEventMode::CabBypassToggle => {
            ev_a.push(&ParamValueEvent::new(
                0,
                ClapId::new(PARAM_CAB_BYPASS),
                Pckn::match_all(),
                1.0,
            ));
            ev_b.push(&ParamValueEvent::new(
                0,
                ClapId::new(PARAM_CAB_BYPASS),
                Pckn::match_all(),
                0.0,
            ));
        }
    }
    (ev_a, ev_b)
}
