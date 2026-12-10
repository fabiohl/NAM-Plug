// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Reference parity harness for the scenario matrix in `docs/reference-parity.md`.
//!
//! Both tests are `#[ignore]` and run explicitly with `-- --ignored`:
//!
//! - `self_reference_control_matches_identical_instance` replaces the reference by a second
//!   in-process NAM-Plug instance with identical configuration. It must agree with the test
//!   instance to an ESR below `1e-12` for every runnable cell. It validates the harness, not
//!   the product.
//! - `external_reference_parity` compares NAM-Plug with operator-provided reference renders in
//!   `NAM_REFERENCE_RENDER_DIR`. Missing renders and cells without a fixture are GAPs, and the
//!   test fails while any GAP remains. Metrics are reported and not thresholded.

use clack_host::events::event_types::ParamValueEvent;
use clack_host::prelude::*;
use nam_plug::clap::extensions::calibration::{CalibrationConfig, OutputMode};
use nam_plug::clap::extensions::gate_mode::GateMode;
use nam_plug::clap::extensions::params::{PARAM_DC_BLOCKER, PARAM_GATE_ACTIVE};
use nam_plug::clap::test_util;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::testing::perceptual::{compute_esr, compute_snr_db};
use neural_amp_modeler_rs::testing::wav::{read_wav_f32, write_wav_f32};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use clack_extensions::state::PluginState;

const WAVENET: &str = "wavenet_a1_standard.nam";
const LSTM: &str = "lstm.nam";
const IR: &str = "cabsim_ir_pgo.wav";
const GATE_THRESHOLD_DB: f32 = -70.0;
const CALIBRATION_LEVEL_DBU: f32 = 12.0;
const LAG_MAX: isize = 64;
// Measured: identical instances give ESR 0.0 for all eight control renders (P01 to P04, two signals).
const CONTROL_ESR_MAX: f64 = 1e-12;
const SIGNALS: [&str; 2] = ["sweep", "burst"];

#[derive(Clone, Copy)]
struct Cell {
    id: &'static str,
    sample_rate: u32,
    block: usize,
    model: &'static str,
    gate_active: bool,
    calibrate: bool,
}

const CELLS: [Cell; 4] = [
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
];

const UNRUNNABLE_CELLS: [(&str, &str); 1] = [(
    "P05",
    "GAP: no ConvNet model in tests/fixtures/models (96 kHz, block 64)",
)];

fn target_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("reference-parity")
}

fn stimulus(signal: &str, sample_rate: u32) -> Vec<f32> {
    let n = sample_rate as usize;
    match signal {
        "sweep" => log_sweep(n, f64::from(sample_rate), 20.0, 20_000.0, 0.25),
        "burst" => burst(n, sample_rate as usize),
        other => panic!("unknown signal {other}"),
    }
}

fn log_sweep(n: usize, sample_rate: f64, f0: f64, f1: f64, amp: f64) -> Vec<f32> {
    let duration = n as f64 / sample_rate;
    let k = f1 / f0;
    (0..n)
        .map(|i| {
            let t = i as f64 / sample_rate;
            let phase =
                2.0 * std::f64::consts::PI * f0 * duration / k.ln() * (k.powf(t / duration) - 1.0);
            (amp * phase.sin()) as f32
        })
        .collect()
}

struct XorShift32(u32);

impl XorShift32 {
    fn next_unit(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

const BURST_LEVELS_DBFS: [f64; 8] = [-70.0, -60.0, -50.0, -40.0, -30.0, -20.0, -12.0, -6.0];

fn burst(n: usize, sample_rate: usize) -> Vec<f32> {
    let segment = sample_rate / 10;
    let mut rng = XorShift32(0x9E37_79B9);
    (0..n)
        .map(|i| {
            let seg = i / segment;
            let level_db = if seg % 2 == 1 {
                -90.0
            } else {
                BURST_LEVELS_DBFS[(seg / 2) % BURST_LEVELS_DBFS.len()]
            };
            (10.0_f64.powf(level_db / 20.0) as f32) * rng.next_unit()
        })
        .collect()
}

fn write_stimuli(dir: &Path) -> Vec<PathBuf> {
    std::fs::create_dir_all(dir).expect("create stimulus dir");
    let mut written = Vec::new();
    for cell in CELLS {
        for signal in SIGNALS {
            let path = dir.join(format!("{signal}_{}.wav", cell.sample_rate));
            if written.contains(&path) {
                continue;
            }
            let samples = stimulus(signal, cell.sample_rate);
            write_wav_f32(&path, &samples, cell.sample_rate).expect("write stimulus");
            written.push(path);
        }
    }
    written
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

struct Comparison {
    esr: f64,
    snr_db: f64,
    rms_ref_dbfs: f64,
    rms_test_dbfs: f64,
    lag: isize,
}

fn overlap<'a>(reference: &'a [f32], test: &'a [f32], lag: isize) -> (&'a [f32], &'a [f32]) {
    if lag >= 0 {
        let l = lag as usize;
        (&reference[..reference.len() - l], &test[l..])
    } else {
        let l = (-lag) as usize;
        (&reference[l..], &test[..test.len() - l])
    }
}

fn rms_dbfs(x: &[f32]) -> f64 {
    let power = x.iter().map(|&v| f64::from(v) * f64::from(v)).sum::<f64>() / x.len() as f64;
    10.0 * power.log10()
}

fn compare(reference: &[f32], test: &[f32]) -> Comparison {
    let mut best = (f64::INFINITY, 0_isize);
    for lag in -LAG_MAX..=LAG_MAX {
        let (r, t) = overlap(reference, test, lag);
        let esr = compute_esr(r, t);
        if esr < best.0 {
            best = (esr, lag);
        }
    }
    let (r, t) = overlap(reference, test, best.1);
    Comparison {
        esr: best.0,
        snr_db: compute_snr_db(r, t),
        rms_ref_dbfs: rms_dbfs(r),
        rms_test_dbfs: rms_dbfs(t),
        lag: best.1,
    }
}

fn json_number(v: f64) -> serde_json::Value {
    if v.is_finite() {
        serde_json::json!(v)
    } else {
        serde_json::json!(format!("{v}"))
    }
}

fn emit(record: serde_json::Value) {
    let Some(path) = std::env::var_os("NAM_METRICS_JSONL") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{record}");
    }
}

fn report(suite: &str, cell: Cell, signal: &str, cmp: &Comparison) {
    emit(serde_json::json!({
        "kind": "fidelity",
        "suite": suite,
        "cell": cell.id,
        "signal": signal,
        "sample_rate": cell.sample_rate,
        "block": cell.block,
        "esr": json_number(cmp.esr),
        "snr_db": json_number(cmp.snr_db),
        "rms_ref_dbfs": json_number(cmp.rms_ref_dbfs),
        "rms_test_dbfs": json_number(cmp.rms_test_dbfs),
        "delta_rms_db": json_number(cmp.rms_test_dbfs - cmp.rms_ref_dbfs),
        "lag": cmp.lag,
    }));
}

fn read_reference(path: &Path, cell: Cell, signal: &str) -> Result<Vec<f32>, String> {
    let (samples, rate) = read_wav_f32(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if rate != cell.sample_rate {
        return Err(format!(
            "{}__{signal}: sample rate {rate}, expected {}",
            cell.id, cell.sample_rate
        ));
    }
    Ok(samples)
}

#[test]
#[ignore] // long: renders every runnable cell in-process, twice per signal
fn self_reference_control_matches_identical_instance() {
    let dir = target_dir().join("control");
    std::fs::create_dir_all(&dir).expect("create control dir");

    let mut failures = Vec::new();
    for cell in CELLS {
        for signal in SIGNALS {
            let input = stimulus(signal, cell.sample_rate);
            let test_render = render_cell(cell, &input);
            let ref_render = render_cell(cell, &input);
            let ref_path = dir.join(format!("{}__{signal}.wav", cell.id));
            write_wav_f32(&ref_path, &ref_render, cell.sample_rate)
                .expect("write control reference");

            let reference =
                read_reference(&ref_path, cell, signal).expect("read control reference");
            let cmp = compare(&reference, &test_render);
            report("reference_parity_control", cell, signal, &cmp);
            eprintln!(
                "control {}__{signal}: esr={:.3e} snr={:.2} dB lag={}",
                cell.id, cmp.esr, cmp.snr_db, cmp.lag
            );
            if cmp.esr >= CONTROL_ESR_MAX {
                failures.push(format!("{}__{signal}: esr={:.3e}", cell.id, cmp.esr));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "harness control diverged from identical instance (harness is wrong): {failures:?}"
    );

    let gate_off = render_cell(CELLS[0], &stimulus("burst", 48_000));
    let gate_on = render_cell(CELLS[1], &stimulus("burst", 48_000));
    let discrimination = compare(&gate_on, &gate_off);
    eprintln!(
        "negative control P02 vs P01 burst: esr={:.3e} delta_rms={:.3} dB",
        discrimination.esr,
        discrimination.rms_test_dbfs - discrimination.rms_ref_dbfs
    );
    // Measured: gate on versus gate off gives ESR 7.593e-2 on the burst signal; any positive value proves discrimination.
    assert!(
        discrimination.esr > 0.0,
        "harness failed to distinguish gate on from gate off on the burst signal"
    );
}

#[test]
#[ignore] // long: requires operator-provided reference renders
fn external_reference_parity() {
    let stimuli = write_stimuli(&target_dir().join("stimuli"));
    let stimuli_dir = target_dir().join("stimuli");
    eprintln!(
        "stimuli written to {} ({} files)",
        stimuli_dir.display(),
        stimuli.len()
    );

    let render_dir = std::env::var_os("NAM_REFERENCE_RENDER_DIR").map(PathBuf::from);
    let Some(render_dir) = render_dir else {
        panic!(
            "GAP reference-renders: NAM_REFERENCE_RENDER_DIR is not set; render {} with the reference and set the variable",
            stimuli_dir.display()
        );
    };

    let mut gaps: Vec<String> = UNRUNNABLE_CELLS
        .iter()
        .map(|(id, reason)| format!("{id}: {reason}"))
        .collect();
    let mut failures = Vec::new();

    for cell in CELLS {
        for signal in SIGNALS {
            let ref_path = render_dir.join(format!("{}__{signal}.wav", cell.id));
            if !ref_path.exists() {
                gaps.push(format!(
                    "{}__{signal}: missing {}",
                    cell.id,
                    ref_path.display()
                ));
                continue;
            }
            let reference = match read_reference(&ref_path, cell, signal) {
                Ok(samples) => samples,
                Err(e) => {
                    failures.push(e);
                    continue;
                }
            };
            let input = stimulus(signal, cell.sample_rate);
            if reference.len() != input.len() {
                failures.push(format!(
                    "{}__{signal}: length {} != stimulus length {}",
                    cell.id,
                    reference.len(),
                    input.len()
                ));
                continue;
            }
            let test_render = render_cell(cell, &input);
            let cmp = compare(&reference, &test_render);
            report("reference_parity", cell, signal, &cmp);
            eprintln!(
                "{}__{signal}: esr={:.3e} snr={:.2} dB rms_ref={:.2} rms_test={:.2} dBFS lag={}",
                cell.id, cmp.esr, cmp.snr_db, cmp.rms_ref_dbfs, cmp.rms_test_dbfs, cmp.lag
            );
        }
    }

    assert!(
        failures.is_empty() && gaps.is_empty(),
        "reference parity incomplete. failures={failures:?} gaps={gaps:?}"
    );
}
