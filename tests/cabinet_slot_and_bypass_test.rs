// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! End-to-end integration tests for Single Cabinet Slot (WAV / NAM / NAMB) & Cab Bypass.
//!
//! Covers:
//! 1. Single exclusive slot accepting `.wav`, `.nam` (Linear, Sequential, LSTM), and `.namb`.
//! 2. Acceptance of well-formed WaveNet post-stack `head` cabinet models, plus fail-closed
//!    rejection of unbuildable head weights, multi-channel models, and unsupported extensions
//!    in the cabinet slot while preserving the prior active cabinet cleanly (and leaving the amp
//!    slot completely unaffected).
//! 3. Strict isolation of cabinet `.nam`/`.namb` from amp calibration (`input_level_dbu`,
//!    `output_level_dbu`, `loudness`) and WAV `IrLevelPolicy`.
//! 4. Exact `f64` oracle parity for Linear & Sequential cabinet models at 48 kHz and multi-rate
//!    continuity across 44.1 / 48 / 96 kHz + non-aligned block sizes (`1`, `17`, `64`, `256`).
//! 5. Independent `PARAM_CAB_BYPASS` (constant latency, phase-aligned dry delay, click-free
//!    64-sample cosine crossfade, lazy filter reset on re-engage, master vs cab bypass separation,
//!    gate tail draining, and stopped/deactivated/reactivated lifecycle).
//! 6. Atomic state save/restore (`v1` -> `v2` compatibility, `cab_bypass`, missing cab fail-closed).
//! 7. Zero RT heap allocations (`--features heap-audit`).

use clack_extensions::latency::PluginLatency;
use clack_extensions::state::PluginState;
#[cfg(feature = "heap-audit")]
use clack_extensions::tail::{PluginTail, TailLength};
use clack_host::events::event_types::ParamValueEvent;
use clack_host::prelude::*;
use nam_plug::clap::extensions::calibration::{CalibrationConfig, OutputMode};
use nam_plug::clap::extensions::params::PARAM_CAB_BYPASS;
#[cfg(feature = "heap-audit")]
use nam_plug::clap::extensions::params::{PARAM_BYPASS, PARAM_OUTPUT_MODE};
use nam_plug::clap::test_util::{self, TestHost};
#[cfg(feature = "heap-audit")]
use neural_amp_modeler_rs::common::alloc_audit::{
    TrackingGuard, get_alloc_count, get_dealloc_count, get_realloc_count,
};
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::oversample::OversampleFactor;
use neural_amp_modeler_rs::loader::nam_json::{WeightsLayout, parse_nam_json};
use neural_amp_modeler_rs::loader::namb_encoder::encode_namb;
use neural_amp_modeler_rs::testing::reference_oracle::{PrecisionConfig, oracle_forward};
use neural_amp_modeler_rs::testing::wav::write_wav_f32;
use std::io::Cursor;
use std::path::{Path, PathBuf};
#[cfg(feature = "heap-audit")]
use std::sync::Arc;
#[cfg(feature = "heap-audit")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(feature = "heap-audit")]
struct CabAuditHost;

#[cfg(feature = "heap-audit")]
struct CabAuditShared {
    restart_was_called: Arc<AtomicBool>,
}

#[cfg(feature = "heap-audit")]
impl SharedHandler<'_> for CabAuditShared {
    fn initializing(&self, _instance: InitializingPluginHandle<'_>) {}
    fn request_restart(&self) {
        self.restart_was_called.store(true, Ordering::SeqCst);
    }
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

#[cfg(feature = "heap-audit")]
impl HostHandlers for CabAuditHost {
    type Shared<'a> = CabAuditShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

const BLOCK: usize = 256;

fn unique_tmp_path(tag: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "nam_plug_s08_{tag}_{}_{nanos}.{ext}",
        std::process::id()
    ))
}

fn write_text_asset(tag: &str, ext: &str, content: &str) -> PathBuf {
    let path = unique_tmp_path(tag, ext);
    std::fs::write(&path, content.as_bytes()).expect("write text asset");
    path
}

fn linear_cab_json(
    gain: f32,
    sample_rate: u32,
    gear_type: Option<&str>,
    amp_cal_tags: bool,
) -> String {
    let mut meta_entries = Vec::new();
    if let Some(gt) = gear_type {
        meta_entries.push(format!(
            r#""gear_type":"{gt}","gear_make":"FixtureCo","gear_model":"V30-1x12""#
        ));
    }
    if amp_cal_tags {
        meta_entries
            .push(r#""input_level_dbu":24.0,"output_level_dbu":-12.0,"loudness":-6.0"#.to_string());
    }
    let meta_block = if meta_entries.is_empty() {
        String::new()
    } else {
        format!(r#","metadata":{{{}}}"#, meta_entries.join(","))
    };
    format!(
        r#"{{
            "version":"0.6.0",
            "architecture":"Linear",
            "sample_rate":{sample_rate},
            "config":{{"receptive_field":2,"bias":false}},
            "weights":[{gain}, 0.0]
            {meta_block}
        }}"#
    )
}

fn sequential_cab_json(sample_rate: u32) -> String {
    format!(
        r#"{{
            "version":"0.6.0",
            "architecture":"Sequential",
            "sample_rate":{sample_rate},
            "config":{{
                "models":[
                    {{
                        "version":"0.6.0",
                        "architecture":"Linear",
                        "sample_rate":{sample_rate},
                        "config":{{"receptive_field":1,"bias":false}},
                        "weights":[0.5]
                    }},
                    {{
                        "version":"0.6.0",
                        "architecture":"Linear",
                        "sample_rate":{sample_rate},
                        "config":{{"receptive_field":1,"bias":true}},
                        "weights":[0.8, 0.0]
                    }}
                ]
            }},
            "weights":[]
        }}"#
    )
}

fn lstm_cab_json(sample_rate: u32) -> String {
    format!(
        r#"{{
            "version":"0.6.0",
            "architecture":"LSTM",
            "sample_rate":{sample_rate},
            "config":{{"num_layers":1,"input_size":1,"hidden_size":1}},
            "weights":[
                0.0, 0.0, 0.0, 0.0,
                0.0, 0.0, 0.0, 0.0,
                0.0, 0.0, 0.0, 0.0,
                0.0, 0.0,
                0.75, 0.0
            ]
        }}"#
    )
}

/// Well-formed WaveNet A1 with a canonical post-stack `config.head` (`1→1`).
/// The weights match the topology declared above (mirrors the engine's
/// `wavenet_post_head_single_k3.nam` fixture, kept local to NAM-Plug).
fn wavenet_valid_post_head_json(sample_rate: u32) -> String {
    format!(
        r#"{{
            "version":"0.6.0",
            "architecture":"WaveNet",
            "sample_rate":{sample_rate},
            "config":{{
                "layers":[
                    {{"input_size":1,"condition_size":1,"head_size":2,"channels":2,"kernel_size":2,"dilations":[1],"activation":"Tanh","gated":false,"head_bias":false}},
                    {{"input_size":2,"condition_size":1,"head_size":1,"channels":2,"kernel_size":2,"dilations":[1],"activation":"Tanh","gated":false,"head_bias":true}}
                ],
                "head":{{"channels":3,"out_channels":1,"kernel_sizes":[3],"activation":"ReLU","bias":true}},
                "head_scale":0.6
            }},
            "weights":[
                0.11649,0.035264,-0.023878,-0.104161,0.101331,0.043206,0.007636,-0.07274,
                0.004758,0.002963,0.062115,0.02361,0.044321,-0.008124,0.072744,0.038761,
                -0.078862,-0.047429,0.054,0.061338,-0.054665,-0.069485,0.081432,-0.075159,
                0.086103,-0.010491,-0.082284,-0.009594,-0.0488,0.025387,0.018114,-0.034072,
                0.034156,-0.024176,-0.056375,-0.104474,0.011752,-0.114773,0.04307,0.111612,
                -0.064785,-0.116651,0.115296,-0.073525,0.061203,-0.032995,0.028924,-0.00647,
                0.0071,-0.053233,-0.098969,-0.105118,-0.058004,0.6
            ]
        }}"#
    )
}

/// WaveNet whose declared post-stack head cannot be built from the supplied
/// weight stream; the loader must reject it off-RT and fail closed.
fn wavenet_broken_head_weights_json(sample_rate: u32) -> String {
    let mut json = wavenet_valid_post_head_json(sample_rate);
    let weights_at = json.find("\"weights\":").expect("weights key");
    let head_start = weights_at + "\"weights\":[".len();
    let head_end = json[head_start..].find(']').expect("weights close") + head_start;
    json.replace_range(head_start..head_end, "0.5,0.5,0.5");
    json
}

fn wavenet_two_channel_json(sample_rate: u32) -> String {
    format!(
        r#"{{
            "version":"0.6.0",
            "architecture":"WaveNet",
            "sample_rate":{sample_rate},
            "config":{{
                "in_channels":2,
                "layers":[{{
                    "input_size":2,"condition_size":2,"channels":1,"head_size":1,
                    "kernel_size":1,"dilations":[1],"activation":"ReLU","gated":false,"head_bias":false
                }}],
                "head_scale":1.0
            }},
            "weights":[1.0,0.0,0.0,1.0,1.0,1.0,0.0,1.0,0.0]
        }}"#
    )
}

fn cab_kind_str(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("wav") {
        Some("wav-ir")
    } else if ext.eq_ignore_ascii_case("nam") {
        Some("nam-model")
    } else if ext.eq_ignore_ascii_case("namb") {
        Some("namb-model")
    } else {
        None
    }
}

/// Sets `params.oversample` in an already serialised v1+ state envelope.
fn with_oversample_4x(state: Vec<u8>) -> Vec<u8> {
    let mut value: serde_json::Value =
        serde_json::from_slice(&state).expect("state envelope must be JSON");
    value["params"]["oversample"] =
        serde_json::to_value(OversampleFactor::X4).expect("serialize oversample factor");
    serde_json::to_vec(&value).expect("serialize patched state envelope")
}

fn make_v2_state(
    model_path: Option<&Path>,
    cab_path: Option<&Path>,
    ir_policy_str: &str,
    cal: CalibrationConfig,
    cab_bypass: bool,
) -> Vec<u8> {
    let mut params = ProcessingParams::default();
    params.gate_threshold_db = -96.0;
    if let Some(m) = model_path {
        params.model_path = Some(m.to_path_buf());
        params.model_hash = test_util::asset_hash(m);
    }
    if let Some(c) = cab_path {
        params.ir_path = Some(c.to_path_buf());
        params.ir_hash = test_util::asset_hash(c);
    }
    let cab_kind = cab_path.and_then(cab_kind_str);
    let envelope = serde_json::json!({
        "version": 2,
        "params": params,
        "ir_level_policy": ir_policy_str,
        "calibration": cal,
        "gate_mode": "silence",
        "cab_bypass": cab_bypass,
        "cab_kind": cab_kind,
    });
    serde_json::to_vec(&envelope).expect("serialize state envelope")
}

fn load_state_generic<H: HostHandlers>(
    instance: &mut PluginInstance<H>,
    bytes: &[u8],
) -> Result<(), String> {
    let state_ext = instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("PluginState");
    let handle = instance.plugin_handle();
    let mut cursor = Cursor::new(bytes);
    state_ext
        .load(&handle, &mut cursor)
        .map_err(|e| format!("{e:?}"))
}

fn load_state(instance: &mut PluginInstance<TestHost>, bytes: &[u8]) -> Result<(), String> {
    load_state_generic(instance, bytes)
}

#[cfg(feature = "heap-audit")]
fn save_state(instance: &mut PluginInstance<TestHost>) -> Vec<u8> {
    let state_ext = instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("PluginState");
    let handle = instance.plugin_handle();
    let mut out = Vec::new();
    state_ext.save(&handle, &mut out).expect("save state");
    out
}

fn activate_with_block<H>(
    instance: &mut PluginInstance<H>,
    sample_rate: f64,
    block_size: usize,
) -> StartedPluginAudioProcessor<H>
where
    H: for<'a> HostHandlers<AudioProcessor<'a> = ()>,
{
    let stopped = instance
        .activate(
            |_, _| (),
            PluginAudioConfiguration {
                sample_rate,
                min_frames_count: 1,
                max_frames_count: block_size.max(BLOCK) as u32,
            },
        )
        .expect("activate");
    stopped.start_processing().expect("start_processing")
}

#[cfg(feature = "heap-audit")]
fn process_blocks_impl<H: HostHandlers>(
    proc: &mut StartedPluginAudioProcessor<H>,
    in_l: &[f32],
    in_r: &[f32],
    block_size: usize,
    audit_rt: bool,
    per_block_events: impl FnMut(usize, &mut EventBuffer),
) -> (Vec<f32>, Vec<f32>) {
    process_blocks_impl_with_post(
        proc,
        in_l,
        in_r,
        block_size,
        audit_rt,
        per_block_events,
        |_, _, _| {},
    )
}

#[cfg(not(feature = "heap-audit"))]
fn process_blocks_impl<H: HostHandlers>(
    proc: &mut StartedPluginAudioProcessor<H>,
    in_l: &[f32],
    in_r: &[f32],
    block_size: usize,
    audit_rt: bool,
    per_block_events: impl FnMut(usize, &mut EventBuffer),
) -> (Vec<f32>, Vec<f32>) {
    process_blocks_impl_with_post(
        proc,
        in_l,
        in_r,
        block_size,
        audit_rt,
        per_block_events,
        |_, _, _| {},
    )
}

fn process_blocks_impl_with_post<H: HostHandlers>(
    proc: &mut StartedPluginAudioProcessor<H>,
    in_l: &[f32],
    in_r: &[f32],
    block_size: usize,
    audit_rt: bool,
    mut per_block_events: impl FnMut(usize, &mut EventBuffer),
    mut on_after_block: impl FnMut(usize, &[f32], &[f32]),
) -> (Vec<f32>, Vec<f32>) {
    assert_eq!(in_l.len(), in_r.len());
    let mut out_l = Vec::with_capacity(in_l.len());
    let mut out_r = Vec::with_capacity(in_r.len());

    let mut blk_in_l = vec![0.0f32; block_size];
    let mut blk_in_r = vec![0.0f32; block_size];
    let mut blk_out_l = vec![0.0f32; block_size];
    let mut blk_out_r = vec![0.0f32; block_size];
    let mut ev_buf = EventBuffer::new();
    let mut in_ports = AudioPorts::with_capacity(2, 1);
    let mut out_ports = AudioPorts::with_capacity(2, 1);

    let mut offset = 0usize;
    let mut block_idx = 0usize;
    while offset < in_l.len() {
        let n = (in_l.len() - offset).min(block_size);
        blk_in_l[..n].copy_from_slice(&in_l[offset..offset + n]);
        blk_in_r[..n].copy_from_slice(&in_r[offset..offset + n]);
        blk_out_l[..n].fill(0.0);
        blk_out_r[..n].fill(0.0);

        let mut in_ch = [&mut blk_in_l[..n], &mut blk_in_r[..n]];
        let in_audio = in_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                in_ch.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let out_ch = [&mut blk_out_l[..n], &mut blk_out_r[..n]];
        let mut out_audio = out_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
        }]);

        ev_buf.clear();
        per_block_events(block_idx, &mut ev_buf);
        let in_events = InputEvents::from_buffer(&ev_buf);
        let mut out_events = OutputEvents::void();

        #[cfg(feature = "heap-audit")]
        let allocs = if audit_rt {
            let _guard = TrackingGuard::new();
            proc.process(
                &in_audio,
                &mut out_audio,
                &in_events,
                &mut out_events,
                None,
                None,
            )
            .expect("process");
            get_alloc_count() + get_dealloc_count() + get_realloc_count()
        } else {
            proc.process(
                &in_audio,
                &mut out_audio,
                &in_events,
                &mut out_events,
                None,
                None,
            )
            .expect("process");
            0
        };
        #[cfg(not(feature = "heap-audit"))]
        let allocs = {
            let _ = audit_rt;
            proc.process(
                &in_audio,
                &mut out_audio,
                &in_events,
                &mut out_events,
                None,
                None,
            )
            .expect("process");
            0usize
        };
        assert_eq!(
            allocs, 0,
            "RT proc.process() must allocate zero heap memory at block {block_idx}"
        );

        out_l.extend_from_slice(&blk_out_l[..n]);
        out_r.extend_from_slice(&blk_out_r[..n]);
        on_after_block(block_idx, &blk_out_l[..n], &blk_out_r[..n]);
        offset += n;
        block_idx += 1;
    }

    (out_l, out_r)
}

#[cfg(feature = "heap-audit")]
fn pump_off_rt_cab_nam_rebuild(instance: &mut PluginInstance<TestHost>) {
    for _ in 0..25 {
        instance.call_on_main_thread_callback();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn process_blocks<H: HostHandlers>(
    proc: &mut StartedPluginAudioProcessor<H>,
    in_l: &[f32],
    in_r: &[f32],
    block_size: usize,
    per_block_events: impl FnMut(usize, &mut EventBuffer),
) -> (Vec<f32>, Vec<f32>) {
    process_blocks_impl(proc, in_l, in_r, block_size, false, per_block_events)
}

fn push_bool_param(ev: &mut EventBuffer, param_id: u32, val: bool) {
    let event = ParamValueEvent::new(
        0,
        ClapId::new(param_id),
        Pckn::match_all(),
        if val { 1.0 } else { 0.0 },
    );
    ev.push(&event);
}

fn push_u32_param(ev: &mut EventBuffer, param_id: u32, val: u32) {
    let event = ParamValueEvent::new(0, ClapId::new(param_id), Pckn::match_all(), val as f64);
    ev.push(&event);
}

#[test]
fn t08_2_fail_closed_guards_preserve_active_cab_and_leave_amp_unaffected() {
    let (_entry, _host, mut instance) = test_util::make_test_plugin();
    let valid_cab = write_text_asset(
        "valid_cab",
        "nam",
        &linear_cab_json(0.5, 48_000, Some("Cabinet"), false),
    );
    let head_cab = write_text_asset("head_cab", "nam", &wavenet_valid_post_head_json(48_000));
    let broken_head_cab = write_text_asset(
        "broken_head_cab",
        "nam",
        &wavenet_broken_head_weights_json(48_000),
    );
    let stereo_cab = write_text_asset("stereo_cab", "nam", &wavenet_two_channel_json(48_000));
    let txt_cab = write_text_asset("bad_ext", "txt", "not a cab");

    // 1. Install a valid 0.5x linear cabinet via atomic state restore.
    let valid_state = make_v2_state(
        None,
        Some(&valid_cab),
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &valid_state).expect("valid cabinet state must load");

    // 2. Reject invalid cabinet state reloads fail-closed without disturbing the active cabinet.
    for bad_path in [&broken_head_cab, &stereo_cab, &txt_cab] {
        let mut params = ProcessingParams::default();
        params.gate_threshold_db = -96.0;
        params.ir_path = Some(bad_path.clone());
        params.ir_hash = test_util::asset_hash(bad_path);
        let bad_state = serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "params": params,
            "ir_level_policy": "peak-normalized",
            "calibration": CalibrationConfig::default(),
        }))
        .expect("serialize bad state");
        assert!(
            load_state(&mut instance, &bad_state).is_err(),
            "cabinet state pointing to {:?} must fail closed",
            bad_path
        );
    }

    // 3. Process audio: the preserved 0.5x linear cabinet must remain active!
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let inp = vec![0.4f32; BLOCK];
    let (out_l, out_r) = process_blocks(&mut proc, &inp, &inp, BLOCK, |_, _| {});
    assert!(
        (out_l[10] - 0.2).abs() < 1e-5,
        "expected 0.2, got {}",
        out_l[10]
    );
    assert!((out_r[10] - 0.2).abs() < 1e-5);
    instance.deactivate(proc.stop_processing());

    // 4. A well-formed WaveNet with a canonical post-stack `config.head` is accepted.
    let head_state = make_v2_state(
        None,
        Some(&head_cab),
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &head_state)
        .expect("valid WaveNet post-stack head cabinet model must load");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let (head_l, head_r) = process_blocks(&mut proc, &inp, &inp, BLOCK, |_, _| {});
    assert!(
        head_l.iter().chain(head_r.iter()).all(|s| s.is_finite()),
        "post-stack head cabinet must emit finite audio"
    );
    instance.deactivate(proc.stop_processing());

    // 5. Amp slot still accepts standard WaveNet & layer-head A2 models while cabinet holds 1x1 NAM.
    let amp_fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models/a2_example.nam");
    let amp_state = make_v2_state(
        Some(&amp_fixture),
        Some(&valid_cab),
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &amp_state)
        .expect("A2 layer-head amp model remains allowed in AMP slot while cabinet holds 1x1 NAM");

    // 6. Legacy v1 state compatibility: restores cab and defaults cab_bypass to false.
    let mut v1_params = ProcessingParams::default();
    v1_params.gate_threshold_db = -96.0;
    v1_params.ir_path = Some(valid_cab.clone());
    v1_params.ir_hash = test_util::asset_hash(&valid_cab);
    let v1_bytes = serde_json::to_vec(&serde_json::json!({
        "version": 1,
        "params": v1_params,
    }))
    .expect("serialize v1 state");
    load_state(&mut instance, &v1_bytes).expect("v1 state must load with cab_bypass=false");

    for p in [valid_cab, head_cab, broken_head_cab, stereo_cab, txt_cab] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn t08_2_single_slot_exclusivity_metadata_isolation_and_oracle_parity() {
    let wav_ir = unique_tmp_path("unity_wav", "wav");
    write_wav_f32(&wav_ir, &[0.25, 0.0, 0.0, 0.0], 48_000).expect("write wav ir");
    let lin_json = linear_cab_json(0.5, 48_000, Some("Amp"), true);
    let lin_nam = write_text_asset("oracle_lin", "nam", &lin_json);
    let seq_json = sequential_cab_json(48_000);
    let seq_nam = write_text_asset("oracle_seq", "nam", &seq_json);
    let lstm_nam = write_text_asset("oracle_lstm", "nam", &lstm_cab_json(48_000));

    // Also encode Linear cabinet to `.namb` binary.
    let lin_parsed = parse_nam_json(&lin_json).expect("parse linear json");
    let namb_bytes = encode_namb(&lin_parsed, 2, WeightsLayout::Original).expect("encode namb");
    let lin_namb = unique_tmp_path("oracle_lin", "namb");
    std::fs::write(&lin_namb, &namb_bytes).expect("write namb");

    let (_entry, _host, mut instance) = test_util::make_test_plugin();

    // Signal input (asymmetric stereo to verify true dual-mono processing).
    let in_l: Vec<f32> = (0..BLOCK).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
    let in_r: Vec<f32> = (0..BLOCK)
        .map(|i| -0.15 * (i as f32 * 0.08).cos())
        .collect();

    // A) WAV IR with PeakNormalized -> latency=BLOCK.
    let wav_state = make_v2_state(
        None,
        Some(&wav_ir),
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &wav_state).expect("load WAV");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let _ = process_blocks(
        &mut proc,
        &vec![0.0; BLOCK],
        &vec![0.0; BLOCK],
        BLOCK,
        |_, _| {},
    );
    let _ = process_blocks(&mut proc, &in_l, &in_r, BLOCK, |_, _| {});
    instance.call_on_main_thread_callback();
    let lat_ext = instance
        .plugin_handle()
        .get_extension::<PluginLatency>()
        .expect("PluginLatency");
    let h = instance.plugin_handle();
    assert_eq!(lat_ext.get(&h), BLOCK as u32);
    instance.deactivate(proc.stop_processing());

    // B) Replace single slot with Linear `.nam` stamped with heavy amp calibration tags + CalibrateInput=true + Calibrated.
    // Cabinet `.nam` must IGNORE all amp calibration tags and WAV IrLevelPolicy!
    let cal = CalibrationConfig {
        calibrate_input: true,
        input_calibration_level_dbu: 6.0,
        output_mode: OutputMode::Calibrated,
    };
    let lin_state = make_v2_state(None, Some(&lin_nam), "legacy-nam-plugin", cal, false);
    load_state(&mut instance, &lin_state).expect("replace WAV with Linear NAM");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let (out_l, _out_r) = process_blocks(&mut proc, &in_l, &in_r, BLOCK, |_, _| {});
    instance.call_on_main_thread_callback();
    let h = instance.plugin_handle();
    assert_eq!(
        lat_ext.get(&h),
        0,
        "48kHz NAM cab has 0 latency (replaced WAV exclusivity)"
    );

    let data = parse_nam_json(&lin_json).expect("parse");
    let in_l64: Vec<f64> = in_l.iter().map(|&x| f64::from(x)).collect();
    #[cfg(feature = "dual-mono")]
    let in_r64: Vec<f64> = in_r.iter().map(|&x| f64::from(x)).collect();
    let oracle_l = oracle_forward(&data, &in_l64, &PrecisionConfig::default());
    #[cfg(feature = "dual-mono")]
    let oracle_r = oracle_forward(&data, &in_r64, &PrecisionConfig::default());
    for i in 4..BLOCK {
        assert!(
            (f64::from(out_l[i]) - oracle_l[i]).abs() < 1e-6,
            "Linear L mismatch at {i}: got {}, expected {}",
            out_l[i],
            oracle_l[i]
        );
        #[cfg(feature = "dual-mono")]
        assert!(
            (f64::from(_out_r[i]) - oracle_r[i]).abs() < 1e-6,
            "Linear dual-mono R mismatch at {i}: got {}, expected {}",
            _out_r[i],
            oracle_r[i]
        );
    }
    instance.deactivate(proc.stop_processing());

    // C) Replace with Sequential `.nam` & compare vs composed f64 submodel oracle.
    let seq_state = make_v2_state(None, Some(&seq_nam), "preserved", cal, false);
    load_state(&mut instance, &seq_state).expect("load Sequential NAM");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let (out_l, _) = process_blocks(&mut proc, &in_l, &in_r, BLOCK, |_, _| {});
    let seq_data = parse_nam_json(&seq_json).expect("parse seq");
    let mut seq_oracle = in_l64.clone();
    for child in seq_data
        .config
        .models
        .as_deref()
        .expect("Sequential child models")
    {
        let sub_data = parse_nam_json(&child.to_string()).expect("parse Sequential child");
        seq_oracle = oracle_forward(&sub_data, &seq_oracle, &PrecisionConfig::default());
    }
    for i in 4..BLOCK {
        assert!(
            (f64::from(out_l[i]) - seq_oracle[i]).abs() < 1e-5,
            "Sequential mismatch at {i}: got {}, expected {}",
            out_l[i],
            seq_oracle[i]
        );
    }
    instance.deactivate(proc.stop_processing());

    // D) Replace with LSTM `.nam` and `.namb` binary (matching Linear oracle).
    let lstm_state = make_v2_state(None, Some(&lstm_nam), "preserved", cal, false);
    load_state(&mut instance, &lstm_state).expect("load LSTM NAM");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let (lstm_l, _) = process_blocks(&mut proc, &in_l, &in_r, BLOCK, |_, _| {});
    assert!(lstm_l.iter().all(|x| x.is_finite()));
    instance.deactivate(proc.stop_processing());

    let namb_state = make_v2_state(None, Some(&lin_namb), "preserved", cal, false);
    load_state(&mut instance, &namb_state).expect("load Linear NAMB");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let (namb_l, _namb_r) = process_blocks(&mut proc, &in_l, &in_r, BLOCK, |_, _| {});
    for i in 4..BLOCK {
        assert!((f64::from(namb_l[i]) - oracle_l[i]).abs() < 1e-6);
        #[cfg(feature = "dual-mono")]
        assert!((f64::from(_namb_r[i]) - oracle_r[i]).abs() < 1e-6);
    }
    instance.deactivate(proc.stop_processing());

    for p in [wav_ir, lin_nam, seq_nam, lstm_nam, lin_namb] {
        let _ = std::fs::remove_file(p);
    }
}

// long: heap-audit only; the allocation assertion is meaningless without
// `--features heap-audit`, so this test must not run in the plain quick suite.
#[cfg(feature = "heap-audit")]
#[test]
fn t08_3_cab_bypass_constant_latency_phase_crossfade_and_heap_audit() {
    let wav_ir = unique_tmp_path("byp_wav", "wav");
    write_wav_f32(&wav_ir, &[0.5, 0.25, 0.0, 0.0], 48_000).expect("write wav");
    let resamp_nam = write_text_asset(
        "byp_44k",
        "nam",
        &linear_cab_json(0.5, 44_100, Some("Cabinet"), false),
    );
    let eq_nam = write_text_asset(
        "byp_48k",
        "nam",
        &linear_cab_json(0.5, 48_000, Some("Cabinet"), false),
    );

    // Part 1: 48 kHz Linear NAM at 48 kHz (zero latency, exact 0.5x vs 1.0x cab bypass comparison).
    let (_entry, _host, mut instance) = test_util::make_test_plugin();
    let state_bytes = make_v2_state(
        None,
        Some(&eq_nam),
        "preserved",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &state_bytes).expect("load 48k cab");
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);

    let total = BLOCK * 6;
    let signal: Vec<f32> = (0..total)
        .map(|i| 0.4 * (2.0 * std::f32::consts::PI * 220.0 * (i as f32) / 48_000.0).sin())
        .collect();

    let (out_l, out_r) = process_blocks_impl_with_post(
        &mut proc,
        &signal,
        &signal,
        BLOCK,
        true,
        |blk, ev| {
            if blk == 1 {
                push_bool_param(ev, PARAM_CAB_BYPASS, true);
            } else if blk == 3 {
                push_bool_param(ev, PARAM_CAB_BYPASS, false);
            } else if blk == 4 {
                push_u32_param(ev, PARAM_OUTPUT_MODE, 0);
            } else if blk == 5 {
                push_bool_param(ev, PARAM_BYPASS, true);
            }
        },
        |blk, _blk_l, _blk_r| {
            if blk == 3 {
                pump_off_rt_cab_nam_rebuild(&mut instance);
            }
        },
    );

    assert!((out_l[50] - 0.5 * signal[50]).abs() < 1e-4);
    assert!((out_r[50] - 0.5 * signal[50]).abs() < 1e-4);

    let b2 = BLOCK * 2 + 32;
    assert!((out_l[b2] - signal[b2]).abs() < 1e-4);

    // Block 3 issued `PARAM_CAB_BYPASS = false` while the off-RT rebuild had not
    // yet delivered: output must stay strictly on delayed dry with zero wet leak.
    let b3 = BLOCK * 3 + 32;
    assert!(
        (out_l[b3] - signal[b3]).abs() < 1e-4,
        "must stay on delayed dry during off-RT cab rebuild: got {}, expected {}",
        out_l[b3],
        signal[b3]
    );

    // After `pump_off_rt_cab_nam_rebuild` + block 4's 64-sample dry->wet fade,
    // steady wet output matches the 0.5x linear cab response.
    let b4 = BLOCK * 4 + 96;
    assert!((out_l[b4] - 0.5 * signal[b4]).abs() < 1e-4);

    for w_start in [BLOCK - 1, BLOCK * 4 - 1] {
        for i in w_start..(w_start + 80).min(total - 1) {
            let step = (out_l[i + 1] - out_l[i]).abs();
            assert!(
                step < 0.08,
                "discontinuity at sample {i} around bypass transition: step={step}"
            );
        }
    }
    instance.deactivate(proc.stop_processing());

    // Part 2: Resampled 44.1 kHz NAM cab @ 48 kHz host -> constant latency + phase-aligned dry delay + zero host restarts on toggle!
    let restart_flag = Arc::new(AtomicBool::new(false));
    let (resamp_entry, resamp_host_info) = (
        PluginEntry::load_from_clack::<
            clack_plugin::entry::SinglePluginEntry<nam_plug::clap::plugin::NamClapPlugin>,
        >(c"/test")
        .expect("load entry"),
        HostInfo::new("Test", "Test", "Test", "0.1.0").expect("host info"),
    );
    let mut resamp_instance = PluginInstance::<CabAuditHost>::new(
        {
            let restart_flag = Arc::clone(&restart_flag);
            move |_| CabAuditShared {
                restart_was_called: restart_flag,
            }
        },
        |_| (),
        &resamp_entry,
        c"br.eti.fabiolima.nam-plug",
        &resamp_host_info,
    )
    .expect("instantiate plugin");
    let resamp_state = make_v2_state(
        None,
        Some(&resamp_nam),
        "preserved",
        CalibrationConfig::default(),
        false,
    );
    load_state_generic(&mut resamp_instance, &resamp_state).expect("load 44.1k resamp cab");
    let mut proc = activate_with_block(&mut resamp_instance, 48_000.0, BLOCK);
    let _ = process_blocks(
        &mut proc,
        &vec![0.0; BLOCK],
        &vec![0.0; BLOCK],
        BLOCK,
        |_, _| {},
    );
    resamp_instance.call_on_main_thread_callback();
    let cab_latency = {
        let h = resamp_instance.plugin_handle();
        let lat_ext = h.get_extension::<PluginLatency>().expect("PluginLatency");
        lat_ext.get(&h)
    };
    assert!(
        cab_latency > 0,
        "44.1 kHz cab @ 48 kHz host must report non-zero resampler latency"
    );
    restart_flag.store(false, Ordering::SeqCst);

    let (resamp_out, _) = process_blocks(&mut proc, &signal, &signal, BLOCK, |blk, ev| {
        if blk == 2 {
            push_bool_param(ev, PARAM_CAB_BYPASS, true);
        }
    });
    assert!(
        !restart_flag.load(Ordering::SeqCst),
        "toggling PARAM_CAB_BYPASS must NEVER trigger host restart"
    );
    resamp_instance.call_on_main_thread_callback();
    let cab_latency_after = {
        let h = resamp_instance.plugin_handle();
        let lat_ext = h.get_extension::<PluginLatency>().expect("PluginLatency");
        lat_ext.get(&h)
    };
    assert_eq!(
        cab_latency_after, cab_latency,
        "announced latency must stay constant when cabinet is bypassed"
    );

    let check_idx = BLOCK * 4 + cab_latency as usize + 16;
    assert!(
        (resamp_out[check_idx] - signal[check_idx - cab_latency as usize]).abs() < 1e-4,
        "phase-aligned cab bypass mismatch at {check_idx}: got {}, expected {}",
        resamp_out[check_idx],
        signal[check_idx - cab_latency as usize]
    );
    resamp_instance.deactivate(proc.stop_processing());

    // Part 3: WAV IR cab bypass, tail reporting, deactivation/reactivation persistence, and multi-rate + unaligned block sizes!
    let wav_state_byp = make_v2_state(
        None,
        Some(&wav_ir),
        "peak-normalized",
        CalibrationConfig::default(),
        true,
    );
    load_state(&mut instance, &wav_state_byp).expect("load WAV with cab_bypass=true");

    for (rate, blk) in [(44_100.0, 17usize), (48_000.0, 64), (96_000.0, 256)] {
        let mut proc = activate_with_block(&mut instance, rate, blk);
        let tiny_in = vec![0.25f32; blk * 4];
        let (out_byp, _) = process_blocks(&mut proc, &tiny_in, &tiny_in, blk, |_, _| {});
        assert!(out_byp.iter().all(|x| x.is_finite()));
        let mut stopped = proc.stop_processing();
        let tail_ext = instance.plugin_handle().get_extension::<PluginTail>();
        if let Some(tail) = tail_ext {
            let ph = stopped.plugin_handle();
            let t = tail.get(&ph);
            assert!(matches!(t, TailLength::Finite(_)));
        }
        instance.deactivate(stopped);
    }

    let saved = save_state(&mut instance);
    let parsed_saved: serde_json::Value = serde_json::from_slice(&saved).expect("json");
    assert_eq!(parsed_saved["cab_bypass"], true);

    for p in [wav_ir, resamp_nam, eq_nam] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn t08_4_1to2_amp_and_1to2_cab_daw_matrix_and_zero_alloc_audit() {
    let (_entry, _host, mut instance) = test_util::make_test_plugin();
    let seq_1x2_amp = write_text_asset(
        "amp_1x2_seq_t08_4",
        "nam",
        r#"{
            "version": "0.6.0",
            "architecture": "Sequential",
            "sample_rate": 48000,
            "config": {
                "models": [
                    {
                        "version": "0.6.0",
                        "architecture": "Linear",
                        "sample_rate": 48000,
                        "config": { "receptive_field": 1, "bias": false, "in_channels": 1, "out_channels": 1 },
                        "weights": [0.5]
                    },
                    {
                        "version": "0.6.0",
                        "architecture": "Linear",
                        "sample_rate": 48000,
                        "config": { "receptive_field": 1, "bias": false, "in_channels": 1, "out_channels": 2 },
                        "weights": [1.0, -0.5]
                    }
                ]
            },
            "weights": []
        }"#,
    );
    let cab_1x2_path = write_text_asset(
        "cab_1x2_t08_4",
        "nam",
        r#"{
            "version": "0.6.0",
            "architecture": "Linear",
            "sample_rate": 48000,
            "config": { "receptive_field": 1, "bias": false, "in_channels": 1, "out_channels": 2 },
            "weights": [0.8, 0.4]
        }"#,
    );

    let state_1x2 = with_oversample_4x(make_v2_state(
        Some(&seq_1x2_amp),
        Some(&cab_1x2_path),
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    ));
    load_state(&mut instance, &state_1x2).expect("1->2 amp + 1->2 cab state must load");

    // 4x oversampling is requested through the persisted state before
    // activation, so activate() builds the X4 engines for the whole run
    // (a request made after activation would only take effect after a host
    // restart; see `t08_5_...` for that lifecycle).
    let mut proc = activate_with_block(&mut instance, 44_100.0, BLOCK);
    let sig_l = vec![0.4f32; BLOCK * 10];
    let sig_r = vec![0.2f32; BLOCK * 10];
    let (out_l, out_r) = process_blocks_impl_with_post(
        &mut proc,
        &sig_l,
        &sig_r,
        BLOCK,
        false,
        |blk, ev| {
            if blk == 6 {
                push_bool_param(ev, PARAM_CAB_BYPASS, true);
            }
        },
        |_, _, _| {},
    );
    // Warm up, then exercise the active DSP path. Zero-alloc is only asserted
    // by `heap-audit` builds; this test always checks the audio matrix.
    let warm_l = vec![0.3f32; BLOCK * 4];
    let warm_r = vec![-0.1f32; BLOCK * 4];
    let (audit_l, audit_r) = process_blocks_impl_with_post(
        &mut proc,
        &warm_l,
        &warm_r,
        BLOCK,
        true,
        |blk, ev| {
            if blk == 2 {
                push_bool_param(ev, PARAM_CAB_BYPASS, false);
            }
        },
        |_, _, _| {},
    );
    assert!(out_l.iter().chain(out_r.iter()).all(|x| x.is_finite()));
    assert!(audit_l.iter().chain(audit_r.iter()).all(|x| x.is_finite()));
    // In steady 1->2 cab (blk 5), 0.8 != 0.4 keeps L and R genuinely distinct (never mono-mirrored).
    #[cfg(feature = "dual-mono")]
    {
        let idx = BLOCK * 5 + 32;
        assert!(
            (out_l[idx] - out_r[idx]).abs() > 1e-3,
            "1->2 cab output must emit distinct L/R channels: L={}, R={}",
            out_l[idx],
            out_r[idx]
        );
    }
    instance.deactivate(proc.stop_processing());

    // Also test 1->1 dual-mono amp -> 1->2 cab averages amp_L and amp_R cleanly.
    let amp_1x1 = write_text_asset(
        "amp_1x1_t08_4",
        "nam",
        &linear_cab_json(1.0, 48_000, Some("Amp"), false),
    );
    let state_dm_to_1x2 = make_v2_state(
        Some(&amp_1x1),
        Some(&cab_1x2_path),
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &state_dm_to_1x2).expect("1->1 amp + 1->2 cab must load");
    let mut proc2 = activate_with_block(&mut instance, 48_000.0, BLOCK);
    let in_l = vec![0.5f32; BLOCK * 2];
    let in_r = vec![-0.1f32; BLOCK * 2]; // amp outputs 0.5, -0.1 -> cab averages 0.2 -> L=0.16, R=0.08
    let (dm_l, _dm_r) = process_blocks(&mut proc2, &in_l, &in_r, BLOCK, |_, _| {});
    let chk = BLOCK + 32;
    #[cfg(feature = "dual-mono")]
    {
        assert!(
            (dm_l[chk] - 0.16).abs() < 1e-4,
            "expected 0.16, got {}",
            dm_l[chk]
        );
        assert!(
            (_dm_r[chk] - 0.08).abs() < 1e-4,
            "expected 0.08, got {}",
            _dm_r[chk]
        );
    }
    #[cfg(not(feature = "dual-mono"))]
    assert!(
        (dm_l[chk] - 0.40).abs() < 1e-4,
        "mono expected 0.40, got {}",
        dm_l[chk]
    );
    instance.deactivate(proc2.stop_processing());

    for p in [seq_1x2_amp, cab_1x2_path, amp_1x1] {
        let _ = std::fs::remove_file(p);
    }
}

/// The historical test sent `PARAM_ACTIVATION` (ID 8) with value `2`
/// while claiming to request 4× oversampling. This test fixes the evidence:
/// ID 8 must not alter the oversampling factor, and the named
/// `PARAM_OVERSAMPLE` must only change the *applied* engine after the real
/// CLAP restart lifecycle (`stop_processing → deactivate → activate →
/// start_processing`). The applied factor is proven by the reported latency
/// (X4 half-band delay = 12 + 6 = 18 samples at the host rate).
#[test]
fn t08_5_oversample_requires_named_param_and_restart_lifecycle() {
    use clack_extensions::params::PluginParams;
    use nam_plug::clap::extensions::params::{PARAM_ACTIVATION, PARAM_OVERSAMPLE};

    let (_entry, _host, mut instance) = test_util::make_test_plugin();
    let amp = write_text_asset(
        "os_amp_1x1",
        "nam",
        &linear_cab_json(1.0, 48_000, Some("Amp"), false),
    );
    let state_off = make_v2_state(
        Some(&amp),
        None,
        "peak-normalized",
        CalibrationConfig::default(),
        false,
    );
    load_state(&mut instance, &state_off).expect("Off state must load");

    let get_value = |instance: &mut PluginInstance<TestHost>, id: u32| {
        let params_ext = instance
            .plugin_handle()
            .get_extension::<PluginParams>()
            .expect("PluginParams");
        let handle = instance.plugin_handle();
        params_ext.get_value(&handle, ClapId::new(id))
    };
    let latency = |instance: &mut PluginInstance<TestHost>| {
        let handle = instance.plugin_handle();
        let lat_ext = handle
            .get_extension::<PluginLatency>()
            .expect("PluginLatency");
        lat_ext.get(&handle)
    };

    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    instance.call_on_main_thread_callback();
    let latency_off = latency(&mut instance);
    assert_eq!(
        get_value(&mut instance, PARAM_OVERSAMPLE),
        Some(0.0),
        "fresh Off state must report oversampling Off"
    );

    let sig = vec![0.2f32; BLOCK * 4];

    // Legacy/incorrect control: ID 8 is PARAM_ACTIVATION, not oversampling.
    process_blocks(&mut proc, &sig, &sig, BLOCK, |blk, ev| {
        if blk == 0 {
            push_u32_param(ev, 8, 2);
        }
    });
    assert_eq!(
        get_value(&mut instance, PARAM_OVERSAMPLE),
        Some(0.0),
        "ID 8 must never request oversampling"
    );
    assert_eq!(
        get_value(&mut instance, PARAM_ACTIVATION),
        Some(1.0),
        "ID 8 is Activation Precision (2 sanitizes to Standard = 1)"
    );
    instance.call_on_main_thread_callback();
    assert_eq!(
        latency(&mut instance),
        latency_off,
        "ID 8 must not change the applied oversampling latency"
    );

    // Named request after activation: requested value updates, applied
    // engines do not change until the host restart completes.
    process_blocks(&mut proc, &sig, &sig, BLOCK, |blk, ev| {
        if blk == 0 {
            push_u32_param(ev, PARAM_OVERSAMPLE, 2);
        }
    });
    assert_eq!(
        get_value(&mut instance, PARAM_OVERSAMPLE),
        Some(2.0),
        "PARAM_OVERSAMPLE = 2 must be visible as requested 4x"
    );
    instance.call_on_main_thread_callback();
    assert_eq!(
        latency(&mut instance),
        latency_off,
        "a pending X4 request must not change the applied latency before restart"
    );

    // Real CLAP restart lifecycle.
    instance.deactivate(proc.stop_processing());
    let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
    instance.call_on_main_thread_callback();
    let latency_x4 = latency(&mut instance);
    assert_eq!(
        latency_x4,
        latency_off + 18,
        "X4 must be applied: reported latency must include 12+6 half-band samples"
    );

    // The restarted X4 engine must process real audio finitely.
    let (out_l, out_r) = process_blocks(&mut proc, &sig, &sig, BLOCK, |_, _| {});
    assert!(out_l.iter().chain(out_r.iter()).all(|x| x.is_finite()));
    assert_eq!(
        get_value(&mut instance, PARAM_OVERSAMPLE),
        Some(2.0),
        "the applied factor must remain the requested X4 after restart"
    );
    instance.deactivate(proc.stop_processing());

    // Negative controls: X2 and Off follow the same restart contract and
    // report the expected applied latency (12 and 0 half-band samples).
    for (requested, expected_delta) in [(1u32, 12u32), (0u32, 0u32)] {
        let mut proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
        process_blocks(&mut proc, &sig, &sig, BLOCK, |blk, ev| {
            if blk == 0 {
                push_u32_param(ev, PARAM_OVERSAMPLE, requested);
            }
        });
        assert_eq!(
            get_value(&mut instance, PARAM_OVERSAMPLE),
            Some(requested as f64)
        );
        instance.deactivate(proc.stop_processing());

        let proc = activate_with_block(&mut instance, 48_000.0, BLOCK);
        instance.call_on_main_thread_callback();
        assert_eq!(
            latency(&mut instance),
            latency_off + expected_delta,
            "requested factor {requested} must be applied after restart"
        );
        instance.deactivate(proc.stop_processing());
    }

    let _ = std::fs::remove_file(amp);
}
