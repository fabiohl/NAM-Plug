// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Gate-profile conditioning persistence and transactional restore (sprint C1).
//!
//! Covers `state-context` save/load round trips, the migration of v0 and v3 payloads,
//! audio-thread application of a restore in the block it lands, latest-wins replacement
//! while the ring is saturated, and ack-ordered publication that never overwrites a
//! GUI/host change made after the audio thread applied the package.

use crate::clap::extensions::calibration::CalibrationConfig;
use crate::clap::extensions::gate_mode::GateMode;
use crate::clap::extensions::ir_level_policy::IrLevelPolicy;
use crate::clap::extensions::state::{
    ConditioningState, StateEnvelope, conditioning_snapshot, serialize_envelope_v3_with_cab,
};
use crate::clap::extensions::state_transaction::commit::store_conditioning_atomics;
use crate::clap::plugin::{ClapParamPayload, NamClapShared};
use crate::clap::processor::tests::processor_gate_profile_c0_test::{
    audio_processor_ptr, main_thread_ptr, process_block_with_events,
};
use crate::clap::test_util::{self, TestHost};
use clack_extensions::state_context::{PluginStateContext, StateContextType};
use clack_host::prelude::*;
use neural_amp_modeler_rs::common::params::ProcessingParams;
use neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy;
use std::sync::atomic::Ordering;

const BLOCK_FRAMES: u32 = 256;

fn audio_config() -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate: 48_000.0,
        min_frames_count: BLOCK_FRAMES,
        max_frames_count: BLOCK_FRAMES,
    }
}

fn shared_ref(instance: &mut PluginInstance<TestHost>) -> &'static NamClapShared {
    // SAFETY: the pointer refers to the shared state of the live plugin instance owned by the calling test; access goes through atomics and the instance outlives every use in these tests.
    unsafe { &*test_util::extract_shared(instance) }
}

fn live_conditioning() -> ConditioningState {
    ConditioningState {
        dc_blocker: false,
        gate_active: true,
        output_limit: OutputLimitPolicy::Clamp,
        gate_profile: true,
    }
}

fn opposite_conditioning() -> ConditioningState {
    ConditioningState {
        dc_blocker: true,
        gate_active: false,
        output_limit: OutputLimitPolicy::Off,
        gate_profile: false,
    }
}

fn set_conditioning(shared: &NamClapShared, conditioning: ConditioningState) {
    store_conditioning_atomics(&shared.ui_to_rt, conditioning);
}

fn envelope_bytes(conditioning: ConditioningState) -> Vec<u8> {
    serialize_envelope_v3_with_cab(
        &ProcessingParams::default(),
        IrLevelPolicy::LoudnessNormalized,
        CalibrationConfig::new_project_default(),
        GateMode::Musical,
        false,
        None,
        conditioning,
    )
    .expect("serialize envelope")
}

fn load_full(instance: &mut PluginInstance<TestHost>, bytes: &[u8]) {
    let state_ext = test_util::get_state_ext(instance);
    let handle = instance.plugin_handle();
    state_ext
        .load(&handle, &mut &bytes[..])
        .expect("state.load must succeed");
}

fn save_context(instance: &mut PluginInstance<TestHost>, context: StateContextType) -> Vec<u8> {
    let ext = instance
        .plugin_handle()
        .get_extension::<PluginStateContext>()
        .expect("PluginStateContext extension not found");
    let handle = instance.plugin_handle();
    let mut buffer = Vec::new();
    ext.save(&handle, &mut buffer, context)
        .expect("state-context save");
    buffer
}

fn load_context(instance: &mut PluginInstance<TestHost>, bytes: &[u8], context: StateContextType) {
    let ext = instance
        .plugin_handle()
        .get_extension::<PluginStateContext>()
        .expect("PluginStateContext extension not found");
    let handle = instance.plugin_handle();
    ext.load(&handle, &mut &bytes[..], context)
        .expect("state-context load");
}

fn saturate_command_ring(instance: &mut PluginInstance<TestHost>) {
    let mt_ptr = main_thread_ptr(instance);
    // SAFETY: the main-thread pointer comes from the live plugin instance owned by the calling test; the main thread is accessed through `&self` with interior mutability.
    let mt = unsafe { &*mt_ptr };
    for _ in 0..256 {
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr { pair: None })
            .expect("expected the first 256 pushes to succeed");
    }
}

fn housekeeping(instance: &mut PluginInstance<TestHost>) {
    let mt_ptr = main_thread_ptr(instance);
    // SAFETY: the main-thread pointer comes from the live plugin instance owned by the calling test; the main thread is accessed through `&self` with interior mutability.
    unsafe { &*mt_ptr }.housekeeping();
}

fn processor_conditioning(instance: &mut PluginInstance<TestHost>) -> (bool, bool, bool) {
    // SAFETY: the processor pointer comes from the active wrapper of the live plugin instance; the processor is driven only from this test thread and no other borrow is alive.
    let processor = unsafe { &*audio_processor_ptr(instance) };
    (
        processor.gate_profile_enabled,
        processor.gate_active_enabled,
        processor.dc_blocker_enabled,
    )
}

#[test]
fn c1_state_context_project_round_trip_restores_conditioning() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared = shared_ref(&mut instance);
    set_conditioning(shared, live_conditioning());
    let bytes = save_context(&mut instance, StateContextType::ForProject);

    set_conditioning(shared, opposite_conditioning());
    load_context(&mut instance, &bytes, StateContextType::ForProject);

    assert_eq!(conditioning_snapshot(shared), live_conditioning());
}

#[test]
fn c1_state_context_preset_round_trip_restores_conditioning() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared = shared_ref(&mut instance);
    set_conditioning(shared, live_conditioning());
    let bytes = save_context(&mut instance, StateContextType::ForPreset);

    set_conditioning(shared, opposite_conditioning());
    load_context(&mut instance, &bytes, StateContextType::ForPreset);

    assert_eq!(conditioning_snapshot(shared), live_conditioning());
}

#[test]
fn c1_state_context_project_round_trip_keeps_profile_off_in_silence() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared = shared_ref(&mut instance);
    shared
        .ui_to_rt
        .param_gate_mode
        .store(GateMode::Silence.to_u32(), Ordering::Relaxed);
    set_conditioning(
        shared,
        ConditioningState {
            gate_profile: false,
            ..live_conditioning()
        },
    );
    let bytes = save_context(&mut instance, StateContextType::ForProject);
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON payload");
    assert_eq!(
        json["gate_profile"], false,
        "profile Off must be saved as Off"
    );

    set_conditioning(shared, live_conditioning());
    load_context(&mut instance, &bytes, StateContextType::ForProject);

    assert_eq!(
        conditioning_snapshot(shared),
        ConditioningState {
            gate_profile: false,
            ..live_conditioning()
        },
        "profile Off must survive the round trip without changing other flags"
    );
    assert_eq!(
        shared.ui_to_rt.param_gate_mode.load(Ordering::Relaxed),
        GateMode::Silence.to_u32(),
    );
}

#[test]
fn c1_state_full_round_trip_keeps_profile_selected_in_silence() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared = shared_ref(&mut instance);
    shared
        .ui_to_rt
        .param_gate_mode
        .store(GateMode::Silence.to_u32(), Ordering::Relaxed);
    set_conditioning(shared, live_conditioning());

    let state_ext = test_util::get_state_ext(&mut instance);
    let handle = instance.plugin_handle();
    let mut bytes = Vec::new();
    state_ext
        .save(&handle, &mut bytes)
        .expect("state.save must succeed");
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON payload");
    assert_eq!(json["gate_profile"], true, "selected profile must be saved");
    assert_eq!(json["gate_active"], true, "base Gate Active must be saved");
    assert_eq!(json["dc_blocker"], false, "base DC blocker must be saved");

    set_conditioning(shared, opposite_conditioning());
    load_full(&mut instance, &bytes);

    assert_eq!(conditioning_snapshot(shared), live_conditioning());
    assert_eq!(
        shared.ui_to_rt.param_gate_mode.load(Ordering::Relaxed),
        GateMode::Silence.to_u32(),
        "gate mode restored with the profile must stay Silence"
    );
}

#[test]
fn c1_v3_payload_without_gate_profile_loads_profile_off() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared = shared_ref(&mut instance);
    let envelope = StateEnvelope {
        version: 3,
        params: ProcessingParams::default(),
        ir_level_policy: IrLevelPolicy::LoudnessNormalized,
        calibration: None,
        gate_mode: Some(GateMode::Musical),
        cab_bypass: false,
        cab_kind: None,
        dc_blocker: false,
        gate_active: true,
        output_limit: OutputLimitPolicy::Clamp,
        gate_profile: true,
    };
    let mut value = serde_json::to_value(&envelope).expect("envelope JSON");
    value
        .as_object_mut()
        .expect("object")
        .remove("gate_profile");
    let bytes = serde_json::to_vec(&value).expect("v3 bytes");

    set_conditioning(shared, opposite_conditioning());
    load_full(&mut instance, &bytes);

    assert_eq!(
        conditioning_snapshot(shared),
        ConditioningState {
            dc_blocker: false,
            gate_active: true,
            output_limit: OutputLimitPolicy::Clamp,
            gate_profile: false,
        },
        "v3 payloads have no profile and must load it Off without changing other flags"
    );
}

#[test]
fn c1_v0_legacy_payload_loads_legacy_conditioning() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let shared = shared_ref(&mut instance);
    set_conditioning(shared, live_conditioning());
    let bytes = serde_json::to_vec(&ProcessingParams::default()).expect("v0 bytes");

    load_full(&mut instance, &bytes);

    assert_eq!(
        conditioning_snapshot(shared),
        ConditioningState {
            dc_blocker: false,
            gate_active: true,
            output_limit: OutputLimitPolicy::Off,
            gate_profile: false,
        },
        "v0 payloads keep their documented legacy conditioning"
    );
}

#[test]
fn c1_pre_activate_restore_is_visible_to_the_activated_processor() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let bytes = envelope_bytes(live_conditioning());
    load_full(&mut instance, &bytes);

    let shared = shared_ref(&mut instance);
    assert_eq!(conditioning_snapshot(shared), live_conditioning());

    let _started = instance
        .activate(|_, _| (), audio_config())
        .expect("activate")
        .start_processing()
        .expect("start_processing");
    let (profile, gate_active, dc_blocker) = processor_conditioning(&mut instance);
    assert!(
        profile,
        "activated processor must start with the restored profile"
    );
    assert!(
        gate_active,
        "activated processor must start with the restored Gate Active"
    );
    assert!(
        !dc_blocker,
        "activated processor must start with the restored DC blocker Off"
    );
}

#[test]
fn c1_active_restore_applies_conditioning_in_the_block_it_lands() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let mut started = instance
        .activate(|_, _| (), audio_config())
        .expect("activate")
        .start_processing()
        .expect("start_processing");
    let shared = shared_ref(&mut instance);
    set_conditioning(shared, opposite_conditioning());

    load_full(&mut instance, &envelope_bytes(live_conditioning()));
    process_block_with_events(&mut started, &[]);

    let (profile, gate_active, dc_blocker) = processor_conditioning(&mut instance);
    assert!(
        profile,
        "audio thread must apply the profile in the landing block"
    );
    assert!(
        gate_active,
        "audio thread must apply Gate Active in the landing block"
    );
    assert!(
        !dc_blocker,
        "audio thread must apply the DC blocker in the landing block"
    );
    assert_eq!(conditioning_snapshot(shared), live_conditioning());
}

#[test]
fn c1_active_restore_user_change_after_ack_is_not_overwritten() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let mut started = instance
        .activate(|_, _| (), audio_config())
        .expect("activate")
        .start_processing()
        .expect("start_processing");
    let shared = shared_ref(&mut instance);

    load_full(&mut instance, &envelope_bytes(live_conditioning()));
    process_block_with_events(&mut started, &[]);
    shared
        .ui_to_rt
        .param_gate_profile
        .store(0, Ordering::Relaxed);
    housekeeping(&mut instance);

    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        0,
        "ack publication must not revert a profile change made after the audio thread applied the restore"
    );
    process_block_with_events(&mut started, &[]);
    assert!(
        !processor_conditioning(&mut instance).0,
        "audio thread must follow the newer profile value"
    );
}

#[test]
fn c1_saturated_ring_latest_restore_wins_and_superseded_never_publishes() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let mut started = instance
        .activate(|_, _| (), audio_config())
        .expect("activate")
        .start_processing()
        .expect("start_processing");
    let shared = shared_ref(&mut instance);
    saturate_command_ring(&mut instance);
    set_conditioning(shared, opposite_conditioning());

    let first = ConditioningState {
        gate_profile: true,
        ..opposite_conditioning()
    };
    load_full(&mut instance, &envelope_bytes(first));
    assert_eq!(
        conditioning_snapshot(shared),
        opposite_conditioning(),
        "a staged restore must not publish its conditioning"
    );

    let latest = live_conditioning();
    load_full(&mut instance, &envelope_bytes(latest));

    for _ in 0..128 {
        process_block_with_events(&mut started, &[]);
    }
    housekeeping(&mut instance);
    process_block_with_events(&mut started, &[]);
    process_block_with_events(&mut started, &[]);
    housekeeping(&mut instance);

    assert_eq!(
        conditioning_snapshot(shared),
        latest,
        "latest restore must be the one published"
    );
    assert_eq!(
        processor_conditioning(&mut instance),
        (true, true, false),
        "audio thread must end on the latest restore's conditioning"
    );
    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        u32::from(latest.gate_profile),
    );
}
