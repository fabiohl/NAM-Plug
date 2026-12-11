// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Gate profile GUI state: effective-state truth table reaching the Slint window.
//!
//! Kept in its own test binary because the Slint winit backend can be
//! initialised only once per process.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nam_plug::clap::extensions::gate_mode::GateMode;
use nam_plug::clap::gui::{MainWindow, SlintViewModel};
use nam_plug::clap::plugin::GuiSharedState;
use slint::ComponentHandle;

#[test]
fn test_gate_profile_effective_state_follows_mode_and_keeps_base_gate() {
    let shared = GuiSharedState::new_test();
    shared
        .ui_to_rt
        .param_gate_thresh
        .store((-35.0f32).to_bits(), Ordering::Relaxed);
    shared
        .ui_to_rt
        .param_gate_active
        .store(1, Ordering::Relaxed);
    shared
        .ui_to_rt
        .param_gate_profile
        .store(0, Ordering::Relaxed);
    shared.store_gate_mode(GateMode::Musical);

    let window = MainWindow::new().expect("Failed to create MainWindow");
    let mut vm = SlintViewModel::new(window.clone_strong(), Arc::clone(&shared), None, "Floating");

    assert!(!window.get_gate_profile());
    assert!(!window.get_gate_profile_effective());
    assert_eq!(window.get_gate_profile_status(), "");

    window.invoke_toggle_gate_profile();
    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        1
    );
    assert!(window.get_gate_profile_effective());
    assert_eq!(window.get_gate_profile_status(), "-80 dB: BASE MASKED");
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_gate_thresh.load(Ordering::Relaxed)),
        -35.0,
        "profile must not overwrite the base threshold"
    );
    assert_eq!(shared.ui_to_rt.param_gate_active.load(Ordering::Relaxed), 1);

    window.invoke_gate_mode_changed(0);
    assert_eq!(shared.gate_mode(), GateMode::Silence);
    assert!(
        !window.get_gate_profile_effective(),
        "profile is inoperant in Silence"
    );
    assert_eq!(
        window.get_gate_profile_status(),
        "-80 dB: INACTIVE IN SILENCE"
    );
    assert_eq!(
        shared.ui_to_rt.param_gate_profile.load(Ordering::Relaxed),
        1,
        "selection is kept while inoperant"
    );

    vm.tick_telemetry();
    assert!(!window.get_gate_profile_effective());
    assert_eq!(
        window.get_gate_profile_status(),
        "-80 dB: INACTIVE IN SILENCE"
    );

    window.invoke_gate_mode_changed(1);
    assert!(window.get_gate_profile_effective());
    assert_eq!(window.get_gate_profile_status(), "-80 dB: BASE MASKED");

    shared
        .ui_to_rt
        .param_gate_profile
        .store(0, Ordering::Relaxed);
    vm.tick_telemetry();
    assert!(
        !window.get_gate_profile_effective(),
        "host-side profile release must reach the GUI on telemetry tick"
    );
    assert_eq!(window.get_gate_profile_status(), "");
    assert_eq!(
        f32::from_bits(shared.ui_to_rt.param_gate_thresh.load(Ordering::Relaxed)),
        -35.0
    );
}
