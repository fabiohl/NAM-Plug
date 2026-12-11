// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Reproducers for the gate-profile defects (state persistence, host flush,
//! restore publication, offset-accurate automation, reset blend and text
//! round-trip). Each ignored test encodes the expected contract and fails on the
//! current implementation; run with `--ignored` to observe the failures.

use crate::clap::extensions::calibration::CalibrationConfig;
use crate::clap::extensions::gate_mode::GateMode;
use crate::clap::extensions::ir_level_policy::IrLevelPolicy;
use crate::clap::extensions::params::{
    PARAM_DC_BLOCKER, PARAM_GATE_ACTIVE, PARAM_GATE_PROFILE, PARAM_OUTPUT_LIMIT, output_limit_to_u8,
};
use crate::clap::extensions::state::{ConditioningState, serialize_envelope_v3_with_cab};
use crate::clap::processor::NamClapProcessor;
use crate::clap::processor::dsp::musical_gate::GateStage;
use crate::clap::test_util::{self, StereoTestBuffers, TestHost};
use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use clack_extensions::params::{PluginAudioProcessorParams, PluginParams};
use clack_extensions::state_context::{PluginStateContext, StateContextType};
use clack_host::prelude::*;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy;
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
use std::ffi::CString;
use std::sync::atomic::Ordering;

const BLOCK_FRAMES: usize = 256;
const SR_48K: f64 = 48_000.0;

fn audio_config(frames: u32) -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate: SR_48K,
        min_frames_count: frames,
        max_frames_count: frames,
    }
}

pub(crate) fn audio_processor_ptr<H: HostHandlers>(
    instance: &mut PluginInstance<H>,
) -> *mut NamClapProcessor<'static> {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned pointer is only dereferenced while the instance remains in scope.
    unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |wrapper| Ok(wrapper.audio_processor().unwrap().as_ptr() as *mut _),
        )
        .unwrap()
    }
}

pub(crate) fn main_thread_ptr(
    instance: &mut PluginInstance<TestHost>,
) -> *const crate::clap::plugin::NamClapMainThread<'static> {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned pointer is only dereferenced while the instance remains in scope.
    unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
        )
        .unwrap()
    }
}

fn set_shared_gate_mode(instance: &mut PluginInstance<TestHost>, mode: u32) {
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics and no `&mut` to the same state is alive.
    let shared = unsafe { &*test_util::extract_shared(instance) };
    shared
        .ui_to_rt
        .param_gate_mode
        .store(mode, Ordering::Relaxed);
}

pub(crate) fn process_block_with_events(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    events: &[(u32, u32, f64)],
) {
    let mut event_buffer = EventBuffer::new();
    for &(time, id, value) in events {
        event_buffer.push(&ParamValueEvent::new(
            time,
            ClapId::new(id),
            Pckn::match_all(),
            value,
        ));
    }
    let input_events = InputEvents::from_buffer(&event_buffer);
    let mut bufs = StereoTestBuffers::new(BLOCK_FRAMES, 0.0, 0.0);
    let mut input_channels = [bufs.in_l.as_mut_slice(), bufs.in_r.as_mut_slice()];
    let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(
            input_channels.iter_mut().map(InputChannel::constant),
        ),
    }]);
    let output_channels = [bufs.out_l.as_mut_slice(), bufs.out_r.as_mut_slice()];
    let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
    }]);
    let mut out_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
    started
        .process(
            &input_audio,
            &mut output_audio,
            &input_events,
            &mut out_events,
            None,
            None,
        )
        .expect("process");
}

pub(crate) fn process_silent_block(started: &mut StartedPluginAudioProcessor<TestHost>) {
    process_block_with_events(started, &[]);
}

#[test]
fn repro_r1_profile_on_at_offset_is_reflected_in_same_block() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    {
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test.
        let processor = unsafe { &mut *audio_processor_ptr(&mut instance) };
        processor.gate_mode = GateMode::Musical;
        processor.gate_dirty = true;
    }
    set_shared_gate_mode(&mut instance, GateMode::Musical.to_u32());
    let mut started = stopped.start_processing().expect("start_processing");

    process_block_with_events(&mut started, &[(128, PARAM_GATE_PROFILE, 1.0)]);

    // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; no other borrow is alive.
    let processor = unsafe { &mut *audio_processor_ptr(&mut instance) };
    assert!(
        processor.gate_profile_enabled,
        "profile On at frame 128 must be effective by the end of the same block"
    );
    assert!(
        processor.musical_gate.profile_target(),
        "profile gate target must be armed by the end of the same block"
    );
}

#[test]
fn repro_r1_profile_on_at_frame_zero_is_reflected_in_same_block() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    {
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test.
        let processor = unsafe { &mut *audio_processor_ptr(&mut instance) };
        processor.gate_mode = GateMode::Musical;
        processor.gate_dirty = true;
    }
    set_shared_gate_mode(&mut instance, GateMode::Musical.to_u32());
    let mut started = stopped.start_processing().expect("start_processing");

    process_block_with_events(&mut started, &[(0, PARAM_GATE_PROFILE, 1.0)]);

    // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; no other borrow is alive.
    let processor = unsafe { &mut *audio_processor_ptr(&mut instance) };
    assert!(
        processor.gate_profile_enabled,
        "profile On at frame 0 must be effective within the same block"
    );
}

fn save_via_state_context(
    instance: &mut PluginInstance<TestHost>,
    context: StateContextType,
) -> serde_json::Value {
    let ext = instance
        .plugin_handle()
        .get_extension::<PluginStateContext>()
        .expect("PluginStateContext extension not found");
    let handle = instance.plugin_handle();
    let mut buffer = Vec::new();
    ext.save(&handle, &mut buffer, context)
        .expect("state-context save");
    serde_json::from_slice(&buffer).expect("state-context payload must be JSON")
}

fn set_live_conditioning(instance: &mut PluginInstance<TestHost>) {
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics and no `&mut` to the same state is alive.
    let shared = unsafe { &*test_util::extract_shared(instance) };
    shared
        .ui_to_rt
        .param_gate_profile
        .store(1, Ordering::Relaxed);
    shared
        .ui_to_rt
        .param_gate_active
        .store(1, Ordering::Relaxed);
    shared.ui_to_rt.param_dc_blocker.store(0, Ordering::Relaxed);
    shared.ui_to_rt.param_output_limit.store(
        output_limit_to_u8(OutputLimitPolicy::Clamp),
        Ordering::Relaxed,
    );
    shared.ui_to_rt.param_cab_bypass.store(1, Ordering::Relaxed);
}

#[test]
fn repro_r2_state_context_project_save_keeps_gate_profile() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    set_live_conditioning(&mut instance);
    let json = save_via_state_context(&mut instance, StateContextType::ForProject);
    assert_eq!(
        json["gate_profile"], true,
        "ForProject save must persist the live gate profile"
    );
}

#[test]
fn repro_r2_state_context_preset_save_keeps_gate_profile() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    set_live_conditioning(&mut instance);
    let json = save_via_state_context(&mut instance, StateContextType::ForPreset);
    assert_eq!(
        json["gate_profile"], true,
        "ForPreset save must persist the live gate profile"
    );
}

#[test]
fn repro_r2_state_context_save_keeps_dc_gate_active_and_output_limit() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    set_live_conditioning(&mut instance);
    let json = save_via_state_context(&mut instance, StateContextType::ForProject);
    assert_eq!(
        json["dc_blocker"], false,
        "live DC blocker Off must persist"
    );
    assert_eq!(
        json["gate_active"], true,
        "live Gate Active On must persist"
    );
    assert_eq!(
        json["output_limit"],
        serde_json::to_value(OutputLimitPolicy::Clamp).unwrap(),
        "live output limit must persist"
    );
}

#[test]
fn repro_r2_state_context_save_keeps_cab_bypass() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    set_live_conditioning(&mut instance);
    let json = save_via_state_context(&mut instance, StateContextType::ForProject);
    assert_eq!(json["cab_bypass"], true, "live cabinet bypass must persist");
}

#[test]
fn repro_r3_restore_conditioning_is_not_published_before_ack() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");

    let shared_ptr = test_util::extract_shared(&mut instance);
    let mt_ptr = main_thread_ptr(&mut instance);
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics.
    let shared = unsafe { &*shared_ptr };
    // Test builds default Gate Active to On; start from the Off state the restore changes.
    shared
        .ui_to_rt
        .param_gate_active
        .store(0, Ordering::Relaxed);

    {
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow and the main thread is accessed through `&self`.
        let mt = unsafe { &*mt_ptr };
        for _ in 0..256 {
            mt.cmd_producer
                .borrow_mut()
                .push_command(crate::clap::plugin::ClapParamPayload::LoadCabIr { pair: None })
                .expect("expected the first 256 pushes to succeed");
        }
    }

    let mut params = ProcessingParams::default();
    params.input_gain_db = 5.0;
    let conditioning = ConditioningState {
        dc_blocker: false,
        gate_active: true,
        output_limit: OutputLimitPolicy::Clamp,
        gate_profile: true,
    };
    let bytes = serialize_envelope_v3_with_cab(
        &params,
        IrLevelPolicy::LoudnessNormalized,
        CalibrationConfig::new_project_default(),
        GateMode::Musical,
        false,
        None,
        conditioning,
    )
    .expect("serialize envelope");
    let state_ext = test_util::get_state_ext(&mut instance);
    let handle = instance.plugin_handle();
    state_ext
        .load(&handle, &mut bytes.as_slice())
        .expect("state.load must succeed");

    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow and the main thread is accessed through `&self`.
    let mt = unsafe { &*mt_ptr };
    assert!(
        mt.pending_restore.borrow().is_some(),
        "precondition: restore must be staged while the ring is saturated"
    );
    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        0,
        "gate profile must NOT be published while the restore is staged"
    );
    assert_eq!(
        shared.ui_to_rt.param_gate_active.load(Ordering::Relaxed),
        0,
        "gate active must NOT be published while the restore is staged"
    );

    for _ in 0..128 {
        process_silent_block(&mut started);
    }
    mt.housekeeping();
    process_silent_block(&mut started);
    process_silent_block(&mut started);
    mt.housekeeping();

    assert!(
        mt.pending_restore.borrow().is_none(),
        "pending restore must be consumed after ack"
    );
    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        1,
        "gate profile must be published after ack"
    );
}

fn flush_one_param(instance: &mut PluginInstance<TestHost>, id: u32, value: f64) {
    // SAFETY: the processor pointer comes from the live plugin instance owned by this test; the processor is not started and is driven exclusively here.
    let processor = unsafe { &mut *audio_processor_ptr(instance) };
    let mut in_buffer = EventBuffer::new();
    in_buffer.push(&ParamValueEvent::new(
        0u32,
        ClapId::new(id),
        Pckn::match_all(),
        value,
    ));
    let input_events = InputEvents::from_buffer(&in_buffer);
    let mut out_buffer = EventBuffer::new();
    let mut output_events = OutputEvents::from_buffer(&mut out_buffer);
    processor.flush(&input_events, &mut output_events);
}

#[test]
fn repro_r4_audio_flush_applies_gate_profile() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let _stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    flush_one_param(&mut instance, PARAM_GATE_PROFILE, 1.0);
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };
    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        1,
        "host flush of gate profile must be accepted"
    );
}

#[test]
fn repro_r4_audio_flush_applies_gate_active() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let _stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };
    shared
        .ui_to_rt
        .param_gate_active
        .store(0, Ordering::Relaxed);
    flush_one_param(&mut instance, PARAM_GATE_ACTIVE, 1.0);
    assert_eq!(
        shared.ui_to_rt.param_gate_active.load(Ordering::Relaxed),
        1,
        "host flush of gate active must be accepted"
    );
}

#[test]
fn repro_r4_audio_flush_applies_dc_blocker() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let _stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };
    shared.ui_to_rt.param_dc_blocker.store(1, Ordering::Relaxed);
    flush_one_param(&mut instance, PARAM_DC_BLOCKER, 0.0);
    assert_eq!(
        shared.ui_to_rt.param_dc_blocker.load(Ordering::Relaxed),
        0,
        "host flush of DC blocker must be accepted"
    );
}

#[test]
fn repro_r4_audio_flush_applies_output_limit() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let _stopped = instance
        .activate(|_, _| (), audio_config(BLOCK_FRAMES as u32))
        .expect("activate");
    flush_one_param(&mut instance, PARAM_OUTPUT_LIMIT, 1.0);
    // SAFETY: the shared pointer comes from the live plugin instance owned by this test; access goes through atomics.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };
    assert_eq!(
        shared.ui_to_rt.param_output_limit.load(Ordering::Relaxed),
        output_limit_to_u8(OutputLimitPolicy::Clamp),
        "host flush of output limit must be accepted"
    );
}

const FS: u32 = 48_000;
const STEADY_N: usize = 48_000;
const RAMP_SAMPLES: usize = 480;

fn gate_scratch() -> [Box<[f32]>; 4] {
    std::array::from_fn(|_| vec![1.0f32; MAX_RESAMP_BUF].into_boxed_slice())
}

fn between_thresholds_sine(n: usize) -> Vec<f32> {
    // ~ -75 dBFS: open under the -80 dB profile, closed under the -70 dB user gate.
    (0..n)
        .map(|i| {
            1.8e-4 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / f64::from(FS)).sin() as f32
        })
        .collect()
}

fn gains_for(stage: &mut GateStage, x: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(x.len());
    for chunk in x.chunks(64) {
        let n = chunk.len();
        stage.process_trigger(chunk, chunk, n, true);
        let mut l = vec![1.0f32; n];
        let mut r = vec![1.0f32; n];
        stage.apply_gain(&mut l, &mut r, n, true);
        out.extend_from_slice(&l);
    }
    out
}

#[test]
fn repro_r5_reset_discards_stale_profile_blend() {
    let x = between_thresholds_sine(STEADY_N);
    let half = STEADY_N / 2;

    let mut stage = GateStage::new(FS, gate_scratch());
    stage.set_threshold(-70.0, true);
    stage.set_gate_profile(true);
    let _ = gains_for(&mut stage, &x[..half]);
    stage.reset();
    stage.set_gate_profile(false);
    let after_reset = gains_for(&mut stage, &x[half..]);

    let mut fresh = GateStage::new(FS, gate_scratch());
    fresh.set_threshold(-70.0, true);
    let reference = gains_for(&mut fresh, &x[half..]);

    let window = 2 * RAMP_SAMPLES;
    let max_diff = after_reset[..window]
        .iter()
        .zip(&reference[..window])
        .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
    assert!(
        max_diff < 1e-6,
        "after reset with profile Off, gain must match a freshly initialised gate; max |diff| = {max_diff}"
    );
}

fn round_trip_text(instance: &mut PluginInstance<TestHost>, id: u32, value: f64) -> Option<f64> {
    let params_ext = instance
        .plugin_handle()
        .get_extension::<PluginParams>()
        .expect("PluginParams extension not found");
    let handle = instance.plugin_handle();
    let mut buf = [0u8; 64];
    let text = params_ext
        .value_to_text(&handle, ClapId::new(id), value, &mut buf)
        .expect("value_to_text");
    let text = std::str::from_utf8(text)
        .expect("utf8")
        .trim_end_matches('\0')
        .to_owned();
    let c_text = CString::new(text).expect("no interior NUL");
    params_ext.text_to_value(&handle, ClapId::new(id), c_text.as_c_str())
}

#[test]
fn repro_r7_gate_profile_on_text_round_trips() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    assert_eq!(
        round_trip_text(&mut instance, PARAM_GATE_PROFILE, 1.0),
        Some(1.0),
        "text emitted for On must parse back to On"
    );
}

#[test]
fn control_gate_profile_rejects_foreign_parameter_text() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let params_ext = instance
        .plugin_handle()
        .get_extension::<PluginParams>()
        .expect("PluginParams extension not found");
    let handle = instance.plugin_handle();
    let dc_text = CString::new("On (5 Hz)").expect("no interior NUL");
    assert_eq!(
        params_ext.text_to_value(&handle, ClapId::new(PARAM_GATE_PROFILE), dc_text.as_c_str()),
        None,
        "DC Blocker text must not be accepted by the gate profile"
    );
}

#[test]
fn control_gate_profile_off_text_round_trips() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    assert_eq!(
        round_trip_text(&mut instance, PARAM_GATE_PROFILE, 0.0),
        Some(0.0),
        "text emitted for Off must parse back to Off"
    );
}

#[test]
fn control_dc_blocker_on_text_round_trips() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    assert_eq!(
        round_trip_text(&mut instance, PARAM_DC_BLOCKER, 1.0),
        Some(1.0),
        "control: DC blocker On text must parse back"
    );
}
