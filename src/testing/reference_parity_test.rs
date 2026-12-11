// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use std::path::PathBuf;

fn wav_bytes(
    samples: &[u8],
    tag: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    block_align: u16,
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36u32 + samples.len() as u32).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&tag.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&rate.to_le_bytes());
    buf.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&bits.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    buf.extend_from_slice(samples);
    buf
}

fn float_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn valid_wav(samples: &[f32], rate: u32) -> Vec<u8> {
    wav_bytes(&float_bytes(samples), 3, 1, rate, 32, 4)
}

fn tone(n: usize) -> Vec<f32> {
    (0..n).map(|i| (0.01 * i as f32).sin() * 0.3).collect()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nam-parity-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn burst_declares_all_levels_within_one_second() {
    for rate in [44_100_u32, 48_000] {
        let samples = Signal::Burst.generate(rate);
        assert_eq!(samples.len(), rate as usize);
        let segment = burst_segment_len(rate);
        assert_eq!(segment * BURST_SEGMENTS_PER_SECOND as usize, rate as usize);
        for (k, &level) in BURST_LEVELS_DBFS.iter().enumerate() {
            let seg = 2 * k;
            assert_eq!(burst_level_dbfs(seg), level);
            let amplitude = 10.0_f64.powf(level / 20.0);
            let peak = samples[seg * segment..(seg + 1) * segment]
                .iter()
                .fold(0.0_f64, |m, &v| m.max(f64::from(v.abs())));
            assert!(
                peak <= amplitude * (1.0 + 1e-6),
                "level {level} peak {peak} above {amplitude}"
            );
            assert!(
                peak >= 0.9 * amplitude,
                "level {level} peak {peak} never reached {amplitude}"
            );
        }
    }
}

#[test]
fn burst_silence_segments_stay_at_minus_ninety() {
    let rate = 48_000_u32;
    let samples = Signal::Burst.generate(rate);
    let segment = burst_segment_len(rate);
    let silence = 10.0_f64.powf(BURST_SILENCE_DBFS / 20.0);
    for seg in (1..BURST_SEGMENTS_PER_SECOND as usize).step_by(2) {
        let peak = samples[seg * segment..(seg + 1) * segment]
            .iter()
            .fold(0.0_f64, |m, &v| m.max(f64::from(v.abs())));
        assert!(peak <= silence * (1.0 + 1e-6), "segment {seg} peak {peak}");
    }
}

#[test]
fn burst_is_deterministic() {
    assert_eq!(
        Signal::Burst.generate(48_000),
        Signal::Burst.generate(48_000)
    );
}

#[test]
fn signal_names_are_versioned() {
    assert_eq!(Signal::Sweep.name(), "sweep");
    assert_eq!(Signal::Burst.name(), "burst_v2");
}

#[test]
fn sweep_is_one_second_bounded_and_nonzero() {
    for rate in [44_100_u32, 48_000] {
        let samples = Signal::Sweep.generate(rate);
        assert_eq!(samples.len(), rate as usize);
        assert!(samples.iter().all(|v| v.is_finite()));
        let peak = samples.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        assert!(f64::from(peak) <= SWEEP_AMPLITUDE + 1e-6);
        assert!(energy(&samples) > 0.0);
    }
}

#[test]
fn decode_accepts_strict_mono_float() {
    let samples = tone(256);
    let decoded = decode_wav_f32_mono(&valid_wav(&samples, 48_000), 48_000).expect("valid");
    assert_eq!(decoded, samples);
}

#[test]
fn decode_rejects_each_contract_violation() {
    let samples = float_bytes(&tone(256));
    let cases: [(&str, Vec<u8>, u32, &str); 8] = [
        (
            "pcm tag",
            wav_bytes(&samples, 1, 1, 48_000, 32, 4),
            48_000,
            "format tag",
        ),
        (
            "stereo",
            wav_bytes(&samples, 3, 2, 48_000, 32, 8),
            48_000,
            "channels",
        ),
        (
            "16 bit",
            wav_bytes(&samples, 3, 1, 48_000, 16, 2),
            48_000,
            "inconsistent layout",
        ),
        (
            "rate",
            wav_bytes(&samples, 3, 1, 44_100, 32, 4),
            48_000,
            "sample rate 44100",
        ),
        (
            "odd size",
            wav_bytes(&samples[..6], 3, 1, 48_000, 32, 4),
            48_000,
            "multiple of 4",
        ),
        (
            "truncated",
            {
                let mut b = wav_bytes(&samples, 3, 1, 48_000, 32, 4);
                b.truncate(b.len() - 8);
                b
            },
            48_000,
            "beyond end of file",
        ),
        (
            "nan",
            valid_wav(&[0.1, f32::NAN], 48_000),
            48_000,
            "non-finite sample at 1",
        ),
        ("not riff", b"JUNK".repeat(16), 48_000, "RIFF/WAVE"),
    ];
    for (name, bytes, rate, expected) in cases {
        let err = decode_wav_f32_mono(&bytes, rate).expect_err(name);
        assert!(err.contains(expected), "{name}: {err}");
    }
}

#[test]
fn decode_rejects_missing_data_and_data_before_fmt() {
    let mut no_data = wav_bytes(&[], 3, 1, 48_000, 32, 4);
    no_data.truncate(36);
    let err = decode_wav_f32_mono(&no_data, 48_000).expect_err("no data");
    assert!(err.contains("no data chunk"), "{err}");

    let mut data_first = Vec::new();
    data_first.extend_from_slice(b"RIFF\0\0\0\0WAVE");
    data_first.extend_from_slice(b"data");
    data_first.extend_from_slice(&4u32.to_le_bytes());
    data_first.extend_from_slice(&1.0f32.to_le_bytes());
    let err = decode_wav_f32_mono(&data_first, 48_000).expect_err("data first");
    assert!(err.contains("before fmt"), "{err}");
}

#[test]
fn read_render_reports_missing_file_and_length_mismatch() {
    let dir = temp_dir("read");
    let missing = dir.join("absent.wav");
    let err = read_render(&missing, 48_000, 16).expect_err("missing");
    assert!(matches!(err, ParityError::Missing { .. }), "{err:?}");

    let path = dir.join("short.wav");
    std::fs::write(&path, valid_wav(&tone(128), 48_000)).expect("write");
    let err = read_render(&path, 48_000, 256).expect_err("length");
    assert_eq!(
        err,
        ParityError::Length {
            expected: 256,
            actual: 128
        }
    );
    assert_eq!(read_render(&path, 48_000, 128).expect("ok").len(), 128);
}

#[test]
fn known_gain_perturbation_gives_analytic_metrics() {
    let reference = Signal::Burst.generate(48_000);
    let test: Vec<f32> = reference.iter().map(|v| 0.5 * v).collect();
    let cmp = compare(&reference, &test).expect("compare");
    assert_eq!(cmp.lag, 0);
    assert!(cmp.aligned);
    assert!((cmp.esr - 0.25).abs() < 1e-9, "esr {}", cmp.esr);
    assert!(
        (cmp.snr_db - 10.0 * 4.0_f64.log10()).abs() < 1e-6,
        "snr {}",
        cmp.snr_db
    );
    assert!(
        (cmp.delta_rms_db + 6.020_599_913).abs() < 1e-6,
        "delta {}",
        cmp.delta_rms_db
    );
}

#[test]
fn identical_render_gives_zero_esr_and_infinite_snr() {
    let reference = Signal::Burst.generate(48_000);
    let cmp = compare(&reference, &reference).expect("compare");
    assert_eq!(cmp.esr, 0.0);
    assert_eq!(cmp.lag, 0);
    assert!(cmp.aligned);
    assert_eq!(cmp.snr_db, f64::INFINITY);
    assert_eq!(cmp.mr_stft, 0.0);
}

#[test]
fn delay_inside_window_is_recovered() {
    let reference = Signal::Burst.generate(48_000);
    let mut test = vec![0.0_f32; 10];
    test.extend_from_slice(&reference[..reference.len() - 10]);
    let cmp = compare(&reference, &test).expect("compare");
    assert_eq!(cmp.lag, 10);
    assert!(cmp.aligned);
    assert_eq!(cmp.esr, 0.0);
}

#[test]
fn delay_outside_window_is_reported_as_not_aligned() {
    let reference = Signal::Burst.generate(48_000);
    let mut test = vec![0.0_f32; 100];
    test.extend_from_slice(&reference[..reference.len() - 100]);
    let cmp = compare(&reference, &test).expect("compare");
    assert_eq!(cmp.lag, 100);
    assert!(!cmp.aligned);
}

#[test]
fn silent_output_is_rejected_not_scored() {
    let reference = Signal::Burst.generate(48_000);
    let silent = vec![0.0_f32; reference.len()];
    assert_eq!(compare(&reference, &silent), Err(ParityError::SilentOutput));
}

#[test]
fn zero_reference_energy_is_rejected() {
    let silent = vec![0.0_f32; 48_000];
    let test = Signal::Burst.generate(48_000);
    assert_eq!(
        compare(&silent, &test),
        Err(ParityError::ZeroReferenceEnergy)
    );
}

#[test]
fn non_finite_test_sample_is_rejected_before_metrics() {
    let reference = Signal::Burst.generate(48_000);
    let mut test = reference.clone();
    test[7] = f32::NAN;
    assert_eq!(
        compare(&reference, &test),
        Err(ParityError::NonFiniteSample { index: 7 })
    );
}

#[test]
fn length_mismatch_and_short_input_are_rejected() {
    let long = Signal::Burst.generate(48_000);
    assert_eq!(
        compare(&long, &long[..47_000]),
        Err(ParityError::Length {
            expected: 48_000,
            actual: 47_000
        })
    );
    let short = tone(1_000);
    assert_eq!(
        compare(&short, &short),
        Err(ParityError::TooShort { len: 1_000 })
    );
}

#[test]
fn sha256_matches_known_vector() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn append_record_writes_one_json_line_and_fails_on_unwritable_path() {
    let dir = temp_dir("jsonl");
    let path = dir.join("metrics.jsonl");
    let record = json!({"kind": "fidelity", "esr": json_number(f64::NAN)});
    append_record(&path, &record).expect("append");
    append_record(&path, &record).expect("append");
    let text = std::fs::read_to_string(&path).expect("read");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    let parsed: Value = serde_json::from_str(lines[0]).expect("json");
    assert_eq!(parsed["esr"], json!("NaN"));

    let blocked = dir.join("missing-dir").join("metrics.jsonl");
    assert!(matches!(
        append_record(&blocked, &record),
        Err(ParityError::Write { .. })
    ));
}

#[test]
fn fidelity_record_carries_identity_and_non_finite_as_text() {
    let reference = Signal::Burst.generate(48_000);
    let cmp = compare(&reference, &reference).expect("compare");
    let identity = Identity {
        suite: "reference_parity",
        cell: "P01",
        signal: Signal::Burst.name(),
        sample_rate: 48_000,
        block: 64,
        scope: Scope::Partial,
        stimulus_sha256: "aa",
        reference_sha256: "bb",
        config: json!({"model": "wavenet_a1_standard.nam"}),
    };
    let record = fidelity_record(&identity, &cmp);
    assert_eq!(record["kind"], json!("fidelity"));
    assert_eq!(record["signal"], json!("burst_v2"));
    assert_eq!(record["scope"], json!("partial"));
    assert_eq!(record["stimulus_sha256"], json!("aa"));
    assert_eq!(record["reference_sha256"], json!("bb"));
    assert_eq!(record["snr_db"], json!("inf"));
    assert_eq!(record["aligned"], json!(true));
}
