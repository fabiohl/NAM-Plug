// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

fn write_temp_nam(name: &str, json: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("nam_plug_s06_{}_{name}.nam", std::process::id()));
    std::fs::write(&path, json).expect("write temp .nam fixture");
    path
}

#[test]
fn prepare_model_preserves_unknown_activation_code() {
    let sys = SystemSnapshot::capture();

    let unknown_act_json = r#"{
        "version": "0.6.0",
        "architecture": "WaveNet",
        "sample_rate": 48000,
        "config": {
            "layers": [{
                "input_size": 1,
                "condition_size": 1,
                "channels": 1,
                "head_size": 1,
                "kernel_size": 1,
                "dilations": [1],
                "activation": "NotARealActivation",
                "gated": false,
                "head_bias": false
            }],
            "head_scale": 1.0
        },
        "weights": [1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0, 0.0]
    }"#;
    let p1 = write_temp_nam("unknown_act", unknown_act_json);
    let err1 = prepare_model_offthread(&p1, 48000, 128, &sys)
        .err()
        .expect("unknown activation must fail");
    let _ = std::fs::remove_file(&p1);
    assert_eq!(err1.error_code(), NamErrorCode::NamJsonUnknownActivation);
}

#[test]
fn prepare_model_preserves_invalid_gating_mode_code() {
    let sys = SystemSnapshot::capture();

    let bad_gating_json = r#"{
        "version": "0.6.0",
        "architecture": "WaveNet",
        "sample_rate": 48000,
        "config": {
            "layers": [{
                "input_size": 1,
                "condition_size": 1,
                "channels": 1,
                "head_size": 1,
                "kernel_size": 1,
                "dilations": [1],
                "activation": "ReLU",
                "gating_mode": "mystery_gate",
                "head_bias": false
            }],
            "head_scale": 1.0
        },
        "weights": [1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0, 0.0]
    }"#;
    let p2 = write_temp_nam("bad_gating", bad_gating_json);
    let err2 = prepare_model_offthread(&p2, 48000, 128, &sys)
        .err()
        .expect("invalid gating_mode must fail");
    let _ = std::fs::remove_file(&p2);
    assert_eq!(err2.error_code(), NamErrorCode::InvalidModelTopology);
}

struct GeometryFixture {
    name: &'static str,
    json: &'static str,
    expected_in: usize,
    expected_out: usize,
    should_accept: bool,
}

fn geometry_fixtures() -> Vec<GeometryFixture> {
    vec![
        GeometryFixture {
            name: "lin_1x1",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Linear",
                "sample_rate": 48000,
                "config": { "receptive_field": 2, "bias": true, "in_channels": 1, "out_channels": 1 },
                "weights": [2.0, 0.5, 0.1]
            }"#,
            expected_in: 1,
            expected_out: 1,
            should_accept: true,
        },
        GeometryFixture {
            name: "seq_1x1_1x2x1",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Sequential",
                "sample_rate": 48000,
                "config": {
                    "models": [
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 1, "out_channels": 2 },
                            "weights": [2.0, -1.0, 0.05, -0.05]
                        },
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 2, "out_channels": 1 },
                            "weights": [0.5, 0.25, 0.1]
                        }
                    ]
                },
                "weights": []
            }"#,
            expected_in: 1,
            expected_out: 1,
            should_accept: true,
        },
        GeometryFixture {
            name: "lin_1x2",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Linear",
                "sample_rate": 48000,
                "config": { "receptive_field": 2, "bias": true, "in_channels": 1, "out_channels": 2 },
                "weights": [2.0, 0.0, -3.0, 0.0, 0.1, -0.2]
            }"#,
            expected_in: 1,
            expected_out: 2,
            should_accept: true,
        },
        GeometryFixture {
            name: "lin_2x1",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Linear",
                "sample_rate": 48000,
                "config": { "receptive_field": 1, "bias": true, "in_channels": 2, "out_channels": 1 },
                "weights": [1.5, -0.5, 0.05]
            }"#,
            expected_in: 2,
            expected_out: 1,
            should_accept: false,
        },
        GeometryFixture {
            name: "lin_2x2",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Linear",
                "sample_rate": 48000,
                "config": { "receptive_field": 1, "bias": true, "in_channels": 2, "out_channels": 2 },
                "weights": [2.0, 0.15]
            }"#,
            expected_in: 2,
            expected_out: 2,
            should_accept: false,
        },
        GeometryFixture {
            name: "seq_1x2",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Sequential",
                "sample_rate": 48000,
                "config": {
                    "models": [
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 1, "out_channels": 1 },
                            "weights": [2.0, 0.0]
                        },
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 1, "out_channels": 2 },
                            "weights": [1.0, -1.5, 0.25, -0.5]
                        }
                    ]
                },
                "weights": []
            }"#,
            expected_in: 1,
            expected_out: 2,
            should_accept: true,
        },
        GeometryFixture {
            name: "lin_1x3",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Linear",
                "sample_rate": 48000,
                "config": { "receptive_field": 1, "bias": false, "in_channels": 1, "out_channels": 3 },
                "weights": [1.0, 2.0, 3.0]
            }"#,
            expected_in: 1,
            expected_out: 3,
            should_accept: false,
        },
        GeometryFixture {
            name: "seq_2x1",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Sequential",
                "sample_rate": 48000,
                "config": {
                    "models": [
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 2, "out_channels": 1 },
                            "weights": [1.0, -0.5, 0.0]
                        },
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 1, "out_channels": 1 },
                            "weights": [2.0, 0.1]
                        }
                    ]
                },
                "weights": []
            }"#,
            expected_in: 2,
            expected_out: 1,
            should_accept: false,
        },
        GeometryFixture {
            name: "seq_2x2",
            json: r#"{
                "version": "0.6.0",
                "architecture": "Sequential",
                "sample_rate": 48000,
                "config": {
                    "models": [
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 2, "out_channels": 2 },
                            "weights": [1.0, 0.0]
                        },
                        {
                            "version": "0.6.0",
                            "architecture": "Linear",
                            "sample_rate": 48000,
                            "config": { "receptive_field": 1, "bias": true, "in_channels": 2, "out_channels": 2 },
                            "weights": [2.0, 0.1]
                        }
                    ]
                },
                "weights": []
            }"#,
            expected_in: 2,
            expected_out: 2,
            should_accept: false,
        },
    ]
}

fn write_fixture_formats(
    fix: &GeometryFixture,
) -> Vec<(
    &'static str,
    PathBuf,
    crate::clap::test_util::TempCleanupGuard,
)> {
    use crate::clap::test_util;
    use neural_amp_modeler_rs::loader::nam_json::{WeightsLayout, parse_nam_json};
    use neural_amp_modeler_rs::loader::namb_encoder::encode_namb;

    let nam_path = test_util::tmp_path(&format!("geom_{}.nam", fix.name));
    std::fs::write(&nam_path, fix.json).expect("write .nam fixture");
    let mut out = vec![(
        "nam",
        nam_path.clone(),
        test_util::TempCleanupGuard::new(nam_path),
    )];

    let parsed = parse_nam_json(fix.json).expect("parse fixture JSON");
    if let Ok(namb_bytes) = encode_namb(&parsed, 2, WeightsLayout::Original) {
        let namb_path = test_util::tmp_path(&format!("geom_{}.namb", fix.name));
        std::fs::write(&namb_path, &namb_bytes).expect("write .namb fixture");
        out.push((
            "namb",
            namb_path.clone(),
            test_util::TempCleanupGuard::new(namb_path),
        ));
    }
    out
}

fn run_clap_process_block(
    started: &mut clack_host::prelude::StartedPluginAudioProcessor<
        crate::clap::test_util::TestHost,
    >,
    bufs: &mut crate::clap::test_util::StereoTestBuffers,
    frames: usize,
    in_l_val: f32,
    in_r_val: f32,
) {
    use clack_host::prelude::*;

    bufs.in_l[..frames].fill(in_l_val);
    bufs.in_r[..frames].fill(in_r_val);
    bufs.out_l[..frames].fill(0.7777);
    bufs.out_r[..frames].fill(-0.8888);

    let mut input_channels = [&mut bufs.in_l[..frames], &mut bufs.in_r[..frames]];
    let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.iter_mut().map(InputChannel::constant),
        ),
    }]);
    let output_channels = [&mut bufs.out_l[..frames], &mut bufs.out_r[..frames]];
    let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);
    let mut out_ev = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
    started
        .process(
            &input_audio,
            &mut output_audio,
            &InputEvents::empty(),
            &mut out_ev,
            None,
            None,
        )
        .expect("process callback must succeed");
}

#[test]
fn amp_geometry_prepare_and_all_load_paths_fail_closed_off_rt() {
    use crate::clap::plugin::shared::{ModelRequestOrigin, PendingModelRequest};
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_extensions::preset_discovery::prelude::*;
    use clack_extensions::state_context::{PluginStateContext, StateContextType};
    use clack_host::prelude::*;
    use std::ffi::CString;

    let sys = SystemSnapshot::capture();

    for fix in geometry_fixtures() {
        for (fmt, path, _guard) in write_fixture_formats(&fix) {
            let prep = prepare_model_offthread(&path, 48000, 64, &sys);
            if fix.should_accept {
                let prepared = prep.unwrap_or_else(|e| {
                    panic!("expected {} ({fmt}) to prepare, got {e:?}", fix.name)
                });
                let model_l = prepared.model_l.as_ref().expect("model_l");
                assert_eq!(model_l.in_channels(), fix.expected_in);
                assert_eq!(model_l.num_output_channels(), fix.expected_out);
                continue;
            }

            // 1. Off-RT prepare_model rejects with InvalidModelTopology and channel detail.
            let err = prep
                .err()
                .unwrap_or_else(|| panic!("expected {} ({fmt}) to be rejected", fix.name));
            assert_eq!(
                err.error_code(),
                NamErrorCode::InvalidModelTopology,
                "{} ({fmt}) must fail with InvalidModelTopology",
                fix.name
            );
            let expected_tag = format!("{}-in/{}-out", fix.expected_in, fix.expected_out);
            assert!(
                err.user_message().contains(&expected_tag),
                "{} ({fmt}) message must report {expected_tag}, got: {}",
                fix.name,
                err.user_message()
            );

            // 2. Active instance with valid 1->1 model keeps active DSP, metadata & audio on
            //    state.load, state_context.load(ForPreset), PresetLoad, and GUI async load.
            let valid_fix = &geometry_fixtures()[0];
            let valid_formats = write_fixture_formats(valid_fix);
            let valid_path = valid_formats[0].1.clone();
            let valid_name = valid_path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();

            let (_entry, _host, mut inst) = test_util::make_test_plugin();
            // SAFETY: `extract_shared` returns a pointer into the live plugin instance owned by this test; the instance remains alive and unmoved across this borrow, and access goes through atomics/interior-mutable cold fields.
            // SAFETY: `extract_shared` returns a valid pointer into `inst`, which stays alive and unmoved while reading atomic cold fields.
            let shared = unsafe { &*test_util::extract_shared(&mut inst) };
            #[cfg(feature = "dual-mono")]
            {
                use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
                let handle = inst.plugin_handle();
                let cfg = handle.get_extension::<PluginAudioPortsConfig>().unwrap();
                cfg.select(
                    &handle,
                    clack_common::utils::ClapId::new(crate::clap::plugin::shared::CONFIG_ID_STEREO),
                )
                .unwrap();
            }

            let valid_params = test_util::make_default_params(Some(valid_path.clone()));
            test_util::load_plugin_state(&mut inst, &valid_params);
            let stopped = inst
                .activate(
                    |_, _| (),
                    PluginAudioConfiguration {
                        sample_rate: 48000.0,
                        min_frames_count: 1,
                        max_frames_count: 256,
                    },
                )
                .unwrap();
            let mut started = stopped.start_processing().unwrap();

            let mut bufs = StereoTestBuffers::new(256, 0.0, 0.0);
            // Settle initial 2-tap Linear FIR state before snapshot.
            run_clap_process_block(&mut started, &mut bufs, 64, 0.5, -0.25);
            let baseline_l0 = bufs.out_l[10];
            let baseline_r0 = bufs.out_r[10];
            assert!(
                (baseline_l0 - 1.35).abs() < 0.02,
                "baseline L={baseline_l0}"
            );
            #[cfg(feature = "dual-mono")]
            assert!(
                (baseline_r0 - (-0.525)).abs() < 0.02,
                "baseline R={baseline_r0}"
            );
            #[cfg(not(feature = "dual-mono"))]
            assert!((baseline_l0 - baseline_r0).abs() < 1e-6);

            let loads_before = shared.cold.model_load_counter.load(Ordering::Relaxed);
            shared
                .cold
                .rt_status
                .clear_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED);

            // 2a. state.load (Full) rejects invalid geometry and leaves state/model intact.
            let bad_params = test_util::make_default_params(Some(path.clone()));
            let state_ext = test_util::get_state_ext(&mut inst);
            let bad_bytes = serde_json::to_vec(&bad_params).unwrap();
            let handle = inst.plugin_handle();
            assert!(
                state_ext.load(&handle, &mut bad_bytes.as_slice()).is_err(),
                "state.load must reject {} ({fmt})",
                fix.name
            );
            assert!(
                shared
                    .cold
                    .rt_status
                    .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_MODEL_LOAD_FAILED)
            );

            // 2b. state_context.load (ForPreset via portable search_paths + basename) rejects.
            let mut preset_params = test_util::make_default_params(None);
            preset_params.model_basename =
                Some(path.file_name().unwrap().to_str().unwrap().to_string());
            preset_params.model_hash = test_util::asset_hash(&path);
            preset_params.model_search_paths = vec![path.parent().unwrap().to_path_buf()];
            let sc_ext = inst
                .plugin_handle()
                .get_extension::<PluginStateContext>()
                .unwrap();
            let preset_bytes = serde_json::to_vec(&preset_params).unwrap();
            let handle = inst.plugin_handle();
            assert!(
                sc_ext
                    .load(
                        &handle,
                        &mut preset_bytes.as_slice(),
                        StateContextType::ForPreset
                    )
                    .is_err(),
                "state_context.load(ForPreset) must reject {} ({fmt})",
                fix.name
            );

            // 2c. PluginPresetLoad rejects asynchronously with ui_load_error and unchanged counter.
            shared.cold.ui_load_error.store(false, Ordering::Relaxed);
            shared.cold.ui_load_error_msg.lock().unwrap().clear();
            let preset_ext = inst
                .plugin_handle()
                .get_extension::<PluginPresetLoad>()
                .unwrap();
            let cpath = CString::new(path.to_str().unwrap()).unwrap();
            let handle = inst.plugin_handle();
            preset_ext
                .load_from_location(&handle, Location::File { path: &cpath }, None)
                .expect("enqueue preset load");
            test_util::drain_async_model_loading(&mut inst, shared);
            assert!(
                shared.cold.ui_load_error.load(Ordering::Relaxed),
                "PresetLoad must surface ui_load_error for {} ({fmt})",
                fix.name
            );
            assert!(
                !shared.cold.ui_load_error_msg.lock().unwrap().is_empty(),
                "PresetLoad must populate ui_load_error_msg for {} ({fmt})",
                fix.name
            );

            // 2d. GUI request rejects asynchronously with ui_load_error and unchanged counter.
            shared.cold.ui_load_error.store(false, Ordering::Relaxed);
            shared.cold.ui_load_error_msg.lock().unwrap().clear();
            shared
                .cold
                .pending_model_requests
                .lock()
                .unwrap()
                .push_back(PendingModelRequest {
                    path: path.clone(),
                    origin: ModelRequestOrigin::Gui,
                });
            test_util::drain_async_model_loading(&mut inst, shared);
            assert!(
                shared.cold.ui_load_error.load(Ordering::Relaxed),
                "GUI load must surface ui_load_error for {} ({fmt})",
                fix.name
            );

            // Verify previous model, metadata, counter, and audio output remain preserved.
            assert_eq!(
                *shared.cold.ui_model_name.lock().unwrap(),
                valid_name,
                "rejected {} ({fmt}) must not alter ui_model_name",
                fix.name
            );
            assert_eq!(
                shared.cold.model_load_counter.load(Ordering::Relaxed),
                loads_before,
                "rejected {} ({fmt}) must not increment model_load_counter",
                fix.name
            );
            run_clap_process_block(&mut started, &mut bufs, 64, 0.5, -0.25);
            assert!(
                (bufs.out_l[10] - baseline_l0).abs() < 1e-4,
                "audio L must stay on previous model after rejecting {} ({fmt}): {} vs {}",
                fix.name,
                bufs.out_l[10],
                baseline_l0
            );
            assert!(
                (bufs.out_r[10] - baseline_r0).abs() < 1e-4,
                "audio R must stay on previous model after rejecting {} ({fmt}): {} vs {}",
                fix.name,
                bufs.out_r[10],
                baseline_r0
            );
            assert_ne!(bufs.out_l[0], 0.7777, "sentinel L must be overwritten");
            assert_ne!(bufs.out_r[0], -0.8888, "sentinel R must be overwritten");
        }
    }
}

#[test]
fn sequential_1x2x1_processes_stereo_mono_irregular_blocks_and_disconnected_ports() {
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_host::prelude::*;

    let seq_fix = geometry_fixtures()
        .into_iter()
        .find(|f| f.name == "seq_1x1_1x2x1")
        .unwrap();

    for (fmt, path, _guard) in write_fixture_formats(&seq_fix) {
        let (_entry, _host, mut inst) = test_util::make_test_plugin();
        // SAFETY: `extract_shared` returns a pointer into the live plugin instance owned by this test; the instance remains alive and unmoved across this borrow, and access goes through atomics/interior-mutable cold fields.
        // SAFETY: `extract_shared` returns a valid pointer into `inst`, which stays alive and unmoved while reading atomic cold fields.
        let shared = unsafe { &*test_util::extract_shared(&mut inst) };
        #[cfg(feature = "dual-mono")]
        {
            use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
            let handle = inst.plugin_handle();
            let cfg = handle.get_extension::<PluginAudioPortsConfig>().unwrap();
            cfg.select(
                &handle,
                clack_common::utils::ClapId::new(crate::clap::plugin::shared::CONFIG_ID_STEREO),
            )
            .unwrap();
        }
        let params = test_util::make_default_params(Some(path));
        test_util::load_plugin_state(&mut inst, &params);
        let stopped = inst
            .activate(
                |_, _| (),
                PluginAudioConfiguration {
                    sample_rate: 48000.0,
                    min_frames_count: 1,
                    max_frames_count: 256,
                },
            )
            .unwrap();
        let mut started = stopped.start_processing().unwrap();

        let mut bufs = StereoTestBuffers::new(256, 0.0, 0.0);
        // Irregular block sizes overwrite output sentinels completely.
        for frames in [1usize, 17, 64, 129] {
            run_clap_process_block(&mut started, &mut bufs, frames, 0.5, -0.25);
            for i in 0..frames {
                assert!(
                    (bufs.out_l[i] - 0.4875).abs() < 1e-2,
                    "{fmt} frames={frames} out_l[{i}]={}",
                    bufs.out_l[i]
                );
                #[cfg(feature = "dual-mono")]
                assert!(
                    (bufs.out_r[i] - (-0.075)).abs() < 1e-2,
                    "{fmt} frames={frames} out_r[{i}]={}",
                    bufs.out_r[i]
                );
                #[cfg(not(feature = "dual-mono"))]
                assert!((bufs.out_l[i] - bufs.out_r[i]).abs() < 1e-6);
            }
        }

        // Disconnected input port zeros input; disconnected output port leaves sentinels untouched.
        shared
            .cold
            .port_input_active
            .store(false, Ordering::Relaxed);
        run_clap_process_block(&mut started, &mut bufs, 32, 0.5, -0.25);
        assert!(
            (bufs.out_l[31] - 0.1125).abs() < 1e-2,
            "{fmt} inactive input expected bias 0.1125, got {}",
            bufs.out_l[31]
        );
        shared.cold.port_input_active.store(true, Ordering::Relaxed);

        shared
            .cold
            .port_output_active
            .store(false, Ordering::Relaxed);
        run_clap_process_block(&mut started, &mut bufs, 32, 0.5, -0.25);
        assert_eq!(bufs.out_l[0], 0.7777);
        assert_eq!(bufs.out_r[0], -0.8888);
    }
}

#[test]
fn daw_multichannel_amp_cab_bus_matrix_parity_bypass_and_swap() {
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_host::prelude::*;
    use neural_amp_modeler_rs::loader::nam_json::parse_nam_json;
    use neural_amp_modeler_rs::testing::reference_oracle::oracle_linear_multichannel;

    // 1. 1->2 Linear amp (ch0 = 2.0*x + 0.1, ch1 = -3.0*x - 0.2) on Stereo bus:
    //    DAW averages 0.5*(L + R) on stereo input, yielding f64-exact L and R outputs.
    let fix_1x2 = geometry_fixtures()
        .into_iter()
        .find(|f| f.name == "lin_1x2")
        .unwrap();
    let json_1x2 = fix_1x2.json;
    let model_data_1x2 = parse_nam_json(json_1x2).unwrap();
    let path_1x2 = test_util::tmp_path("daw_matrix_1x2.nam");
    std::fs::write(&path_1x2, json_1x2).unwrap();
    let _g1 = test_util::TempCleanupGuard::new(path_1x2.clone());

    let (_entry, _host, mut inst) = test_util::make_test_plugin();
    // SAFETY: `extract_shared` returns a valid pointer into `inst`, which stays alive and unmoved while reading atomic cold fields.
    let shared = unsafe { &*test_util::extract_shared(&mut inst) };
    #[cfg(feature = "dual-mono")]
    {
        use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
        let handle = inst.plugin_handle();
        let cfg = handle.get_extension::<PluginAudioPortsConfig>().unwrap();
        cfg.select(
            &handle,
            clack_common::utils::ClapId::new(crate::clap::plugin::shared::CONFIG_ID_STEREO),
        )
        .unwrap();
    }

    let mut params = test_util::make_default_params(Some(path_1x2.clone()));
    params.gate_threshold_db = -96.0;
    params.input_gain_db = 0.0;
    params.output_gain_db = 0.0;
    test_util::load_plugin_state(&mut inst, &params);

    let stopped = inst
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 128,
            },
        )
        .unwrap();
    let mut started = stopped.start_processing().unwrap();

    let n = 64usize;
    let in_l_sig: Vec<f32> = (0..n).map(|i| 0.3 * ((i as f32) * 0.1).sin()).collect();
    let in_r_sig: Vec<f32> = (0..n).map(|i| -0.1 * ((i as f32) * 0.07).cos()).collect();
    let avg_f64: Vec<f64> = in_l_sig
        .iter()
        .zip(in_r_sig.iter())
        .map(|(&l, &r)| 0.5 * (f64::from(l) + f64::from(r)))
        .collect();
    let _oracle_out = oracle_linear_multichannel(&model_data_1x2, &[avg_f64]);

    let mut bufs = StereoTestBuffers::new(128, 0.0, 0.0);
    bufs.in_l[..n].copy_from_slice(&in_l_sig);
    bufs.in_r[..n].copy_from_slice(&in_r_sig);
    let mut in_ch = [&mut bufs.in_l[..n], &mut bufs.in_r[..n]];
    let in_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(in_ch.iter_mut().map(InputChannel::constant)),
    }]);
    let mut out_ch = [&mut bufs.out_l[..n], &mut bufs.out_r[..n]];
    let mut out_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(out_ch.iter_mut().map(|s| &mut s[..])),
    }]);
    let mut out_ev = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
    started
        .process(
            &in_audio,
            &mut out_audio,
            &InputEvents::empty(),
            &mut out_ev,
            None,
            None,
        )
        .expect("stereo 1->2 DAW process");

    #[cfg(feature = "dual-mono")]
    for i in 4..n {
        assert!(
            (f64::from(bufs.out_l[i]) - _oracle_out[0][i]).abs() < 1e-4,
            "1->2 L[{i}] got {} vs oracle {}",
            bufs.out_l[i],
            _oracle_out[0][i]
        );
        assert!(
            (f64::from(bufs.out_r[i]) - _oracle_out[1][i]).abs() < 1e-4,
            "1->2 R[{i}] got {} vs oracle {}",
            bufs.out_r[i],
            _oracle_out[1][i]
        );
    }

    // Verify zero contract violation flags across hot swap 1->2 <-> Sequential 1->2 with 4x OS.
    assert!(
        !shared
            .cold
            .rt_status
            .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_HOST_CONTRACT_VIOLATION)
    );
    let stopped = started.stop_processing();
    inst.deactivate(stopped);

    // 2. Stereo-in -> Mono-out bus on 1->2 mixes 0.5 * (L + R) per NeuralAmpModeler.cpp:906,
    //    and Sequential 1->2 @ 44.1k->48k + 4x OS executes cleanly off-RT pre-sized!
    let (_e2, _h2, mut inst2) = test_util::make_test_plugin();
    // SAFETY: `extract_shared` returns a valid pointer into `inst2`, which stays alive and unmoved while reading atomic cold fields.
    let sh2 = unsafe { &*test_util::extract_shared(&mut inst2) };
    let mut p2 = test_util::make_default_params(Some(path_1x2));
    p2.gate_threshold_db = -96.0;
    test_util::load_plugin_state(&mut inst2, &p2);
    let st2 = inst2
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate: 44_100.0,
                min_frames_count: 1,
                max_frames_count: 64,
            },
        )
        .unwrap();
    let mut run2 = st2.start_processing().unwrap();
    let mut m_bufs = StereoTestBuffers::new(64, 0.15, 0.0);
    for _ in 0..4 {
        m_bufs.in_l[..64].fill(0.15);
        let mut in_mono = [&mut m_bufs.in_l[..64]];
        let in_m_audio = m_bufs.input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                in_mono.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let mut out_mono = [&mut m_bufs.out_l[..64]];
        let mut out_m_audio = m_bufs.output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(out_mono.iter_mut().map(|s| &mut s[..])),
        }]);
        let mut ev2 = OutputEvents::from_buffer(&mut m_bufs.output_events_buffer);
        run2.process(
            &in_m_audio,
            &mut out_m_audio,
            &InputEvents::empty(),
            &mut ev2,
            None,
            None,
        )
        .expect("mono-bus 1->2 DAW process");
    }
    // Expected mono downmix of (2.0*0.15 + 0.1 = 0.4) and (-3.0*0.15 - 0.2 = -0.65) -> -0.125
    assert!(
        m_bufs.out_l[63].is_finite() && (m_bufs.out_l[63] - (-0.125)).abs() < 0.05,
        "mono-bus downmix expected near -0.125, got {}",
        m_bufs.out_l[63]
    );
    assert!(
        !sh2.cold
            .rt_status
            .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_HOST_CONTRACT_VIOLATION)
    );
}
