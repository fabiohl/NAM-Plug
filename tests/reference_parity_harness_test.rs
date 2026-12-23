// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Reference parity harness for the scenario matrix in `docs/reference-parity.md`.
//!
//! Every test is `#[ignore]` and runs explicitly with `-- --ignored`. Measurement contracts
//! (strict WAV reading, finite samples, silence and energy rejection, alignment window, JSONL
//! output) live in `nam_plug::testing::reference_parity`; this file only renders and compares.
//!
//! - `self_reference_control_matches_identical_instance` replaces the reference by a second
//!   in-process NAM-Plug instance with identical configuration. It must agree with the test
//!   instance to an ESR below `1e-12` at lag zero, and the negative control must differ.
//!   It validates the harness, not the product.
//! - `external_reference_parity` compares every cell with operator-provided renders in
//!   `NAM_REFERENCE_RENDER_DIR`. Missing renders (including P05) and any failed measurement keep it red.
//! - `external_cell_p01` .. `external_cell_p05` run one cell. Their scope is `partial`: they
//!   never report the matrix as complete, and the omitted cells are listed as GAP.

use clack_host::events::event_types::ParamValueEvent;
use clack_host::prelude::*;
use nam_plug::clap::extensions::calibration::{CalibrationConfig, OutputMode};
use nam_plug::clap::extensions::gate_mode::GateMode;
use nam_plug::clap::extensions::params::{PARAM_DC_BLOCKER, PARAM_GATE_ACTIVE};
use nam_plug::clap::test_util;
use nam_plug::testing::reference_parity::{
    Comparison, Identity, LAG_WINDOW, Scope, Signal, append_record, compare, fidelity_record,
    read_render, sha256_hex,
};
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::testing::wav::write_wav_f32;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use clack_extensions::state::PluginState;

const WAVENET: &str = "wavenet_a1_standard.nam";
const LSTM: &str = "lstm.nam";
const CONVNET: &str = "convnet_test.nam";
const IR: &str = "cabsim_ir_pgo.wav";
const GATE_THRESHOLD_DB: f32 = -70.0;
const CALIBRATION_LEVEL_DBU: f32 = 12.0;
// Measured: identical instances give ESR 0.0 for all eight control renders (P01 to P04, two signals).
const CONTROL_ESR_MAX: f64 = 1e-12;

#[derive(Clone, Copy)]
struct Cell {
    id: &'static str,
    sample_rate: u32,
    block: usize,
    model: &'static str,
    gate_active: bool,
    calibrate: bool,
}

const CELLS: [Cell; 5] = [
    Cell {
        id: "P01",
        sample_rate: 48_000,
        block: 64,
        model: WAVENET,
        gate_active: false,
        calibrate: false,
    },
    Cell {
        id: "P02",
        sample_rate: 48_000,
        block: 64,
        model: WAVENET,
        gate_active: true,
        calibrate: false,
    },
    Cell {
        id: "P03",
        sample_rate: 48_000,
        block: 64,
        model: LSTM,
        gate_active: true,
        calibrate: true,
    },
    Cell {
        id: "P04",
        sample_rate: 44_100,
        block: 128,
        model: LSTM,
        gate_active: false,
        calibrate: false,
    },
    Cell {
        id: "P05",
        sample_rate: 96_000,
        block: 64,
        model: CONVNET,
        gate_active: false,
        calibrate: false,
    },
];

const UNRUNNABLE_CELLS: [(&str, &str); 0] = [];

fn target_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("reference-parity")
}

fn cell_config(cell: Cell) -> serde_json::Value {
    serde_json::json!({
        "model": cell.model,
        "gate_active": cell.gate_active,
        "gate_mode": "musical",
        "gate_threshold_db": GATE_THRESHOLD_DB,
        "calibrate_input": cell.calibrate,
        "calibration_level_dbu": CALIBRATION_LEVEL_DBU,
        "output_mode": "raw",
        "ir": IR,
        "ir_level_policy": "legacy-nam-plugin",
        "dc_blocker": true,
        "routing": "mono",
        "tone_stack": "off",
        "oversampling": "off",
    })
}

fn render_cell(cell: Cell, input: &[f32]) -> Vec<f32> {
    let model_path = test_util::model_path(cell.model);
    let ir_path = test_util::model_path(IR);

    let mut params = ProcessingParams::default();
    params.gate_threshold_db = GATE_THRESHOLD_DB;
    params.model_path = Some(model_path.clone());
    params.model_hash = test_util::asset_hash(&model_path);
    params.ir_path = Some(ir_path.clone());
    params.ir_hash = test_util::asset_hash(&ir_path);

    let calibration = CalibrationConfig {
        calibrate_input: cell.calibrate,
        input_calibration_level_dbu: CALIBRATION_LEVEL_DBU,
        output_mode: OutputMode::Raw,
    };
    let envelope = serde_json::json!({
        "version": 2,
        "params": params,
        "ir_level_policy": "legacy-nam-plugin",
        "calibration": calibration,
        "gate_mode": GateMode::Musical,
    });
    let state_bytes = serde_json::to_vec(&envelope).expect("serialize state");

    let (_entry, _host, mut instance) = test_util::make_test_plugin();
    {
        let state_ext = instance
            .plugin_handle()
            .get_extension::<PluginState>()
            .expect("PluginState");
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut Cursor::new(&state_bytes))
            .expect("load state");
    }
    let stopped = instance
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: f64::from(cell.sample_rate),
                min_frames_count: cell.block as u32,
                max_frames_count: cell.block as u32,
            },
        )
        .expect("activate");
    let mut processor = stopped.start_processing().expect("start_processing");

    let mut out = Vec::with_capacity(input.len());
    let mut out_l = vec![0.0f32; cell.block];
    let mut out_r = vec![0.0f32; cell.block];
    for (block_idx, chunk) in input.chunks(cell.block).enumerate() {
        let n = chunk.len();
        let mut in_l = chunk.to_vec();
        let mut in_r = chunk.to_vec();
        out_l[..n].fill(0.0);
        out_r[..n].fill(0.0);

        let mut input_ports = AudioPorts::with_capacity(2, 1);
        let mut output_ports = AudioPorts::with_capacity(2, 1);
        let mut in_ch = [&mut in_l[..], &mut in_r[..]];
        let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                in_ch.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let out_ch = [&mut out_l[..n], &mut out_r[..n]];
        let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
        }]);

        let mut events = EventBuffer::new();
        if block_idx == 0 {
            events.push(&param_event(
                PARAM_GATE_ACTIVE,
                f64::from(u8::from(cell.gate_active)),
            ));
            events.push(&param_event(PARAM_DC_BLOCKER, 1.0));
        }
        let in_events = InputEvents::from_buffer(&events);
        let mut out_events = OutputEvents::void();

        processor
            .process(
                &input_audio,
                &mut output_audio,
                &in_events,
                &mut out_events,
                None,
                None,
            )
            .expect("process");
        out.extend_from_slice(&out_l[..n]);
    }
    out
}

fn param_event(param_id: u32, value: f64) -> ParamValueEvent {
    ParamValueEvent::new(0, ClapId::new(param_id), Pckn::match_all(), value)
}

fn emit(record: &serde_json::Value) {
    let Some(path) = std::env::var_os("NAM_METRICS_JSONL") else {
        return;
    };
    append_record(Path::new(&path), record)
        .unwrap_or_else(|e| panic!("NAM_METRICS_JSONL: record not written: {e}"));
}

fn report(identity: &Identity<'_>, cmp: &Comparison) {
    emit(&fidelity_record(identity, cmp));
}

struct Stimulus {
    sample_rate: u32,
    signal: Signal,
    sha256: String,
}

/// Writes each stimulus once. A stimulus file that already exists must match the generator
/// byte for byte; a mismatch means the contract changed without a new signal name.
fn write_stimuli(dir: &Path) -> Vec<Stimulus> {
    std::fs::create_dir_all(dir).expect("create stimulus dir");
    let mut written: Vec<Stimulus> = Vec::new();
    for cell in CELLS {
        for signal in Signal::ALL {
            if written
                .iter()
                .any(|s| s.sample_rate == cell.sample_rate && s.signal == signal)
            {
                continue;
            }
            let path = dir.join(format!("{}_{}.wav", signal.name(), cell.sample_rate));
            let candidate = dir.join(format!(
                ".candidate_{}_{}.wav",
                signal.name(),
                cell.sample_rate
            ));
            let samples = signal.generate(cell.sample_rate);
            write_wav_f32(&candidate, &samples, cell.sample_rate)
                .expect("write stimulus candidate");
            let bytes = std::fs::read(&candidate).expect("read stimulus candidate");
            match std::fs::read(&path) {
                Ok(existing) => {
                    assert!(
                        existing == bytes,
                        "frozen stimulus {} differs from the generator; bump the signal name",
                        path.display()
                    );
                    std::fs::remove_file(&candidate).expect("remove stimulus candidate");
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::rename(&candidate, &path).expect("freeze stimulus");
                }
                Err(e) => panic!("read {}: {e}", path.display()),
            }
            written.push(Stimulus {
                sample_rate: cell.sample_rate,
                signal,
                sha256: sha256_hex(&bytes),
            });
        }
    }
    written
}

fn stimulus_sha(stimuli: &[Stimulus], sample_rate: u32, signal: Signal) -> String {
    stimuli
        .iter()
        .find(|s| s.sample_rate == sample_rate && s.signal == signal)
        .map(|s| s.sha256.clone())
        .expect("stimulus frozen for cell")
}

#[test]
#[ignore] // long: renders every runnable cell in-process, twice per signal
fn self_reference_control_matches_identical_instance() {
    let dir = target_dir().join("control");
    std::fs::create_dir_all(&dir).expect("create control dir");
    let stimuli = write_stimuli(&target_dir().join("stimuli"));

    let mut failures = Vec::new();
    for cell in CELLS {
        for signal in Signal::ALL {
            let input = signal.generate(cell.sample_rate);
            let test_render = render_cell(cell, &input);
            let ref_render = render_cell(cell, &input);
            let ref_path = dir.join(format!("{}__{}.wav", cell.id, signal.name()));
            write_wav_f32(&ref_path, &ref_render, cell.sample_rate)
                .expect("write control reference");

            let label = format!("{}__{}", cell.id, signal.name());
            let reference = match read_render(&ref_path, cell.sample_rate, input.len()) {
                Ok(samples) => samples,
                Err(e) => {
                    failures.push(format!("{label}: {e}"));
                    continue;
                }
            };
            let cmp = match compare(&reference, &test_render) {
                Ok(cmp) => cmp,
                Err(e) => {
                    failures.push(format!("{label}: {e}"));
                    continue;
                }
            };
            let ref_sha = sha256_hex(&std::fs::read(&ref_path).expect("read control reference"));
            report(
                &Identity {
                    suite: "reference_parity_control",
                    cell: cell.id,
                    signal: signal.name(),
                    sample_rate: cell.sample_rate,
                    block: cell.block,
                    scope: Scope::Full,
                    stimulus_sha256: &stimulus_sha(&stimuli, cell.sample_rate, signal),
                    reference_sha256: &ref_sha,
                    config: cell_config(cell),
                },
                &cmp,
            );
            eprintln!(
                "control {label}: esr={:.3e} snr={:.2} dB lag={} aligned={}",
                cmp.esr, cmp.snr_db, cmp.lag, cmp.aligned
            );
            if cmp.esr.is_nan() || cmp.esr >= CONTROL_ESR_MAX || cmp.lag != 0 || !cmp.aligned {
                failures.push(format!(
                    "{label}: esr={:.3e} lag={} aligned={}",
                    cmp.esr, cmp.lag, cmp.aligned
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "harness control diverged from identical instance (harness is wrong): {failures:?}"
    );

    let input = Signal::Burst.generate(48_000);
    let gate_off = render_cell(CELLS[0], &input);
    let gate_on = render_cell(CELLS[1], &input);
    let discrimination = compare(&gate_on, &gate_off).expect("negative control comparison");
    eprintln!(
        "negative control P02 vs P01 {}: esr={:.3e} delta_rms={:.3} dB",
        Signal::Burst.name(),
        discrimination.esr,
        discrimination.delta_rms_db
    );
    assert!(
        discrimination.esr > CONTROL_ESR_MAX,
        "harness failed to distinguish gate on from gate off on the burst signal"
    );
}

#[derive(Default)]
struct Outcome {
    failures: Vec<String>,
    gaps: Vec<String>,
}

fn external_run(selected: &[Cell], scope: Scope) {
    let stimuli_dir = target_dir().join("stimuli");
    let stimuli = write_stimuli(&stimuli_dir);
    eprintln!(
        "stimuli in {} ({} files, contract {})",
        stimuli_dir.display(),
        stimuli.len(),
        Signal::Burst.name()
    );

    let Some(render_dir) = std::env::var_os("NAM_REFERENCE_RENDER_DIR").map(PathBuf::from) else {
        panic!(
            "GAP reference-renders: NAM_REFERENCE_RENDER_DIR is not set; render {} with the reference and set the variable",
            stimuli_dir.display()
        );
    };

    let mut outcome = Outcome::default();
    if scope == Scope::Full {
        for (id, reason) in UNRUNNABLE_CELLS {
            outcome.gaps.push(format!("{id}: {reason}"));
        }
    }
    let omitted: Vec<&str> = CELLS
        .iter()
        .map(|c| c.id)
        .chain(UNRUNNABLE_CELLS.iter().map(|(id, _)| *id))
        .filter(|id| !selected.iter().any(|c| c.id == *id))
        .collect();

    for cell in selected {
        for signal in Signal::ALL {
            let label = format!("{}__{}", cell.id, signal.name());
            let ref_path = render_dir.join(format!("{label}.wav"));
            if !ref_path.is_file() {
                outcome
                    .gaps
                    .push(format!("{label}: missing {}", ref_path.display()));
                continue;
            }
            let input = signal.generate(cell.sample_rate);
            let reference = match read_render(&ref_path, cell.sample_rate, input.len()) {
                Ok(samples) => samples,
                Err(e) => {
                    outcome.failures.push(format!("{label}: {e}"));
                    continue;
                }
            };
            let test_render = render_cell(*cell, &input);
            let cmp = match compare(&reference, &test_render) {
                Ok(cmp) => cmp,
                Err(e) => {
                    outcome.failures.push(format!("{label}: {e}"));
                    continue;
                }
            };
            let ref_bytes = std::fs::read(&ref_path).expect("read reference render");
            report(
                &Identity {
                    suite: "reference_parity",
                    cell: cell.id,
                    signal: signal.name(),
                    sample_rate: cell.sample_rate,
                    block: cell.block,
                    scope,
                    stimulus_sha256: &stimulus_sha(&stimuli, cell.sample_rate, signal),
                    reference_sha256: &sha256_hex(&ref_bytes),
                    config: cell_config(*cell),
                },
                &cmp,
            );
            eprintln!(
                "{label}: esr={:.3e} snr={:.2} dB rms_ref={:.2} rms_test={:.2} dBFS lag={} mr_stft={:.4} aligned={}",
                cmp.esr,
                cmp.snr_db,
                cmp.rms_ref_dbfs,
                cmp.rms_test_dbfs,
                cmp.lag,
                cmp.mr_stft,
                cmp.aligned
            );
            if !cmp.aligned {
                outcome.failures.push(format!(
                    "{label}: best lag {} outside the ±{LAG_WINDOW} window; alignment not established",
                    cmp.lag
                ));
            }
        }
    }

    let selected_ids: Vec<&str> = selected.iter().map(|c| c.id).collect();
    eprintln!(
        "scope={} cells={selected_ids:?} omitted={omitted:?} (omitted cells are GAP, not PASS)",
        scope.as_str()
    );
    assert!(
        outcome.failures.is_empty() && outcome.gaps.is_empty(),
        "reference parity incomplete (scope={}). failures={:?} gaps={:?}",
        scope.as_str(),
        outcome.failures,
        outcome.gaps
    );
}

#[test]
#[ignore] // long: requires operator-provided reference renders for every cell
fn external_reference_parity() {
    external_run(&CELLS, Scope::Full);
}

#[test]
#[ignore] // operator renders for P01 only; partial scope
fn external_cell_p01() {
    external_run(&CELLS[0..1], Scope::Partial);
}

#[test]
#[ignore] // operator renders for P02 only; partial scope
fn external_cell_p02() {
    external_run(&CELLS[1..2], Scope::Partial);
}

#[test]
#[ignore] // operator renders for P03 only; partial scope
fn external_cell_p03() {
    external_run(&CELLS[2..3], Scope::Partial);
}

#[test]
#[ignore] // operator renders for P04 only; partial scope
fn external_cell_p04() {
    external_run(&CELLS[3..4], Scope::Partial);
}

#[test]
#[ignore] // operator renders for P05 only; partial scope
fn external_cell_p05() {
    external_run(&CELLS[4..5], Scope::Partial);
}
