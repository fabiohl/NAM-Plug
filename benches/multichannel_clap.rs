// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Criterion suite for the DAW `1→2` amp/cabinet policy introduced by `T4.2`.
//!
//! The certified `clap_bench` contract covers the `1→1` anchor targets only.
//! This supplementary suite drives a real `NamClapPlugin` instance through the
//! CLAP audio path with `1→2` amp and neural cabinet models, so the Sprint 5
//! performance ceremony has direct evidence of the changed route instead of
//! assuming coverage from a `1→1` anchor. It reuses the shared
//! [`clap_harness`] host/activation path so both suites cannot drift.
//!
//! ```sh
//! taskset -c <isolated-cpu> cargo bench --bench multichannel_clap
//! ```
//!
//! Intentionally not part of the `clap_bench` contract: it must not perturb
//! the certified 24-target manifest without an operator `--save`.

#[path = "clap_harness.rs"]
mod clap_harness;

use clack_host::prelude::*;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use neural_amp_modeler_rs::common::params::ProcessingParams;
use std::hint::black_box;

use clap_harness::{BenchAudio, create_and_activate_bench_plugin};
use nam_plug::clap::plugin::shared::CONFIG_ID_STEREO;
use nam_plug::clap::test_util::asset_hash;

const BLOCK_SIZE: usize = 64;

fn model_path(filename: &str) -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("NAM_FIXTURES_DIR") {
        let p = std::path::PathBuf::from(dir).join(filename);
        if p.exists() {
            return p;
        }
    }
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(filename)
}

fn params_with(amp: Option<&str>, cabinet: Option<&str>) -> ProcessingParams {
    let mut params = ProcessingParams::default();
    if let Some(name) = amp {
        let path = model_path(name);
        assert!(
            path.exists(),
            "Mandatory fixture '{}' missing",
            path.display()
        );
        params.model_path = Some(path.clone());
        params.model_hash = asset_hash(&path);
    }
    if let Some(name) = cabinet {
        let path = model_path(name);
        assert!(
            path.exists(),
            "Mandatory fixture '{}' missing",
            path.display()
        );
        params.ir_path = Some(path.clone());
        params.ir_hash = asset_hash(&path);
    }
    params
}

fn bench_case(c: &mut Criterion, id: &str, amp: Option<&str>, cabinet: Option<&str>) {
    let mut group = c.benchmark_group("CLAP_Multi");
    group.throughput(Throughput::Elements(BLOCK_SIZE as u64));

    let params = params_with(amp, cabinet);
    let (mut instance, stopped) =
        create_and_activate_bench_plugin(BLOCK_SIZE, &params, CONFIG_ID_STEREO);
    let mut started = stopped
        .start_processing()
        .expect("Failed to start processing");
    let mut audio = BenchAudio::stereo_sine(BLOCK_SIZE);
    let events = EventBuffer::new();
    for _ in 0..64 {
        black_box(audio.process(&mut started, &events));
    }
    assert!(
        audio
            .out_l
            .iter()
            .chain(&audio.out_r)
            .all(|sample| sample.is_finite()),
        "{id}: output contains a non-finite sample"
    );

    group.bench_function(id, |b| {
        b.iter(|| black_box(audio.process(&mut started, &events)));
    });
    instance.deactivate(started.stop_processing());
    group.finish();
}

fn bench_multichannel_clap(c: &mut Criterion) {
    bench_case(c, "Amp_1x1_64", Some("linear_test.nam"), None);
    bench_case(c, "Amp_1x2_64", Some("linear_1x2.nam"), None);
    bench_case(
        c,
        "Amp_1x1_Cab_1x1_64",
        Some("linear_test.nam"),
        Some("linear_test.nam"),
    );
    bench_case(
        c,
        "Amp_1x1_Cab_1x2_64",
        Some("linear_test.nam"),
        Some("linear_1x2.nam"),
    );
    bench_case(
        c,
        "Amp_1x2_Cab_1x2_64",
        Some("linear_1x2.nam"),
        Some("linear_1x2.nam"),
    );
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30).noise_threshold(0.05);
    targets = bench_multichannel_clap
}
criterion_main!(benches);
