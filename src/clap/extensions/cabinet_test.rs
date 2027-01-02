// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;

fn minimal_linear_json(sample_rate: u32, gear_type: Option<&str>) -> Vec<u8> {
    let meta = match gear_type {
        Some(gt) => {
            format!(
                r#","metadata":{{"gear_type":"{gt}","gear_make":"Test","gear_model":"Cab112"}}"#
            )
        }
        None => String::new(),
    };
    format!(
        r#"{{
            "version":"0.6.0",
            "architecture":"Linear",
            "sample_rate":{sample_rate},
            "config":{{"receptive_field":1,"bias":true}},
            "weights":[0.5,0.0]
            {meta}
        }}"#
    )
    .into_bytes()
}

#[test]
fn accepts_valid_wavenet_post_stack_head_in_cabinet_slot() {
    let sys = SystemSnapshot::capture();
    let bytes = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models/wavenet_post_head_k13.nam"),
    )
    .expect("wavenet_post_head_k13 fixture must exist");
    let (mut slot, _meta) = build_cab_nam_from_bytes(
        &bytes,
        CabAssetKind::NamModel,
        Path::new("/tmp/cab_head_valid.nam"),
        48_000,
        128,
        true,
        &sys,
    )
    .expect("engine must build a valid WaveNet 1x1 model with config.head in the cab slot");

    let inp = [0.2f32, -0.4, 0.8, 0.0];
    let mut out_l = [0.0f32; 4];
    let mut out_r = [0.0f32; 4];
    slot.process_block(&inp, &inp, &mut out_l, &mut out_r, 4, false);
    assert!(
        out_l[..4]
            .iter()
            .chain(out_r[..4].iter())
            .all(|v| v.is_finite()),
        "a WaveNet head cabinet must produce finite output"
    );
}

#[test]
fn rejects_malformed_wavenet_post_stack_head_in_cabinet_slot_fail_closed() {
    let sys = SystemSnapshot::capture();
    let json = r#"{
        "version":"0.6.0",
        "architecture":"WaveNet",
        "sample_rate":48000,
        "config":{
            "layers":[{
                "input_size":1,"condition_size":1,"channels":1,"head_size":1,
                "kernel_size":1,"dilations":[1],"activation":"ReLU","gated":false,"head_bias":false
            }],
            "head_scale":1.0,
            "head":{"in_channels":1,"channels":1,"activation":"Tanh","out_channels":2,"kernel_sizes":[1]}
        },
        "weights":[1.0,0.0,1.0,1.0,0.0,1.0,1.0,0.0]
    }"#;
    let err = build_cab_nam_from_bytes(
        json.as_bytes(),
        CabAssetKind::NamModel,
        Path::new("/tmp/cab_head_invalid.nam"),
        48_000,
        128,
        true,
        &sys,
    )
    .err()
    .expect("a malformed post-stack head must be rejected fail-closed by the engine");
    assert!(
        !err.user_message().is_empty(),
        "rejection must carry an actionable diagnostic"
    );
}

#[test]
fn accepts_linear_regardless_of_gear_type_metadata_and_sets_disambiguation() {
    let sys = SystemSnapshot::capture();
    let bytes = minimal_linear_json(48_000, Some("Amp"));
    let (mut slot, meta) = build_cab_nam_from_bytes(
        &bytes,
        CabAssetKind::NamModel,
        Path::new("/presets/roomA/cab.nam"),
        48_000,
        128,
        true,
        &sys,
    )
    .expect("1x1 linear model tagged Amp must still load in cab slot");
    assert_eq!(meta.gear_type.as_deref(), Some("Amp"));
    assert_eq!(slot.latency_samples(), 0);
    assert_eq!(
        disambiguated_cab_label(Path::new("/presets/roomA/cab.nam")),
        "roomA/cab.nam"
    );

    let inp = [0.2f32, -0.4, 0.8, 0.0];
    let mut out_l = [0.0f32; 4];
    let mut out_r = [0.0f32; 4];
    slot.process_block(&inp, &inp, &mut out_l, &mut out_r, 4, false);
    assert!((out_l[0] - 0.1).abs() < 1e-6);
    assert!((out_r[1] + 0.2).abs() < 1e-6);
}

#[test]
fn ux_metadata_disambiguation_and_all_gear_tags_accepted() {
    let sys = SystemSnapshot::capture();
    for gear_tag in [Some("Amp"), Some("Preamp"), Some("Cabinet"), None] {
        let bytes = minimal_linear_json(48_000, gear_tag);
        let path = Path::new("/bank/suiteA/v30_cab.nam");
        let (slot, meta) = build_cab_nam_from_bytes(
            &bytes,
            CabAssetKind::NamModel,
            path,
            48_000,
            256,
            true,
            &sys,
        )
        .expect("any 1x1 architecture tag must load in cabinet slot");
        assert_eq!(meta.architecture, "Linear");
        assert_eq!(meta.gear_type.as_deref(), gear_tag);
        assert_eq!(slot.latency_samples(), 0);

        let ui = CabUiMeta::from_nam(path, &meta);
        assert_eq!(ui.disambiguated_name, "suiteA/v30_cab.nam");
        assert_eq!(ui.kind.badge_label(), "NAM");
    }

    assert_eq!(
        disambiguated_cab_label(Path::new("/pack1/dirA/cab.wav")),
        "dirA/cab.wav"
    );
    assert_eq!(
        disambiguated_cab_label(Path::new("/pack1/dirB/cab.wav")),
        "dirB/cab.wav"
    );
    assert_eq!(CabAssetKind::WavIr.badge_label(), "WAV");
    assert_eq!(CabAssetKind::NamModel.badge_label(), "NAM");
    assert_eq!(CabAssetKind::NambModel.badge_label(), "NAMB");
    assert_eq!(
        CabAssetKind::detect_from_path(Path::new("a.NAMB")),
        Some(CabAssetKind::NambModel)
    );
    assert_eq!(CabAssetKind::detect_from_path(Path::new("a.txt")), None);
}

#[test]
fn accepts_1to2_neural_cab_and_averages_stereo_input_while_rejecting_mimo() {
    let sys = SystemSnapshot::capture();

    // 1->2 Linear cab: ch0 weight=0.5, ch1 weight=-0.25 (bias-free).
    let cab_1x2 = r#"{
        "version":"0.6.0",
        "architecture":"Linear",
        "sample_rate":48000,
        "config":{"receptive_field":1,"bias":false,"in_channels":1,"out_channels":2},
        "weights":[0.5, -0.25]
    }"#;
    let (mut slot, meta) = build_cab_nam_from_bytes(
        cab_1x2.as_bytes(),
        CabAssetKind::NamModel,
        Path::new("/tmp/cab_1x2.nam"),
        48_000,
        64,
        true,
        &sys,
    )
    .expect("1->2 cabinet must be accepted");
    assert_eq!(meta.architecture, "Linear");
    assert!(slot.is_stereo_out());
    assert!(
        slot.model_r.is_none(),
        "coupled 1->2 slot does not need model_r"
    );

    // Stereo input (0.6, -0.2) averages to 0.2 -> L=0.1, R=-0.05 (C++ DAW & Standalone rule).
    let in_l = [0.6f32; 8];
    let in_r = [-0.2f32; 8];
    let mut out_l = [0.0f32; 8];
    let mut out_r = [0.0f32; 8];
    slot.process_block(&in_l, &in_r, &mut out_l, &mut out_r, 8, false);
    assert!((out_l[7] - 0.1).abs() < 1e-6, "got L={}", out_l[7]);
    assert!((out_r[7] + 0.05).abs() < 1e-6, "got R={}", out_r[7]);

    // Mono input (process_mono=true) takes in_l directly (0.6) -> L=0.3, R=-0.15.
    slot.process_block(&in_l, &in_r, &mut out_l, &mut out_r, 8, true);
    assert!((out_l[7] - 0.3).abs() < 1e-6, "mono L={}", out_l[7]);
    assert!((out_r[7] + 0.15).abs() < 1e-6, "mono R={}", out_r[7]);

    // Fail-closed: 2->1, 2->2, 1->3, and Container submodel mismatches must return InvalidModelTopology.
    let bad_2x1 = r#"{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":false,"in_channels":2,"out_channels":1},"weights":[0.5,-0.5]}"#;
    let bad_2x2 = r#"{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":false,"in_channels":2,"out_channels":2},"weights":[0.5]}"#;
    let bad_1x3 = r#"{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":false,"in_channels":1,"out_channels":3},"weights":[0.5,-0.25,0.1]}"#;
    let bad_container = r#"{
        "version":"0.6.0","architecture":"SlimmableContainer","sample_rate":48000,
        "config":{"submodels":[
            {"max_value":0.5,"model":{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":false,"in_channels":1,"out_channels":1},"weights":[0.5]}},
            {"max_value":1.0,"model":{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":false,"in_channels":1,"out_channels":2},"weights":[0.5,-0.25]}}
        ]},"weights":[]
    }"#;
    for bad in [bad_2x1, bad_2x2, bad_1x3, bad_container] {
        assert!(
            build_cab_nam_from_bytes(
                bad.as_bytes(),
                CabAssetKind::NamModel,
                Path::new("/tmp/cab_bad.nam"),
                48_000,
                64,
                true,
                &sys,
            )
            .is_err(),
            "unsupported cab topology must fail closed"
        );
    }
}

#[test]
fn t1_1_cab_1to2_48_to_96_blocks_4096_and_8192_full_parity_and_boundaries() {
    let sys = SystemSnapshot::capture();
    // 1->2 Linear cab at 96 kHz with receptive_field=3 and asymmetric L/R kernels
    // so chunk boundaries genuinely depend on preserved filter history.
    let cab_1x2_96k = r#"{
        "version":"0.6.0",
        "architecture":"Linear",
        "sample_rate":96000,
        "config":{"receptive_field":3,"bias":false,"in_channels":1,"out_channels":2},
        "weights":[0.5, -0.25, 0.125, -0.3, 0.4, 0.1]
    }"#;

    for block in [4096usize, 8192usize] {
        let expected_model_cap = StreamingResampleBuffer::max_model_samples(block, 48_000, 96_000);
        let (full_slot, meta) = build_cab_nam_from_bytes(
            cab_1x2_96k.as_bytes(),
            CabAssetKind::NamModel,
            Path::new("/tmp/cab_1x2_96k.nam"),
            48_000,
            block,
            true,
            &sys,
        )
        .expect("1->2 96 kHz cab must build for 48 kHz host");
        assert_eq!(meta.sample_rate, 96_000);
        assert!(full_slot.is_stereo_out());
        assert_eq!(full_slot.max_model_block, expected_model_cap);
        assert_eq!(
            full_slot.mono_mix_buf.as_deref().map(CabMixBuf::len),
            Some(expected_model_cap),
            "mono_mix_buf must be sized to exact model-rate capacity without truncation"
        );
        assert_eq!(
            full_slot.latency_samples(),
            full_slot.stream.latency_samples()
        );

        let wrapped = CabSlotDsp::NamModel(full_slot);
        assert!(wrapped.is_compatible_with_host(48_000, block - 1));
        assert!(wrapped.is_compatible_with_host(48_000, block));
        if block < MAX_STREAM_BLOCK {
            assert!(!wrapped.is_compatible_with_host(48_000, block + 1));
        }
        let CabSlotDsp::NamModel(mut full_slot) = wrapped else {
            unreachable!()
        };

        let (mut ref_slot, _) = build_cab_nam_from_bytes(
            cab_1x2_96k.as_bytes(),
            CabAssetKind::NamModel,
            Path::new("/tmp/cab_1x2_96k_ref.nam"),
            48_000,
            block,
            true,
            &sys,
        )
        .expect("reference slot must build");

        let (mut shrunk_slot, _) = build_cab_nam_from_bytes(
            cab_1x2_96k.as_bytes(),
            CabAssetKind::NamModel,
            Path::new("/tmp/cab_1x2_96k_shrunk.nam"),
            48_000,
            block,
            true,
            &sys,
        )
        .expect("shrunk-scratch slot must build");
        // Shrink scratch below model-rate n_mod with an odd length to exercise chunking
        // and confirm `is_compatible_with_host` rejects undersized scratch.
        shrunk_slot.mono_mix_buf = Some(CabMixBuf::try_new_zeroed(257).expect("shrunk mix buf"));
        assert!(
            !CabSlotDsp::NamModel(shrunk_slot).is_compatible_with_host(48_000, block),
            "undersized mono_mix_buf must fail host compatibility check"
        );
        let (mut shrunk_slot, _) = build_cab_nam_from_bytes(
            cab_1x2_96k.as_bytes(),
            CabAssetKind::NamModel,
            Path::new("/tmp/cab_1x2_96k_shrunk2.nam"),
            48_000,
            block,
            true,
            &sys,
        )
        .expect("shrunk-scratch slot 2 must build");
        shrunk_slot.mono_mix_buf = Some(CabMixBuf::try_new_zeroed(257).expect("shrunk mix buf"));

        // Asymmetric stereo input (distinct L/R frequency and amplitude).
        let in_l: Vec<f32> = (0..block)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 330.0 * (i as f32) / 48_000.0).sin())
            .collect();
        let in_r: Vec<f32> = (0..block)
            .map(|i| -0.3 * (2.0 * std::f32::consts::PI * 550.0 * (i as f32) / 48_000.0).cos())
            .collect();
        let (mut out_l, mut out_r) = (vec![0.0f32; block], vec![0.0f32; block]);
        let (mut ref_l, mut ref_r) = (vec![0.0f32; block], vec![0.0f32; block]);
        let (mut chk_l, mut chk_r) = (vec![0.0f32; block], vec![0.0f32; block]);

        #[cfg(feature = "heap-audit")]
        {
            use neural_amp_modeler_rs::common::alloc_audit::{
                TrackingGuard, get_alloc_count, get_dealloc_count, get_realloc_count,
            };
            let _guard = TrackingGuard::new();
            full_slot.process_block(&in_l, &in_r, &mut out_l, &mut out_r, block, false);
            assert_eq!(
                get_alloc_count() + get_dealloc_count() + get_realloc_count(),
                0,
                "1->2 48->96 block {block} must not allocate/free/realloc on RT"
            );
        }
        #[cfg(not(feature = "heap-audit"))]
        full_slot.process_block(&in_l, &in_r, &mut out_l, &mut out_r, block, false);

        // Reference processed in 512-frame chunks.
        let mut off = 0usize;
        while off < block {
            let end = (off + 512).min(block);
            ref_slot.process_block(
                &in_l[off..end],
                &in_r[off..end],
                &mut ref_l[off..end],
                &mut ref_r[off..end],
                end - off,
                false,
            );
            off = end;
        }

        // Shrunk-scratch slot processes the full block in internal 257-frame sub-chunks.
        shrunk_slot.process_block(&in_l, &in_r, &mut chk_l, &mut chk_r, block, false);

        assert!(
            out_l
                .iter()
                .chain(out_r.iter())
                .chain(chk_l.iter())
                .chain(chk_r.iter())
                .all(|v| v.is_finite()),
            "all output samples must be finite for block {block}"
        );
        let energy_l: f32 = out_l.iter().map(|v| v * v).sum();
        let energy_r: f32 = out_r.iter().map(|v| v * v).sum();
        assert!(
            energy_l > 0.1 && energy_r > 0.1,
            "output must be non-silent"
        );
        let lr_diff = out_l
            .iter()
            .zip(&out_r)
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(lr_diff > 0.05, "coupled 1->2 output must keep distinct L/R");

        let max_err_ref = out_l
            .iter()
            .chain(&out_r)
            .zip(ref_l.iter().chain(&ref_r))
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(
            max_err_ref < 1e-5,
            "block {block}: full vs 512-chunked mismatch {max_err_ref}"
        );
        let max_err_chk = out_l
            .iter()
            .chain(&out_r)
            .zip(chk_l.iter().chain(&chk_r))
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(
            max_err_chk < 1e-5,
            "block {block}: full vs shrunk-scratch sub-chunked mismatch {max_err_chk}"
        );
    }
}

#[cfg(feature = "testing")]
#[path = "cabinet_test/off_rt_rebuild.rs"]
mod off_rt_rebuild;
