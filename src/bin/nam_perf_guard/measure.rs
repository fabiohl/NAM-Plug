// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use clack_common::events::Pckn;
use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
use clack_extensions::state::PluginState;
use clack_host::events::event_types::ParamValueEvent;
use clack_host::prelude::*;
use std::path::Path;
use std::sync::Arc;

use super::probe::{
    ScenarioConfig, ScenarioEventMode, build_state_payload, cabinet_label, evaluate_cab_probe_diff,
    evaluate_probe_output, fill_probe_signal, oversample_label, run_process_block,
};
use super::types::{
    CERTIFY_MEASUREMENT_CYCLES, CERTIFY_WARMUP_CYCLES, CONFIG_ID_STEREO, DEADLINE_GATE_FRACTION,
    HostRequests, PARAM_BYPASS, PARAM_CAB_BYPASS, PARAM_INPUT_GAIN, PerfHost, PerfHostShared,
    ScenarioPerfMetrics,
};

/// Model-swap lifecycle counters for one scenario.
#[derive(Default)]
struct SwapLedger {
    requested: usize,
    applied: usize,
    timeouts: usize,
    restart_pending: usize,
    retries: usize,
    probes_passed: usize,
    probe_failures: usize,
}

/// A requested swap waiting for the published model identity to match its payload.
///
/// `hash_before_request` is the identity published when the request was made. A
/// later identity equal to it is not evidence of this request, because a model
/// published before the request (for example one left behind by an expired swap)
/// would otherwise confirm a request the DSP never applied.
struct PendingSwap {
    expected_hash: String,
    hash_before_request: Option<String>,
    restart_requests_at_request: usize,
}

/// Blocks after a swap or cabinet toggle still considered transitional: the existing
/// cabinet settle window (128 samples, at least four blocks).
fn transition_settle_blocks(block_size: usize) -> usize {
    128usize.div_ceil(block_size).max(4)
}

/// Reads a model identity from a state blob at a JSON pointer.
fn model_hash_at(blob: &[u8], pointer: &str) -> Result<Option<String>, String> {
    let value: serde_json::Value =
        serde_json::from_slice(blob).map_err(|e| format!("state_identity_unparsable: {e}"))?;
    Ok(value
        .pointer(pointer)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string))
}

/// Model identity the plugin currently publishes on the main thread. Publication
/// happens only after the audio thread acknowledged the restore transaction, so a
/// matching identity proves the DSP applied the requested package.
fn published_model_hash(
    state_ext: &PluginState,
    plugin_instance: &mut PluginInstance<PerfHost>,
) -> Result<Option<String>, String> {
    let handle = plugin_instance.plugin_handle();
    let mut saved = Vec::new();
    state_ext
        .save(&handle, &mut saved)
        .map_err(|e| format!("model_swap_state_save_failed: {e:?}"))?;
    model_hash_at(&saved, "/params/model_hash")
}

fn resolve_unapplied(ledger: &mut SwapLedger, stale: &PendingSwap, host: &HostRequests) {
    if host.restart_requests() > stale.restart_requests_at_request {
        ledger.restart_pending += 1;
    } else {
        ledger.timeouts += 1;
    }
}

/// Lifecycle verdict: a swap is only `PASS` when every request was applied with no
/// retry, no timeout, no restart wait, no failed probe, and no transition deadline miss.
fn classify_swap_lifecycle(
    ledger: &SwapLedger,
    transition_deadline_violations: usize,
) -> &'static str {
    if ledger.requested == 0 {
        "N/A"
    } else if ledger.timeouts > 0 || ledger.probe_failures > 0 || transition_deadline_violations > 0
    {
        "FAIL"
    } else if ledger.applied < ledger.requested || ledger.retries > 0 {
        "INCONCLUSIVE"
    } else {
        "PASS"
    }
}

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

struct LoadedScenarioPlugin {
    plugin_instance: PluginInstance<PerfHost>,
    host_requests: Arc<HostRequests>,
    state_bytes: Vec<u8>,
    swap_state_bytes: Option<Vec<u8>>,
    expects_model: bool,
    expects_cab: bool,
}

fn load_and_configure_plugin(
    clap_path: &Path,
    config: &ScenarioConfig,
) -> Result<(PluginEntry, LoadedScenarioPlugin), String> {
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

    let host_requests = Arc::new(HostRequests::default());
    let shared_requests = Arc::clone(&host_requests);
    let mut plugin_instance = PluginInstance::<PerfHost>::new(
        move |_| PerfHostShared {
            requests: shared_requests,
        },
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
    if config.event_mode == ScenarioEventMode::ModelSwap {
        let initial_hash = model_hash_at(&state_bytes, "/model_hash")?;
        let swap_hash = match swap_state_bytes.as_deref() {
            Some(bytes) => model_hash_at(bytes, "/model_hash")?,
            None => None,
        };
        if swap_hash.is_none() || swap_hash == initial_hash {
            return Err(
                "model_swap_identity_not_distinct: swap payloads must carry distinct model_hash values"
                    .to_string(),
            );
        }
    }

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

    Ok((
        entry,
        LoadedScenarioPlugin {
            plugin_instance,
            host_requests,
            state_bytes,
            swap_state_bytes,
            expects_model,
            expects_cab,
        },
    ))
}

struct SwapTracker<'a> {
    state_bytes: &'a [u8],
    swap_state_bytes: Option<&'a [u8]>,
    ledger: &'a mut SwapLedger,
    pending: &'a mut Option<PendingSwap>,
}

fn issue_model_swap(
    idx: usize,
    swap_state_ext: &PluginState,
    plugin_instance: &mut PluginInstance<PerfHost>,
    host_requests: &HostRequests,
    tracker: SwapTracker<'_>,
) -> Result<(), String> {
    let SwapTracker {
        state_bytes,
        swap_state_bytes,
        ledger: swap_ledger,
        pending: pending_swap,
    } = tracker;
    // A request still unconfirmed at the next cadence point is resolved here:
    // it is a timeout, or a restart wait when the host asked for a restart.
    if let Some(stale) = pending_swap.take() {
        resolve_unapplied(swap_ledger, &stale, host_requests);
    }
    let payload_bytes: &[u8] = if swap_ledger.requested.is_multiple_of(2) {
        swap_state_bytes.unwrap_or(state_bytes)
    } else {
        state_bytes
    };
    let expected_hash = model_hash_at(payload_bytes, "/model_hash")?
        .ok_or_else(|| format!("model_swap_payload_hash_missing_at_{idx}"))?;
    let hash_before_request = published_model_hash(swap_state_ext, plugin_instance)?;
    // A request whose identity is already published cannot be proven
    // applied by a read-back change. Reject it closed instead of
    // waiting for a confirmation that can never arrive.
    if hash_before_request.as_deref() == Some(expected_hash.as_str()) {
        return Err(format!(
            "model_swap_identity_unchanged_at_{idx}: requested payload hash equals the published model identity"
        ));
    }
    let handle = plugin_instance.plugin_handle();
    let mut reader = payload_bytes;
    swap_state_ext
        .load(&handle, &mut reader)
        .map_err(|e| format!("model_swap_load_failed_at_{idx}: {e:?}"))?;
    swap_ledger.requested += 1;
    *pending_swap = Some(PendingSwap {
        expected_hash,
        hash_before_request,
        restart_requests_at_request: host_requests.restart_requests(),
    });
    Ok(())
}

struct LatencySummary {
    count: usize,
    p50_ns: f64,
    p95_ns: f64,
    p99_ns: f64,
    max_ns: f64,
    mean_ns: f64,
    stddev_ns: f64,
    ns_per_sample: f64,
    steady_blocks: usize,
    steady_p99_ns: f64,
    transition_blocks: usize,
    transition_max_ns: f64,
    transition_deadline_violations: usize,
}

fn summarize_latencies(
    latencies_ns: &mut [f64],
    in_transition: &[bool],
    block_size: usize,
    deadline_budget_ns: f64,
) -> LatencySummary {
    // Transition blocks are reported apart from steady blocks. The aggregate
    // percentiles below still cover every measured block, so the existing gate is unchanged.
    let mut steady_ns = Vec::with_capacity(latencies_ns.len());
    let mut transition_blocks = 0usize;
    let mut transition_max_ns = 0.0_f64;
    let mut transition_deadline_violations = 0usize;
    for (value, transitional) in latencies_ns.iter().zip(in_transition.iter()) {
        if *transitional {
            transition_blocks += 1;
            transition_max_ns = transition_max_ns.max(*value);
            if *value > deadline_budget_ns {
                transition_deadline_violations += 1;
            }
        } else {
            steady_ns.push(*value);
        }
    }
    steady_ns.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let steady_blocks = steady_ns.len();
    let steady_p99_ns = if steady_blocks == 0 {
        0.0
    } else {
        steady_ns[((steady_blocks as f64) * 0.99).min((steady_blocks - 1) as f64) as usize]
    };

    latencies_ns.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let count = latencies_ns.len();
    let sum: f64 = latencies_ns.iter().sum();
    let mean_ns = sum / count as f64;
    let p50_idx = ((count as f64) * 0.50).min((count - 1) as f64) as usize;
    let p95_idx = ((count as f64) * 0.95).min((count - 1) as f64) as usize;
    let p99_idx = ((count as f64) * 0.99).min((count - 1) as f64) as usize;
    let variance: f64 = latencies_ns
        .iter()
        .map(|v| (v - mean_ns).powi(2))
        .sum::<f64>()
        / count as f64;

    LatencySummary {
        count,
        p50_ns: latencies_ns[p50_idx],
        p95_ns: latencies_ns[p95_idx],
        p99_ns: latencies_ns[p99_idx],
        max_ns: *latencies_ns.last().unwrap_or(&0.0),
        mean_ns,
        stddev_ns: variance.sqrt(),
        ns_per_sample: mean_ns / block_size as f64,
        steady_blocks,
        steady_p99_ns,
        transition_blocks,
        transition_max_ns,
        transition_deadline_violations,
    }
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
    let (_entry, mut loaded) = load_and_configure_plugin(clap_path, config)?;
    let plugin_instance = &mut loaded.plugin_instance;
    let host_requests = &loaded.host_requests;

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
        evaluate_probe_output(
            &in_l,
            &in_r,
            &out_l,
            &out_r,
            loaded.expects_model,
            config.stereo,
        )?
    };
    let probe_max_abs_diff = probe.max_abs_diff;
    let probe_rms_diff = probe.rms_diff;
    let probe_stereo_max_diff = probe.stereo_max_diff;
    let probe_passed = true;
    let cab_wet_l = loaded.expects_cab.then(|| out_l.clone());
    let cab_wet_r = loaded.expects_cab.then(|| out_r.clone());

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
    let mut swap_ledger = SwapLedger::default();
    let mut pending_swap: Option<PendingSwap> = None;
    let swap_settle_blocks = transition_settle_blocks(n);
    let mut transition_until = 0usize;
    let mut in_transition = vec![false; measurement_cycles];

    for (idx, slot) in latencies_ns.iter_mut().enumerate() {
        let do_swap = config.event_mode == ScenarioEventMode::ModelSwap
            && idx > 0
            && idx.is_multiple_of(swap_interval);
        if do_swap {
            issue_model_swap(
                idx,
                swap_state_ext.as_ref().expect("checked above"),
                plugin_instance,
                host_requests,
                SwapTracker {
                    state_bytes: &loaded.state_bytes,
                    swap_state_bytes: loaded.swap_state_bytes.as_deref(),
                    ledger: &mut swap_ledger,
                    pending: &mut pending_swap,
                },
            )?;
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
        in_transition[idx] = pending_swap.is_some() || idx < transition_until;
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

        // Host lifecycle between blocks (outside the timed interval): a requested
        // main-thread callback is serviced here, which is what publishes a swap.
        if host_requests.take_callback() {
            plugin_instance.call_on_main_thread_callback();
        }

        if let Some(pending) = pending_swap.as_ref() {
            let published = published_model_hash(
                swap_state_ext.as_ref().expect("checked above"),
                plugin_instance,
            )?;
            let applied_now = published.as_deref() == Some(pending.expected_hash.as_str())
                && published != pending.hash_before_request;
            if applied_now {
                swap_ledger.applied += 1;
                pending_swap = None;
                transition_until = idx + 1 + swap_settle_blocks;

                // Untimed validation of the model that is now applied. This
                // probe consumes one extra DSP quantum between measured blocks
                // and is intentionally excluded from the latency distribution;
                // the transition window starts at idx + 1 for `swap_settle_blocks`.
                out_l.fill(f32::NAN);
                out_r.fill(f32::NAN);
                run_process_block(
                    "model_swap_probe",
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
                match evaluate_probe_output(&in_l, &in_r, &out_l, &out_r, true, config.stereo) {
                    Ok(_) => swap_ledger.probes_passed += 1,
                    Err(reason) => {
                        swap_ledger.probe_failures += 1;
                        eprintln!("model_swap_probe_failed_at_{idx}: {reason}");
                    }
                }
            } else {
                swap_ledger.retries += 1;
            }
        }
    }

    if let Some(stale) = pending_swap.take() {
        resolve_unapplied(&mut swap_ledger, &stale, host_requests);
    }

    let (cab_probe_passed, cab_probe_max_abs_diff) =
        if let (Some(wet_l), Some(wet_r)) = (cab_wet_l, cab_wet_r) {
            let mut cab_byp_ev = EventBuffer::with_capacity(2);
            let ev = ParamValueEvent::new(0, ClapId::new(PARAM_CAB_BYPASS), Pckn::match_all(), 1.0);
            cab_byp_ev.push(&ev);
            let settle_blocks = transition_settle_blocks(n);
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
    if config.event_mode == ScenarioEventMode::ModelSwap && swap_ledger.requested != expected_swaps
    {
        return Err(format!(
            "model_swap_count_mismatch: expected {expected_swaps} swaps across {measurement_cycles} blocks, observed {}",
            swap_ledger.requested
        ));
    }
    let unresolved = swap_ledger.applied + swap_ledger.timeouts + swap_ledger.restart_pending;
    if unresolved != swap_ledger.requested {
        return Err(format!(
            "model_swap_accounting_mismatch: requested={} applied={} timeouts={} restart_pending={}",
            swap_ledger.requested,
            swap_ledger.applied,
            swap_ledger.timeouts,
            swap_ledger.restart_pending
        ));
    }

    // Real-time deadline budget (e.g. at 48kHz, 64 samples = 1,333,333 ns) and
    // the certification gate derived from it: p99 must stay below 85% of the
    // budget, matching the audio callback's DSP overload threshold.
    let deadline_budget_ns = (n as f64 / config.sample_rate) * 1_000_000_000.0;
    let gate_threshold_ns = deadline_budget_ns * DEADLINE_GATE_FRACTION;
    let stats = summarize_latencies(&mut latencies_ns, &in_transition, n, deadline_budget_ns);
    let swap_status = classify_swap_lifecycle(&swap_ledger, stats.transition_deadline_violations);

    let deadline_margin_percent =
        ((deadline_budget_ns - stats.p99_ns) / deadline_budget_ns) * 100.0;
    let gate_headroom_percent = ((gate_threshold_ns - stats.p99_ns) / gate_threshold_ns) * 100.0;
    let deadline_passed = stats.p99_ns < gate_threshold_ns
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
        iterations: stats.count,
        p50_ns: stats.p50_ns,
        p95_ns: stats.p95_ns,
        p99_ns: stats.p99_ns,
        max_ns: stats.max_ns,
        mean_ns: stats.mean_ns,
        stddev_ns: stats.stddev_ns,
        ns_per_sample: stats.ns_per_sample,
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
        swap_requests: swap_ledger.requested,
        swap_applied: swap_ledger.applied,
        swap_timeouts: swap_ledger.timeouts,
        swap_restart_pending: swap_ledger.restart_pending,
        swap_retries: swap_ledger.retries,
        swap_probes_passed: swap_ledger.probes_passed,
        swap_probe_failures: swap_ledger.probe_failures,
        swap_status: swap_status.to_string(),
        host_callback_requests: host_requests.callback_requests(),
        host_restart_requests: host_requests.restart_requests(),
        steady_blocks: stats.steady_blocks,
        steady_p99_ns: stats.steady_p99_ns,
        transition_blocks: stats.transition_blocks,
        transition_max_ns: stats.transition_max_ns,
        transition_deadline_violations: stats.transition_deadline_violations,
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
