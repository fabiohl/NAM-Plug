// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use clack_host::prelude::*;
use neural_amp_modeler_rs::common::params::{ActivationPrecision, ProcessingParams};
use neural_amp_modeler_rs::dsp::oversample::OversampleFactor;
use std::env;
use std::path::PathBuf;
use std::time::Instant;

use super::host::sha256_of;
use super::types::{
    CAB_PROBE_MIN_DIFF, MODEL_PROBE_MIN_DIFF, PASSTHROUGH_PROBE_MAX_DIFF, PROBE_SIGNAL_AMPLITUDE,
    PROBE_SIGNAL_FREQ_HZ, PROBE_STEREO_RIGHT_SCALE, PerfHost, STEREO_PROBE_MIN_DIFF,
};

/// Fixture root for the model assets the gate needs.
///
/// Anchored to this crate's manifest directory so resolution is independent of
/// the process working directory (a plain `tests/...` relative path silently
/// depended on being launched from the crate root). `NAM_FIXTURES_DIR` overrides
/// the root for operators running the gate from an out-of-tree checkout; no
/// sibling-repository path is ever consulted, keeping the gate self-contained.
pub(crate) fn fixtures_dir() -> PathBuf {
    if let Ok(dir) = env::var("NAM_FIXTURES_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models")
}

pub(crate) fn resolve_model_fixture(filename: &str) -> Option<PathBuf> {
    let path = fixtures_dir().join(filename);
    path.exists().then_some(path)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScenarioEventMode {
    None,
    GainAutomation,
    BypassToggle,
    CabBypassToggle,
    ModelSwap,
}

impl ScenarioEventMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::GainAutomation => "automation",
            Self::BypassToggle => "bypass",
            Self::CabBypassToggle => "cab_bypass",
            Self::ModelSwap => "model_swap",
        }
    }
}

pub(crate) fn resolve_fixture_asset(
    fixture: Option<&str>,
    kind: &str,
) -> Result<(Option<std::path::PathBuf>, Option<String>), String> {
    let Some(fixture) = fixture else {
        return Ok((None, None));
    };
    let fixture_path = resolve_model_fixture(fixture)
        .ok_or_else(|| format!("fixture_missing: Required {kind} '{fixture}' not found"))?;
    let abs_path = std::fs::canonicalize(&fixture_path).map_err(|e| e.to_string())?;
    let hash = sha256_of(&abs_path).map_err(|e| format!("fixture_hash_failed:{fixture}:{e}"))?;
    Ok((Some(abs_path), Some(hash)))
}

pub(crate) fn build_state_payload(
    fixture_file: Option<&str>,
    cab_fixture_file: Option<&str>,
    oversample: OversampleFactor,
) -> Result<Vec<u8>, String> {
    let (model_path, model_hash) = resolve_fixture_asset(fixture_file, "fixture")?;
    let (ir_path, ir_hash) = resolve_fixture_asset(cab_fixture_file, "cabinet fixture")?;

    let mut params = ProcessingParams::default();
    params.oversample = oversample;
    params.activation_precision = ActivationPrecision::Standard;
    params.model_path = model_path;
    params.model_hash = model_hash;
    params.ir_path = ir_path;
    params.ir_hash = ir_hash;
    serde_json::to_vec(&params).map_err(|e| e.to_string())
}

pub(crate) fn oversample_label(factor: OversampleFactor) -> &'static str {
    match factor {
        OversampleFactor::Off => "Off",
        OversampleFactor::X2 => "2x",
        OversampleFactor::X4 => "4x",
        _ => "unknown",
    }
}

pub(crate) fn cabinet_label(cab_fixture_file: Option<&str>) -> &'static str {
    match cab_fixture_file {
        None => "none",
        Some(f) if f.ends_with(".wav") => "WAV",
        Some(_) => "NAM",
    }
}

pub(crate) struct ScenarioConfig {
    pub(crate) name: &'static str,
    pub(crate) topology: &'static str,
    pub(crate) fixture_file: Option<&'static str>,
    pub(crate) cab_fixture_file: Option<&'static str>,
    pub(crate) stereo: bool,
    pub(crate) oversample: OversampleFactor,
    pub(crate) event_mode: ScenarioEventMode,
    pub(crate) block_size: usize,
    pub(crate) sample_rate: f64,
}

pub(crate) fn validate_process_result(
    phase: &str,
    result: Result<ProcessStatus, PluginInstanceError>,
    process_errors: &mut usize,
    status_rejected: &mut usize,
) -> Result<(), String> {
    match result {
        Ok(ProcessStatus::Continue) => Ok(()),
        Ok(other) => {
            *status_rejected += 1;
            Err(format!("status_rejected:{phase}:{other:?}"))
        }
        Err(err) => {
            *process_errors += 1;
            Err(format!("process_error:{phase}:{err:?}"))
        }
    }
}

/// Success metrics of the non-timed AC probe.
#[derive(Debug)]
pub(crate) struct ProbeEvaluation {
    pub(crate) max_abs_diff: f64,
    pub(crate) rms_diff: f64,
    pub(crate) stereo_max_diff: f64,
}

/// Fills the probe buffers with a deterministic AC excitation at the
/// scenario's sample rate.
///
/// Mono configurations keep `R == L` because the plugin port exposes a single
/// channel; stereo configurations drive `R = -0.7 * L`, which is distinct on
/// every non-zero sample and prevents the engine's mono hysteresis from
/// collapsing the dual-mono inference chains.
pub(crate) fn fill_probe_signal(
    in_l: &mut [f32],
    in_r: &mut [f32],
    sample_rate: f64,
    stereo: bool,
) {
    let omega = 2.0 * std::f64::consts::PI * PROBE_SIGNAL_FREQ_HZ / sample_rate;
    for (idx, (l, r)) in in_l.iter_mut().zip(in_r.iter_mut()).enumerate() {
        let sample = (PROBE_SIGNAL_AMPLITUDE * (omega * idx as f64).sin()) as f32;
        *l = sample;
        *r = if stereo {
            (PROBE_STEREO_RIGHT_SCALE * f64::from(sample)) as f32
        } else {
            sample
        };
    }
}

pub(crate) fn evaluate_probe_output(
    in_l: &[f32],
    in_r: &[f32],
    out_l: &[f32],
    out_r: &[f32],
    expects_model: bool,
    expects_stereo_distinct: bool,
) -> Result<ProbeEvaluation, String> {
    if in_l.len() != out_l.len() || in_r.len() != out_r.len() {
        return Err(format!(
            "probe_length_mismatch: in_l={} out_l={} in_r={} out_r={}",
            in_l.len(),
            out_l.len(),
            in_r.len(),
            out_r.len()
        ));
    }

    let mut max_abs_diff = 0.0_f64;
    let mut sum_sq_diff = 0.0_f64;
    let mut sample_count = 0usize;

    for (ch_name, input, output) in [("L", in_l, out_l), ("R", in_r, out_r)] {
        for (idx, (&expected, &sample)) in input.iter().zip(output.iter()).enumerate() {
            if !sample.is_finite() {
                return Err(format!(
                    "probe_non_finite_output: channel={ch_name} sample={idx} value={sample}"
                ));
            }
            let diff = (sample as f64 - expected as f64).abs();
            if diff > max_abs_diff {
                max_abs_diff = diff;
            }
            sum_sq_diff += diff * diff;
            sample_count += 1;
        }
    }

    let rms_diff = if sample_count > 0 {
        (sum_sq_diff / sample_count as f64).sqrt()
    } else {
        0.0
    };

    let mut stereo_max_diff = 0.0_f64;
    for (&left, &right) in out_l.iter().zip(out_r.iter()) {
        stereo_max_diff = stereo_max_diff.max((left as f64 - right as f64).abs());
    }

    if expects_model {
        if max_abs_diff <= MODEL_PROBE_MIN_DIFF {
            return Err(format!(
                "probe_activation_failed: model output matched the no-model AC input reference \
                 (max_abs_diff={max_abs_diff:.6e}, rms_diff={rms_diff:.6e}, threshold={MODEL_PROBE_MIN_DIFF:.6e})"
            ));
        }
        if expects_stereo_distinct && stereo_max_diff <= STEREO_PROBE_MIN_DIFF {
            return Err(format!(
                "probe_stereo_collapse: stereo model output collapsed to mono \
                 (max_lr_diff={stereo_max_diff:.6e}, threshold={STEREO_PROBE_MIN_DIFF:.6e})"
            ));
        }
    } else if max_abs_diff > PASSTHROUGH_PROBE_MAX_DIFF {
        return Err(format!(
            "probe_passthrough_mismatch: no-model output deviated from the AC input reference \
             (max_abs_diff={max_abs_diff:.6e}, rms_diff={rms_diff:.6e}, max_allowed={PASSTHROUGH_PROBE_MAX_DIFF:.6e})"
        ));
    }

    Ok(ProbeEvaluation {
        max_abs_diff,
        rms_diff,
        stereo_max_diff,
    })
}

pub(crate) fn evaluate_cab_probe_diff(
    wet_l: &[f32],
    wet_r: &[f32],
    bypassed_l: &[f32],
    bypassed_r: &[f32],
) -> Result<f64, String> {
    let mut max_abs_diff = 0.0_f64;
    for (ch_name, wet, byp) in [("L", wet_l, bypassed_l), ("R", wet_r, bypassed_r)] {
        for (idx, (&w, &b)) in wet.iter().zip(byp.iter()).enumerate() {
            if !b.is_finite() {
                return Err(format!(
                    "cab_probe_non_finite_output: channel={ch_name} sample={idx} value={b}"
                ));
            }
            let diff = (w as f64 - b as f64).abs();
            if diff > max_abs_diff {
                max_abs_diff = diff;
            }
        }
    }
    if max_abs_diff <= CAB_PROBE_MIN_DIFF {
        return Err(format!(
            "cab_probe_activation_failed: cabinet-active output matched cabinet-bypassed output \
             (max_abs_diff={max_abs_diff:.6e}, threshold={CAB_PROBE_MIN_DIFF:.6e})"
        ));
    }
    Ok(max_abs_diff)
}

#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "bundles pre-allocated CLAP host audio/event buffers across warmup, probe, and timed loops"
)]
pub(crate) fn run_process_block(
    phase: &str,
    processor: &mut clack_host::process::StartedPluginAudioProcessor<PerfHost>,
    in_l: &mut [f32],
    in_r: &mut [f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    input_ports: &mut AudioPorts,
    output_ports: &mut AudioPorts,
    input_events_buffer: Option<&EventBuffer>,
    output_events_buffer: &mut EventBuffer,
    process_errors: &mut usize,
    status_rejected: &mut usize,
) -> Result<std::time::Duration, String> {
    let input_events = match input_events_buffer {
        Some(buf) => InputEvents::from_buffer(buf),
        None => InputEvents::empty(),
    };
    let mut output_events = OutputEvents::from_buffer(output_events_buffer);

    let mut input_channels = [in_l, in_r];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.iter_mut().map(InputChannel::constant),
        ),
    }]);

    let output_channels = [out_l, out_r];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);

    let start = Instant::now();
    let result = processor.process(
        &input_audio,
        &mut output_audio,
        &input_events,
        &mut output_events,
        None,
        None,
    );
    let elapsed = start.elapsed();
    validate_process_result(phase, result, process_errors, status_rejected)?;
    Ok(elapsed)
}
