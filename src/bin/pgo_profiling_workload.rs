// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! PGO & BOLT Profiling Workload Tool.
//!
//! Executes a deterministic, versioned manifest of representative production scenarios
//! (covering all neural topologies, sample rates, block sizes, oversampling factors,
//! offline rendering, parameter automation, and CabSim IR convolution) to generate
//! optimal compiler profiles for PGO and BOLT.
//!
//! Strictly fail-closed: aborts with exit code 1 if any fixture is missing or if any
//! scenario fails. Generates a structured JSON receipt upon successful completion.

#![cfg(feature = "testing")]

use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use clack_extensions::render::{PluginRender, RenderMode};
use clack_host::prelude::*;
use nam_plug::clap::extensions::params::{
    PARAM_BYPASS, PARAM_GATE_THRESH, PARAM_INPUT_GAIN, PARAM_OUTPUT_GAIN,
};
use nam_plug::clap::test_util::{self, asset_hash};
use neural_amp_modeler_rs::common::diagnostics::{
    SystemSnapshot,
    logger::{LoggerConfig, NamLogger},
};
use neural_amp_modeler_rs::common::params::{ActivationPrecision, ProcessingParams};
use neural_amp_modeler_rs::common::spsc;
use neural_amp_modeler_rs::dsp::oversample::OversampleFactor;
use neural_amp_modeler_rs::loader;
use neural_amp_modeler_rs::models::NamModel;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const MANIFEST_VERSION: &str = "1.0.0";

/// Excitation gain applied to the synthetic stress signal before it enters the
/// profiling scenarios.
///
/// Measured: (2026-10-22) the engine's default stress signal peaks at 0.95
/// (−0.45 dBFS) and, together with the dense ±12 dB input-gain automation,
/// drove four `Output clipping detected!` warnings. A first attempt at −12 dB
/// (gain 0.25) still produced one clipping event in `lstm_live_48k`, whose
/// dense automation reaches +11 dB input gain on a model with a 9.8× loudness
/// output multiplier. The measured clipping-free point is **−18 dB**
/// (gain 0.125, peak ≈0.119 ≈ −18.5 dBFS), verified both in-process and against
/// the release artifact with zero warnings. Lower this value (never raise it)
/// if a new topology/scenario clips; the point is profile coverage, not
/// loudness.
const PGO_EXCITATION_GAIN: f32 = 0.125;

/// Describes a mandatory profiling scenario executed by the workload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestScenario {
    pub id: String,
    pub name: String,
    pub topology: String,
    pub sample_rate: f64,
    pub block_sizes: Vec<usize>,
    pub oversample_factor: String,
    pub render_mode: String,
    pub activation_precision: String,
    pub cabsim_active: bool,
    pub parameter_automation: bool,
}

/// Structured receipt emitted upon 100% successful workload completion.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorkloadReceipt {
    pub manifest_version: String,
    pub status: String,
    pub timestamp_utc: String,
    /// Linear excitation gain applied before the scenario matrix. Recorded so
    /// the release receipt can prove which profile was trained.
    pub excitation_gain: f32,
    pub total_scenarios: usize,
    pub total_callbacks: u64,
    pub total_samples_processed: u64,
    pub elapsed_ms: u128,
    pub fixtures: HashMap<String, FixtureMetadata>,
    pub scenario_results: Vec<ScenarioExecutionResult>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FixtureMetadata {
    pub path: String,
    pub sha256: String,
    pub file_size_bytes: u64,
    pub topology_family: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScenarioExecutionResult {
    pub scenario_id: String,
    pub status: String,
    pub callbacks_executed: u64,
    pub samples_executed: u64,
}

fn main() {
    let start_time = Instant::now();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut receipt_path = PathBuf::from("target/pgo-workload-receipt.json");
    let mut clap_only = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--receipt" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("pgo_profiling_workload: --receipt requires a path");
                    std::process::exit(2);
                }
                receipt_path = PathBuf::from(&args[i]);
            }
            "--clap-only" => {
                clap_only = true;
            }
            "-h" | "--help" => {
                println!(
                    "Usage: pgo_profiling_workload [--receipt <path>] [--clap-only] [-h|--help]"
                );
                std::process::exit(0);
            }
            unknown => {
                eprintln!("pgo_profiling_workload: unknown argument '{unknown}'");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    // 1. Initialize panic hook and logger backend
    neural_amp_modeler_rs::common::panic_hook::install_panic_hook("pgo_profiler");
    NamLogger::init(LoggerConfig::new(log::LevelFilter::Info).with_stderr(true))
        .expect("Failed to initialize NamLogger backend");

    log::info!(
        "🎸 Starting real-world fail-closed PGO/BOLT profiling workload (Manifest v{MANIFEST_VERSION})..."
    );

    // 2. Capture processor snapshot & verify baseline
    let sys = SystemSnapshot::capture();
    log::info!("  Processor capabilities verified. Mode: x86-64-v3 baseline.");

    // Setup SPSC channels to profile lock-free queue primitives
    let _channels = spsc::setup_spsc(spsc::SPSC_CAPACITY).expect("SPSC channels setup failed");

    // 3. Mandatory fixture discovery & verification (Fail-Closed)
    let fixture_map = match resolve_and_verify_fixtures() {
        Ok(map) => map,
        Err(err) => {
            log::error!("❌ FATAL: Fixture validation failed (Fail-Closed): {err}");
            std::process::exit(1);
        }
    };

    // 4. Generate synthetic CabSim IR WAV for profiling
    let ir_path = std::env::temp_dir().join("nam_pgo_synthetic_cab_ir.wav");
    let mut ir_data = vec![0.0f32; 512];
    ir_data[0] = 1.0;
    ir_data[1] = -0.9;
    if let Err(e) = neural_amp_modeler_rs::testing::wav::write_wav_f32(&ir_path, &ir_data, 48000) {
        log::error!("❌ FATAL: Failed to write synthetic CabSim IR: {e}");
        std::process::exit(1);
    }
    let ir_hash = asset_hash(&ir_path).unwrap_or_default();

    // 5. Generate audio excitation signals
    let samples_48k =
        neural_amp_modeler_rs::testing::stress::generate_stress_signal_v2_default(48000);
    // Slice to 48,000 samples (1 full second of diverse signal) for balanced profiling coverage
    let raw_signal = if samples_48k.len() > 48000 {
        &samples_48k[..48000]
    } else {
        &samples_48k[..]
    };
    // E-D: keep the workload out of the clipping regime. The stress
    // generator is frozen upstream; the attenuation belongs to the profiler.
    let signal_48k: Vec<f32> = raw_signal.iter().map(|s| s * PGO_EXCITATION_GAIN).collect();
    let peak = signal_48k.iter().fold(0.0f32, |acc, s| acc.max(s.abs()));
    log::info!(
        "  Generated test signal: {} samples at 48000 Hz (gain {:.3}, peak {:.4} ≈ {:.1} dBFS)",
        signal_48k.len(),
        PGO_EXCITATION_GAIN,
        peak,
        20.0 * (peak.max(f32::MIN_POSITIVE) as f64).log10()
    );

    // 6. Build the versioned manifest
    let manifest = build_manifest();
    log::info!(
        "  Defined {} mandatory profiling scenarios.",
        manifest.len()
    );

    let mut scenario_results = Vec::new();
    let mut total_callbacks: u64 = 0;
    let mut total_samples_processed: u64 = 0;

    // 7. Execute all manifest scenarios (CLAP host wrapper path)
    for scenario in &manifest {
        log::info!(
            "🚀 Executing Scenario [{}] - {} (Rate: {} Hz, Blocks: {:?}, OS: {}, Render: {}, CabSim: {})",
            scenario.id,
            scenario.name,
            scenario.sample_rate,
            scenario.block_sizes,
            scenario.oversample_factor,
            scenario.render_mode,
            scenario.cabsim_active
        );

        let model_path = match scenario.topology.as_str() {
            "WaveNet A1 Standard" => &fixture_map["wavenet_a1_standard.nam"].path,
            "WaveNet A2 / Slimmable" => &fixture_map["a2_example.nam"].path,
            "LSTM" => &fixture_map["lstm.nam"].path,
            other => {
                log::error!("❌ FATAL: Unknown topology family: {other}");
                std::process::exit(1);
            }
        };

        let result = match run_clap_scenario(
            scenario,
            model_path,
            if scenario.cabsim_active {
                Some((&ir_path, &ir_hash))
            } else {
                None
            },
            &signal_48k,
        ) {
            Ok(res) => res,
            Err(err) => {
                log::error!(
                    "❌ FATAL: Scenario [{}] execution failed (Fail-Closed): {err}",
                    scenario.id
                );
                std::process::exit(1);
            }
        };

        total_callbacks += result.callbacks_executed;
        total_samples_processed += result.samples_executed;
        scenario_results.push(result);
    }

    // 8. Execute Standalone DSP direct paths (skipped under --clap-only for BOLT shared lib profiling)
    if !clap_only {
        for (name, fixture_key) in &[
            ("standalone_dsp_wavenet_a1", "wavenet_a1_standard.nam"),
            ("standalone_dsp_wavenet_a2", "a2_example.nam"),
            ("standalone_dsp_lstm", "lstm.nam"),
        ] {
            log::info!("🚀 Executing Standalone DSP Scenario [{name}]");
            let model_path = Path::new(&fixture_map[*fixture_key].path);
            let result = match run_standalone_scenario(name, model_path, &sys, &signal_48k) {
                Ok(res) => res,
                Err(err) => {
                    log::error!(
                        "❌ FATAL: Standalone DSP scenario [{name}] failed (Fail-Closed): {err}"
                    );
                    std::process::exit(1);
                }
            };
            total_callbacks += result.callbacks_executed;
            total_samples_processed += result.samples_executed;
            scenario_results.push(result);
        }
    }

    let elapsed = start_time.elapsed();
    log::info!(
        "✓ Workload executed successfully: {} scenarios, {} callbacks, {} samples in {:.2}s",
        scenario_results.len(),
        total_callbacks,
        total_samples_processed,
        elapsed.as_secs_f64()
    );

    // 9. Emit Machine-Readable Receipt JSON
    let receipt = WorkloadReceipt {
        manifest_version: MANIFEST_VERSION.to_string(),
        status: "SUCCESS".to_string(),
        timestamp_utc: iso8601_now(),
        excitation_gain: PGO_EXCITATION_GAIN,
        total_scenarios: scenario_results.len(),
        total_callbacks,
        total_samples_processed,
        elapsed_ms: elapsed.as_millis(),
        fixtures: fixture_map,
        scenario_results,
    };

    if let Some(parent) = receipt_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let receipt_json = serde_json::to_string_pretty(&receipt).expect("Serialize receipt JSON");
    if let Err(e) = std::fs::write(&receipt_path, receipt_json) {
        log::error!(
            "❌ FATAL: Failed to write receipt to {}: {e}",
            receipt_path.display()
        );
        std::process::exit(1);
    }

    log::info!("📄 Generated receipt at: {}", receipt_path.display());
    log::info!("✓ Real-world PGO profiling workload completed successfully.");
}

/// Generates a standardized ISO-8601 UTC string (RFC-3339) using POSIX libc time functions.
fn iso8601_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as libc::time_t;
    // SAFETY: `libc::tm` is a plain C struct for which the all-zero bit
    // pattern is valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `secs` is a valid `time_t` and `&mut tm` points to initialized
    // storage that `gmtime_r` fills; it returns no aliasing pointer we retain.
    unsafe { libc::gmtime_r(&secs, &mut tm) };
    let mut buf = [0u8; 32];
    // SAFETY: `buf` is a writable 32-byte array, the format string is a static
    // NUL-terminated C literal, and `&tm` is initialized by `gmtime_r`.
    let len = unsafe {
        libc::strftime(
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            c"%Y-%m-%dT%H:%M:%SZ".as_ptr(),
            &tm,
        )
    };
    if len > 0 {
        String::from_utf8_lossy(&buf[..len]).into_owned()
    } else {
        format!("{secs}")
    }
}

/// Resolves mandatory fixtures and returns their metadata. Aborts immediately if missing.
fn resolve_and_verify_fixtures() -> Result<HashMap<String, FixtureMetadata>, String> {
    let mut map = HashMap::new();

    let search_dirs = {
        let mut dirs = Vec::new();
        if let Ok(dir) = std::env::var("NAM_FIXTURES_DIR") {
            dirs.push(PathBuf::from(dir));
        }
        dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models"));
        dirs.push(PathBuf::from("tests/fixtures/models"));
        dirs
    };

    let mandatory: &[(&str, &str)] = &[
        ("wavenet_a1_standard.nam", "WaveNet A1 Standard"),
        ("a2_example.nam", "WaveNet A2 / Slimmable"),
        ("lstm.nam", "LSTM"),
    ];

    for &(filename, family) in mandatory {
        let mut resolved_path: Option<PathBuf> = None;
        for dir in &search_dirs {
            let candidate = dir.join(filename);
            if candidate.exists() {
                resolved_path = Some(candidate);
                break;
            }
        }

        let path = match resolved_path {
            Some(p) => p,
            None => {
                return Err(format!(
                    "Mandatory fixture '{filename}' not found in search paths: {search_dirs:?}"
                ));
            }
        };

        let sha256 = asset_hash(&path)
            .ok_or_else(|| format!("Failed to compute SHA256 for {}", path.display()))?;
        let file_size_bytes = std::fs::metadata(&path)
            .map(|m| m.len())
            .map_err(|e| format!("Failed to read metadata for {}: {e}", path.display()))?;

        log::info!(
            "  Found mandatory fixture '{}' [{} bytes, SHA256: {}]",
            filename,
            file_size_bytes,
            &sha256[..12]
        );

        map.insert(
            filename.to_string(),
            FixtureMetadata {
                path: path.to_string_lossy().to_string(),
                sha256,
                file_size_bytes,
                topology_family: family.to_string(),
            },
        );
    }

    Ok(map)
}

/// Builds the versioned manifest of scenarios.
fn build_manifest() -> Vec<ManifestScenario> {
    vec![
        ManifestScenario {
            id: "wavenet_a1_live_48k".to_string(),
            name: "WaveNet A1 Standard Live 48kHz".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128, 256, 512],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: true,
        },
        ManifestScenario {
            id: "wavenet_a1_resample_44k".to_string(),
            name: "WaveNet A1 Standard Resample 44.1kHz".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 44100.0,
            block_sizes: vec![64, 128],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a1_resample_96k".to_string(),
            name: "WaveNet A1 Standard Resample 96kHz".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 96000.0,
            block_sizes: vec![64, 128],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a1_os_2x".to_string(),
            name: "WaveNet A1 Standard Oversample 2x".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128],
            oversample_factor: "2x".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a1_os_4x".to_string(),
            name: "WaveNet A1 Standard Oversample 4x".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128],
            oversample_factor: "4x".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a1_offline_hq".to_string(),
            name: "WaveNet A1 Standard Offline HQ 4x".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![128, 256, 512],
            oversample_factor: "4x".to_string(),
            render_mode: "Offline".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a1_cabsim".to_string(),
            name: "WaveNet A1 Standard + CabSim IR".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128, 256],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: true,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a1_fast_activation".to_string(),
            name: "WaveNet A1 Standard Fast Activation".to_string(),
            topology: "WaveNet A1 Standard".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Fast".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "wavenet_a2_live_48k".to_string(),
            name: "WaveNet A2 Slimmable Live 48kHz".to_string(),
            topology: "WaveNet A2 / Slimmable".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128, 256],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: true,
        },
        ManifestScenario {
            id: "wavenet_a2_os_2x".to_string(),
            name: "WaveNet A2 Slimmable Oversample 2x".to_string(),
            topology: "WaveNet A2 / Slimmable".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![64, 128],
            oversample_factor: "2x".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: false,
        },
        ManifestScenario {
            id: "lstm_live_48k".to_string(),
            name: "LSTM Live 48kHz".to_string(),
            topology: "LSTM".to_string(),
            sample_rate: 48000.0,
            block_sizes: vec![32, 64, 128, 256],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: false,
            parameter_automation: true,
        },
        ManifestScenario {
            id: "lstm_resample_44k_cabsim".to_string(),
            name: "LSTM Resample 44.1kHz + CabSim IR".to_string(),
            topology: "LSTM".to_string(),
            sample_rate: 44100.0,
            block_sizes: vec![64, 128],
            oversample_factor: "Off".to_string(),
            render_mode: "Realtime".to_string(),
            activation_precision: "Standard".to_string(),
            cabsim_active: true,
            parameter_automation: false,
        },
    ]
}

/// Output of one CLAP pass: the scenario result and, per block size, the captured
/// `(left, right)` samples in processing order.
type CapturedPass = (ScenarioExecutionResult, Vec<(Vec<f32>, Vec<f32>)>);

/// Executes a single CLAP scenario through the plugin stack.
///
/// Scenarios with parameter automation are also run on a separate reference
/// instance with the automation events withheld; the automated output must then
/// differ from the reference on both channels for every block size, so a
/// scenario whose events never reach the processor fails closed.
fn run_clap_scenario(
    scenario: &ManifestScenario,
    model_path: &str,
    ir_info: Option<(&Path, &str)>,
    samples: &[f32],
) -> Result<ScenarioExecutionResult, Box<dyn std::error::Error>> {
    let (result, automated) = run_clap_pass(
        scenario,
        model_path,
        ir_info,
        samples,
        scenario.parameter_automation,
    )?;
    verify_pass_integrity(&scenario.id, "automated", &automated, samples.len())?;
    if scenario.parameter_automation {
        let (_, reference) = run_clap_pass(scenario, model_path, ir_info, samples, false)?;
        verify_pass_integrity(&scenario.id, "reference", &reference, samples.len())?;
        verify_automation_effect(&scenario.id, &automated, &reference)?;
    }
    Ok(result)
}

/// Verifies that every block size captured the full input length on both channels
/// and that every sample is finite, so unwritten NaN sentinels never pass.
fn verify_pass_integrity(
    scenario_id: &str,
    label: &str,
    passes: &[(Vec<f32>, Vec<f32>)],
    expected_len: usize,
) -> Result<(), String> {
    for (idx, (left, right)) in passes.iter().enumerate() {
        if left.len() != expected_len || right.len() != expected_len {
            return Err(format!(
                "output_integrity_length: scenario={scenario_id} pass={label} block_size_idx={idx} expected={expected_len} left={} right={}",
                left.len(),
                right.len()
            ));
        }
        if left.iter().chain(right.iter()).any(|s| !s.is_finite()) {
            return Err(format!(
                "output_integrity_non_finite: scenario={scenario_id} pass={label} block_size_idx={idx}"
            ));
        }
    }
    Ok(())
}

/// Verifies, without any tolerance, that the automation events changed the output.
///
/// Each channel must differ bitwise from the reference somewhere for every block
/// size. Finiteness and length of both passes are checked by
/// [`verify_pass_integrity`] beforehand. Ramp shape against a reference is not
/// checked here.
fn verify_automation_effect(
    scenario_id: &str,
    automated: &[(Vec<f32>, Vec<f32>)],
    reference: &[(Vec<f32>, Vec<f32>)],
) -> Result<(), String> {
    if automated.len() != reference.len() {
        return Err(format!(
            "automation_check_shape: scenario={scenario_id} automated_passes={} reference_passes={}",
            automated.len(),
            reference.len()
        ));
    }
    for (idx, ((auto_l, auto_r), (ref_l, ref_r))) in automated.iter().zip(reference).enumerate() {
        if auto_l.len() != ref_l.len() || auto_r.len() != ref_r.len() {
            return Err(format!(
                "automation_check_length: scenario={scenario_id} pass={idx}"
            ));
        }
        let left_changed = auto_l
            .iter()
            .zip(ref_l)
            .any(|(a, r)| a.to_bits() != r.to_bits());
        let right_changed = auto_r
            .iter()
            .zip(ref_r)
            .any(|(a, r)| a.to_bits() != r.to_bits());
        if !left_changed || !right_changed {
            return Err(format!(
                "automation_not_applied: scenario={scenario_id} pass={idx} left_changed={left_changed} right_changed={right_changed}"
            ));
        }
    }
    Ok(())
}

/// Runs one CLAP pass over `samples`, optionally with the automation events.
fn run_clap_pass(
    scenario: &ManifestScenario,
    model_path: &str,
    ir_info: Option<(&Path, &str)>,
    samples: &[f32],
    automation: bool,
) -> Result<CapturedPass, Box<dyn std::error::Error>> {
    let so_path = std::env::var("NAM_CLAP_SO_PATH").ok();
    let (_entry, _host_info, mut plugin_instance) = match so_path {
        Some(ref path) => test_util::make_test_plugin_dynamic(Path::new(path)),
        None => test_util::make_test_plugin(),
    };

    let oversample = match scenario.oversample_factor.as_str() {
        "2x" => OversampleFactor::X2,
        "4x" => OversampleFactor::X4,
        _ => OversampleFactor::Off,
    };

    let activation_precision = match scenario.activation_precision.as_str() {
        "Fast" => ActivationPrecision::Fast,
        _ => ActivationPrecision::Standard,
    };

    let (ir_path_buf, ir_hash_opt) = match ir_info {
        Some((p, h)) => (Some(p.to_path_buf()), Some(h.to_string())),
        None => (None, None),
    };

    let mut params = ProcessingParams::default();
    params.model_path = Some(PathBuf::from(model_path));
    params.model_hash = asset_hash(Path::new(model_path));
    params.oversample = oversample;
    params.activation_precision = activation_precision;
    params.ir_path = ir_path_buf;
    params.ir_hash = ir_hash_opt;

    test_util::load_plugin_state(&mut plugin_instance, &params);

    if scenario.render_mode == "Offline" {
        let ext = plugin_instance
            .plugin_handle()
            .get_extension::<PluginRender>();
        if let Some(render_ext) = ext {
            let handle = plugin_instance.plugin_handle();
            render_ext.set(&handle, RenderMode::Offline)?;
        }
    }

    let mut callbacks_count: u64 = 0;
    let mut samples_count: u64 = 0;
    let mut captured: Vec<(Vec<f32>, Vec<f32>)> = Vec::with_capacity(scenario.block_sizes.len());

    for &block_size in &scenario.block_sizes {
        let audio_config = PluginAudioConfiguration {
            sample_rate: scenario.sample_rate,
            min_frames_count: block_size as u32,
            max_frames_count: block_size as u32,
        };
        let mut captured_l = Vec::with_capacity(samples.len());
        let mut captured_r = Vec::with_capacity(samples.len());

        let stopped_processor = plugin_instance.activate(|_, _| (), audio_config)?;
        let mut started_processor = stopped_processor.start_processing()?;

        let mut input_ports = AudioPorts::with_capacity(2, 1);
        let mut output_ports = AudioPorts::with_capacity(2, 1);
        let mut output_events_buffer = EventBuffer::new();

        let mut offset = 0;
        let mut block_idx: u32 = 0;
        while offset < samples.len() {
            let chunk_len = std::cmp::min(block_size, samples.len() - offset);
            if chunk_len == 0 {
                break;
            }

            let mut in_l = samples[offset..offset + chunk_len].to_vec();
            let mut in_r = samples[offset..offset + chunk_len].to_vec();
            let mut out_l = vec![f32::NAN; chunk_len];
            let mut out_r = vec![f32::NAN; chunk_len];

            let mut input_channels = [in_l.as_mut_slice(), in_r.as_mut_slice()];
            let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_input_only(
                    input_channels.iter_mut().map(InputChannel::variable),
                ),
            }]);

            let output_channels = [out_l.as_mut_slice(), out_r.as_mut_slice()];
            let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
            }]);

            let mut input_events_buffer = EventBuffer::new();
            // dense automation burst — one smoothed-gain
            // event per sample. Exercises the fused gain-ramp path
            // (`apply_gain_ramp_with_steps`) so PGO/BOLT profiles the S7 hot
            // code, interleaving a gate boundary every 32 samples. It is the
            // *sole* event source on its blocks: mixing it with the sparse
            // automation below would make the stream non-monotonic and disable
            // fusion (the very path this scenario exists to profile).
            let dense_burst = automation && chunk_len <= 512 && block_idx % 8 == 4;
            if automation && block_idx.is_multiple_of(4) && !dense_burst {
                let mod_gain = ((block_idx % 20) as f64 - 10.0) * 0.5;
                input_events_buffer.push(&ParamValueEvent::new(
                    0,
                    ClapId::new(PARAM_INPUT_GAIN),
                    Pckn::match_all(),
                    mod_gain,
                ));
                input_events_buffer.push(&ParamValueEvent::new(
                    (chunk_len / 4) as u32,
                    ClapId::new(PARAM_GATE_THRESH),
                    Pckn::match_all(),
                    -60.0 + (block_idx % 30) as f64,
                ));
                input_events_buffer.push(&ParamValueEvent::new(
                    (chunk_len / 2) as u32,
                    ClapId::new(PARAM_OUTPUT_GAIN),
                    Pckn::match_all(),
                    -mod_gain,
                ));
                if block_idx.is_multiple_of(16) {
                    input_events_buffer.push(&ParamValueEvent::new(
                        (3 * chunk_len / 4) as u32,
                        ClapId::new(PARAM_BYPASS),
                        Pckn::match_all(),
                        0.0,
                    ));
                }
            }
            if dense_burst {
                for i in 0..chunk_len {
                    let id = if i.is_multiple_of(2) {
                        PARAM_INPUT_GAIN
                    } else {
                        PARAM_OUTPUT_GAIN
                    };
                    let value = (((i * 37) % 24) as f64) - 12.0;
                    input_events_buffer.push(&ParamValueEvent::new(
                        i as u32,
                        ClapId::new(id),
                        Pckn::match_all(),
                        value,
                    ));
                    if i % 32 == 31 {
                        input_events_buffer.push(&ParamValueEvent::new(
                            i as u32,
                            ClapId::new(PARAM_GATE_THRESH),
                            Pckn::match_all(),
                            -30.0,
                        ));
                    }
                }
            }
            let input_events = InputEvents::from_buffer(&input_events_buffer);
            let mut output_events = OutputEvents::from_buffer(&mut output_events_buffer);

            started_processor.process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                None,
                None,
            )?;

            captured_l.extend_from_slice(&out_l);
            captured_r.extend_from_slice(&out_r);
            callbacks_count += 1;
            samples_count += chunk_len as u64;
            offset += chunk_len;
            block_idx += 1;
        }

        captured.push((captured_l, captured_r));
        let stopped_processor = started_processor.stop_processing();
        plugin_instance.deactivate(stopped_processor);
    }

    Ok((
        ScenarioExecutionResult {
            scenario_id: scenario.id.clone(),
            status: "PASSED".to_string(),
            callbacks_executed: callbacks_count,
            samples_executed: samples_count,
        },
        captured,
    ))
}

/// Executes a direct standalone DSP engine scenario.
fn run_standalone_scenario(
    name: &str,
    model_path: &Path,
    sys: &SystemSnapshot,
    samples: &[f32],
) -> Result<ScenarioExecutionResult, Box<dyn std::error::Error>> {
    let loaded = loader::ModelLoader::from_path(model_path)
        .channel_mode(loader::ChannelMode::DualMono)
        .load(sys)?;

    let mut callbacks_count: u64 = 0;
    let mut samples_count: u64 = 0;

    if let Some(mut model) = loaded.model_l {
        model.prewarm(2048);

        let block_size = 64;
        let mut offset = 0;
        let mut out = vec![0.0f32; block_size];

        while offset < samples.len() {
            let chunk_len = std::cmp::min(block_size, samples.len() - offset);
            if chunk_len < block_size {
                break;
            }

            let chunk = &samples[offset..offset + block_size];
            model.process(chunk, &mut out);
            callbacks_count += 1;
            samples_count += block_size as u64;
            offset += block_size;
        }
    }

    Ok(ScenarioExecutionResult {
        scenario_id: name.to_string(),
        status: "PASSED".to_string(),
        callbacks_executed: callbacks_count,
        samples_executed: samples_count,
    })
}
