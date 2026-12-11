// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Effective-state truth table for the gate profile controls.
//!
//! The profile only acts in Musical mode; in Silence it stays selected but
//! inoperant. The base Gate Active flag and threshold are never altered here.

use super::MainWindow;
use crate::clap::extensions::gate_mode::GateMode;

const STATUS_EFFECTIVE: &str = "-80 dB: BASE MASKED";
const STATUS_INACTIVE_SILENCE: &str = "-80 dB: INACTIVE IN SILENCE";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GateProfileView {
    pub(super) effective: bool,
    pub(super) status: &'static str,
}

/// Maps the selected profile and gate mode to the state shown by the GUI.
pub(super) const fn gate_profile_view(mode: GateMode, profile_selected: bool) -> GateProfileView {
    match (profile_selected, mode) {
        (false, _) => GateProfileView {
            effective: false,
            status: "",
        },
        (true, GateMode::Musical) => GateProfileView {
            effective: true,
            status: STATUS_EFFECTIVE,
        },
        (true, GateMode::Silence) => GateProfileView {
            effective: false,
            status: STATUS_INACTIVE_SILENCE,
        },
    }
}

/// Pushes the profile view to the window, writing only properties whose value changed.
pub(super) fn sync_gate_profile_view(window: &MainWindow, mode: GateMode, profile_selected: bool) {
    let view = gate_profile_view(mode, profile_selected);
    if window.get_gate_profile_effective() != view.effective {
        window.set_gate_profile_effective(view.effective);
    }
    if window.get_gate_profile_status().as_str() != view.status {
        window.set_gate_profile_status(view.status.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_off_is_never_effective_or_reported() {
        for mode in [GateMode::Silence, GateMode::Musical] {
            let view = gate_profile_view(mode, false);
            assert!(!view.effective);
            assert_eq!(view.status, "");
        }
    }

    #[test]
    fn profile_on_in_musical_is_effective() {
        let view = gate_profile_view(GateMode::Musical, true);
        assert!(view.effective);
        assert_eq!(view.status, STATUS_EFFECTIVE);
    }

    #[test]
    fn profile_on_in_silence_is_selected_but_inoperant() {
        let view = gate_profile_view(GateMode::Silence, true);
        assert!(!view.effective);
        assert_eq!(view.status, STATUS_INACTIVE_SILENCE);
    }

    #[test]
    fn effective_state_matches_core_gate_rule() {
        for mode in [GateMode::Silence, GateMode::Musical] {
            for profile in [false, true] {
                let expected = profile && mode == GateMode::Musical;
                assert_eq!(gate_profile_view(mode, profile).effective, expected);
            }
        }
    }
}
