// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Off-RT measurement contracts for the reference parity harness.
//!
//! Every render that enters a comparison passes through [`read_render`], which accepts only a
//! strict mono IEEE float32 WAV at the expected rate and length with finite samples, and through
//! [`compare`], which rejects non-finite samples, silent output and zero reference energy. The
//! lag search reports whether the best alignment lies inside the declared window. Specification:
//! `docs/reference-parity.md`.

use neural_amp_modeler_rs::testing::perceptual::{compute_esr, compute_mr_stft, compute_snr_db};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;

/// Declared alignment window in samples. A best lag outside it is not a valid comparison.
pub const LAG_WINDOW: isize = 64;
/// Search range in samples. Wider than the window so a delay outside it is detected and reported.
pub const LAG_SEARCH: isize = 512;
/// Minimum length so the largest MR-STFT window (4096 samples) fits.
pub const MR_STFT_MIN_LEN: usize = 4096;
pub const SWEEP_AMPLITUDE: f64 = 0.25;
pub const BURST_SEGMENTS_PER_SECOND: u32 = 20;
pub const BURST_LEVELS_DBFS: [f64; 8] = [-70.0, -60.0, -50.0, -40.0, -30.0, -20.0, -12.0, -6.0];
pub const BURST_SILENCE_DBFS: f64 = -90.0;
const BURST_SEED: u32 = 0x9E37_79B9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Sweep,
    Burst,
}

impl Signal {
    pub const ALL: [Signal; 2] = [Signal::Sweep, Signal::Burst];

    /// Stable identifier used in file names. `burst_v2` replaces the unversioned `burst`, whose
    /// 1 s length only reached five of the eight declared levels; old renders must not be reused.
    pub fn name(self) -> &'static str {
        match self {
            Signal::Sweep => "sweep",
            Signal::Burst => "burst_v2",
        }
    }

    /// One second long at `sample_rate`.
    pub fn generate(self, sample_rate: u32) -> Vec<f32> {
        match self {
            Signal::Sweep => log_sweep(
                sample_rate as usize,
                f64::from(sample_rate),
                20.0,
                20_000.0,
                SWEEP_AMPLITUDE,
            ),
            Signal::Burst => burst(sample_rate),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Full,
    Partial,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Full => "full",
            Scope::Partial => "partial",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ParityError {
    Missing { path: String },
    Invalid { path: String, reason: String },
    Length { expected: usize, actual: usize },
    NonFiniteSample { index: usize },
    NonFiniteMetric { metric: &'static str },
    ZeroReferenceEnergy,
    SilentOutput,
    TooShort { len: usize },
    Write { path: String, reason: String },
}

impl fmt::Display for ParityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParityError::Missing { path } => write!(f, "missing {path}"),
            ParityError::Invalid { path, reason } => write!(f, "{path}: invalid WAV: {reason}"),
            ParityError::Length { expected, actual } => {
                write!(f, "length {actual} samples, expected {expected}")
            }
            ParityError::NonFiniteSample { index } => write!(f, "non-finite sample at {index}"),
            ParityError::NonFiniteMetric { metric } => write!(f, "metric {metric} is not finite"),
            ParityError::ZeroReferenceEnergy => write!(f, "reference has zero energy"),
            ParityError::SilentOutput => write!(f, "test output has zero energy"),
            ParityError::TooShort { len } => {
                write!(f, "{len} samples, need at least {MR_STFT_MIN_LEN}")
            }
            ParityError::Write { path, reason } => write!(f, "cannot write {path}: {reason}"),
        }
    }
}

impl std::error::Error for ParityError {}

#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub esr: f64,
    pub snr_db: f64,
    pub rms_ref_dbfs: f64,
    pub rms_test_dbfs: f64,
    pub delta_rms_db: f64,
    pub mr_stft: f64,
    pub lag: isize,
    pub aligned: bool,
}

pub struct Identity<'a> {
    pub suite: &'a str,
    pub cell: &'a str,
    pub signal: &'a str,
    pub sample_rate: u32,
    pub block: usize,
    pub scope: Scope,
    pub stimulus_sha256: &'a str,
    pub reference_sha256: &'a str,
    pub config: Value,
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

pub fn burst_segment_len(sample_rate: u32) -> usize {
    (sample_rate / BURST_SEGMENTS_PER_SECOND) as usize
}

/// Declared level of a segment. Even segments carry the next entry of [`BURST_LEVELS_DBFS`];
/// odd segments are silence. Every level appears once within the first 15 segments.
pub fn burst_level_dbfs(segment: usize) -> f64 {
    if segment % 2 == 1 {
        BURST_SILENCE_DBFS
    } else {
        BURST_LEVELS_DBFS[(segment / 2) % BURST_LEVELS_DBFS.len()]
    }
}

/// Seeded uniform noise. The declared dBFS is the nominal peak amplitude; RMS is that peak minus
/// 4.77 dB because the distribution is uniform.
pub fn burst(sample_rate: u32) -> Vec<f32> {
    let n = sample_rate as usize;
    let segment = burst_segment_len(sample_rate);
    let mut rng = XorShift32(BURST_SEED);
    (0..n)
        .map(|i| {
            let amplitude = 10.0_f64.powf(burst_level_dbfs(i / segment) / 20.0) as f32;
            amplitude * rng.next_unit()
        })
        .collect()
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Decodes a mono IEEE float32 WAV. Rejects any other format, a sample rate other than
/// `expected_rate`, truncated or misaligned data, and non-finite samples. Errors are reasons
/// without path context.
pub fn decode_wav_f32_mono(bytes: &[u8], expected_rate: u32) -> Result<Vec<f32>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("missing RIFF/WAVE header".into());
    }
    let mut pos = 12usize;
    let mut fmt_seen = false;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = le_u32(&bytes[pos + 4..pos + 8]) as usize;
        let body = pos + 8;
        let end = body
            .checked_add(size)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| {
                format!(
                    "chunk '{}' declares {size} bytes beyond end of file",
                    String::from_utf8_lossy(id)
                )
            })?;
        if id == b"fmt " {
            if size < 16 {
                return Err(format!("fmt chunk too small: {size} bytes"));
            }
            let f = &bytes[body..end];
            let tag = le_u16(&f[0..2]);
            let channels = le_u16(&f[2..4]);
            let rate = le_u32(&f[4..8]);
            let byte_rate = le_u32(&f[8..12]);
            let block_align = le_u16(&f[12..14]);
            let bits = le_u16(&f[14..16]);
            if tag != 3 {
                return Err(format!("format tag {tag}, expected IEEE float (3)"));
            }
            if channels != 1 {
                return Err(format!("{channels} channels, expected mono"));
            }
            if bits != 32 || block_align != 4 || byte_rate != rate.wrapping_mul(4) {
                return Err(format!(
                    "inconsistent layout: bits={bits} block_align={block_align} byte_rate={byte_rate}"
                ));
            }
            if rate != expected_rate {
                return Err(format!("sample rate {rate}, expected {expected_rate}"));
            }
            fmt_seen = true;
        } else if id == b"data" {
            if !fmt_seen {
                return Err("data chunk before fmt chunk".into());
            }
            if size == 0 {
                return Err("empty data chunk".into());
            }
            if !size.is_multiple_of(4) {
                return Err(format!("data size {size} is not a multiple of 4"));
            }
            let (quads, _) = bytes[body..end].as_chunks::<4>();
            let mut samples = Vec::with_capacity(quads.len());
            for (index, quad) in quads.iter().enumerate() {
                let v = f32::from_le_bytes(*quad);
                if !v.is_finite() {
                    return Err(format!("non-finite sample at {index}"));
                }
                samples.push(v);
            }
            return Ok(samples);
        }
        pos = end + (size & 1);
    }
    if fmt_seen {
        Err("no data chunk".into())
    } else {
        Err("no fmt chunk".into())
    }
}

/// Reads a render from disk and enforces the operator contract: present, strict format, the
/// expected rate, the expected length and finite samples.
pub fn read_render(
    path: &Path,
    expected_rate: u32,
    expected_len: usize,
) -> Result<Vec<f32>, ParityError> {
    let shown = path.display().to_string();
    if !path.is_file() {
        return Err(ParityError::Missing { path: shown });
    }
    let bytes = fs::read(path).map_err(|e| ParityError::Invalid {
        path: shown.clone(),
        reason: e.to_string(),
    })?;
    let samples =
        decode_wav_f32_mono(&bytes, expected_rate).map_err(|reason| ParityError::Invalid {
            path: shown,
            reason,
        })?;
    if samples.len() != expected_len {
        return Err(ParityError::Length {
            expected: expected_len,
            actual: samples.len(),
        });
    }
    Ok(samples)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn energy(x: &[f32]) -> f64 {
    x.iter().map(|&v| f64::from(v) * f64::from(v)).sum()
}

fn rms_dbfs(x: &[f32]) -> f64 {
    let power = energy(x) / x.len() as f64;
    if power > 0.0 {
        10.0 * power.log10()
    } else {
        f64::NEG_INFINITY
    }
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

fn reject_nan(metric: &'static str, value: f64) -> Result<f64, ParityError> {
    if value.is_nan() {
        Err(ParityError::NonFiniteMetric { metric })
    } else {
        Ok(value)
    }
}

/// Compares `test` with `reference` at the best lag in ±[`LAG_SEARCH`]. The caller decides
/// whether `aligned` is acceptable; a lag outside ±[`LAG_WINDOW`] is reported, not applied.
pub fn compare(reference: &[f32], test: &[f32]) -> Result<Comparison, ParityError> {
    if reference.len() != test.len() {
        return Err(ParityError::Length {
            expected: reference.len(),
            actual: test.len(),
        });
    }
    if reference.len() < MR_STFT_MIN_LEN {
        return Err(ParityError::TooShort {
            len: reference.len(),
        });
    }
    if let Some(index) = reference.iter().position(|v| !v.is_finite()) {
        return Err(ParityError::NonFiniteSample { index });
    }
    if let Some(index) = test.iter().position(|v| !v.is_finite()) {
        return Err(ParityError::NonFiniteSample { index });
    }
    if energy(reference) == 0.0 {
        return Err(ParityError::ZeroReferenceEnergy);
    }
    if energy(test) == 0.0 {
        return Err(ParityError::SilentOutput);
    }

    let mut best = (f64::INFINITY, 0_isize);
    for lag in -LAG_SEARCH..=LAG_SEARCH {
        let (r, t) = overlap(reference, test, lag);
        let esr = reject_nan("esr", compute_esr(r, t))?;
        if esr < best.0 {
            best = (esr, lag);
        }
    }
    if !best.0.is_finite() {
        return Err(ParityError::NonFiniteMetric { metric: "esr" });
    }
    let lag = best.1;
    let (r, t) = overlap(reference, test, lag);
    let rms_ref_dbfs = rms_dbfs(r);
    let rms_test_dbfs = rms_dbfs(t);
    Ok(Comparison {
        esr: best.0,
        snr_db: reject_nan("snr_db", compute_snr_db(r, t))?,
        rms_ref_dbfs,
        rms_test_dbfs,
        delta_rms_db: rms_test_dbfs - rms_ref_dbfs,
        mr_stft: reject_nan("mr_stft", compute_mr_stft(r, t))?,
        lag,
        aligned: lag.abs() < LAG_WINDOW,
    })
}

fn json_number(v: f64) -> Value {
    if v.is_finite() {
        json!(v)
    } else {
        json!(format!("{v}"))
    }
}

pub fn fidelity_record(identity: &Identity<'_>, cmp: &Comparison) -> Value {
    json!({
        "kind": "fidelity",
        "suite": identity.suite,
        "cell": identity.cell,
        "signal": identity.signal,
        "sample_rate": identity.sample_rate,
        "block": identity.block,
        "scope": identity.scope.as_str(),
        "stimulus_sha256": identity.stimulus_sha256,
        "reference_sha256": identity.reference_sha256,
        "config": identity.config,
        "esr": json_number(cmp.esr),
        "snr_db": json_number(cmp.snr_db),
        "rms_ref_dbfs": json_number(cmp.rms_ref_dbfs),
        "rms_test_dbfs": json_number(cmp.rms_test_dbfs),
        "delta_rms_db": json_number(cmp.delta_rms_db),
        "mr_stft": json_number(cmp.mr_stft),
        "lag": cmp.lag,
        "aligned": cmp.aligned,
    })
}

/// Appends one JSON object per line. Any open or write failure is returned, never swallowed.
pub fn append_record(path: &Path, record: &Value) -> Result<(), ParityError> {
    let fail = |e: std::io::Error| ParityError::Write {
        path: path.display().to_string(),
        reason: e.to_string(),
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(fail)?;
    writeln!(file, "{record}").map_err(fail)?;
    file.flush().map_err(fail)
}

#[cfg(test)]
#[path = "reference_parity_test.rs"]
mod tests;
