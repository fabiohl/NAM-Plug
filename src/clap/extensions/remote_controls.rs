// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Implementation of the `clap_plugin_remote_controls` extension for NAM-Plug.

use crate::clap::extensions::params::{
    PARAM_ACTIVATION, PARAM_ACTIVE_MODEL, PARAM_ADAPTIVE_COMPUTE, PARAM_BYPASS, PARAM_CAB_BYPASS,
    PARAM_CALIBRATE_INPUT, PARAM_DC_BLOCKER, PARAM_GATE_ACTIVE, PARAM_GATE_MODE,
    PARAM_GATE_PROFILE, PARAM_GATE_THRESH, PARAM_INPUT_CALIBRATION_LEVEL, PARAM_INPUT_GAIN,
    PARAM_IR_LEVEL_POLICY, PARAM_OUTPUT_GAIN, PARAM_OUTPUT_LIMIT, PARAM_OUTPUT_MODE,
    PARAM_OVERSAMPLE, PARAM_SLIM_OVERRIDE,
};
use crate::clap::plugin::NamClapMainThread;
use clack_common::utils::ClapId;
use clack_extensions::remote_controls::{
    PluginRemoteControls, PluginRemoteControlsImpl, RemoteControlsPage, RemoteControlsPageWriter,
};

/// Remote-control page count: three thematic pages of up to eight controls.
pub fn get_page_count() -> u32 {
    3
}

/// Fills the remote control page specified by the index.
pub fn fill_remote_controls_page(index: u32, writer: &mut RemoteControlsPageWriter) {
    let page = match index {
        0 => RemoteControlsPage {
            section_name: b"NAM-Plug",
            page_id: ClapId::new(0),
            page_name: b"Gain & Gate",
            param_ids: [
                Some(ClapId::new(PARAM_INPUT_GAIN)),
                Some(ClapId::new(PARAM_OUTPUT_GAIN)),
                Some(ClapId::new(PARAM_GATE_ACTIVE)),
                Some(ClapId::new(PARAM_GATE_THRESH)),
                Some(ClapId::new(PARAM_GATE_MODE)),
                Some(ClapId::new(PARAM_BYPASS)),
                Some(ClapId::new(PARAM_ACTIVE_MODEL)),
                Some(ClapId::new(PARAM_GATE_PROFILE)),
            ],
            is_for_preset: false,
        },
        1 => RemoteControlsPage {
            section_name: b"NAM-Plug",
            page_id: ClapId::new(1),
            page_name: b"Calibration & Cabinet",
            param_ids: [
                Some(ClapId::new(PARAM_CALIBRATE_INPUT)),
                Some(ClapId::new(PARAM_INPUT_CALIBRATION_LEVEL)),
                Some(ClapId::new(PARAM_OUTPUT_MODE)),
                Some(ClapId::new(PARAM_IR_LEVEL_POLICY)),
                Some(ClapId::new(PARAM_CAB_BYPASS)),
                None,
                None,
                None,
            ],
            is_for_preset: false,
        },
        2 => RemoteControlsPage {
            section_name: b"NAM-Plug",
            page_id: ClapId::new(2),
            page_name: b"Quality & Protection",
            param_ids: [
                Some(ClapId::new(PARAM_OVERSAMPLE)),
                Some(ClapId::new(PARAM_ACTIVATION)),
                Some(ClapId::new(PARAM_ADAPTIVE_COMPUTE)),
                Some(ClapId::new(PARAM_SLIM_OVERRIDE)),
                Some(ClapId::new(PARAM_DC_BLOCKER)),
                Some(ClapId::new(PARAM_OUTPUT_LIMIT)),
                None,
                None,
            ],
            is_for_preset: false,
        },
        _ => return,
    };
    writer.set(&page);
}

impl<'a> PluginRemoteControlsImpl for NamClapMainThread<'a> {
    fn count(&self) -> u32 {
        get_page_count()
    }

    fn get(&self, index: u32, writer: &mut RemoteControlsPageWriter) {
        fill_remote_controls_page(index, writer);
    }
}

/// Marker type for extension registration.
pub type NamPluginRemoteControls = PluginRemoteControls;

#[cfg(test)]
mod tests {
    use super::*;
    use clap_sys::ext::remote_controls::clap_remote_controls_page;
    use std::mem::MaybeUninit;

    fn read_page(index: u32) -> (Vec<u8>, Vec<u8>, u32, [Option<u32>; 8]) {
        let mut raw_page = MaybeUninit::<clap_remote_controls_page>::zeroed();
        // SAFETY: `clap_remote_controls_page` is a plain C struct with a valid
        // all-zero value; the writer fills every field before `assume_init_ref`,
        // and the reference never outlives `raw_page`.
        unsafe {
            let mut writer = RemoteControlsPageWriter::from_raw(raw_page.as_mut_ptr());
            fill_remote_controls_page(index, &mut writer);
            let raw_ref = raw_page.assume_init_ref();
            let page = RemoteControlsPage::from_raw(raw_ref).unwrap();
            let mut ids = [None; 8];
            for (slot, id) in ids.iter_mut().zip(page.param_ids.iter()) {
                *slot = id.map(|id| id.get());
            }
            (
                page.section_name.to_vec(),
                page.page_name.to_vec(),
                page.page_id.get(),
                ids,
            )
        }
    }

    #[test]
    fn test_page_count() {
        assert_eq!(get_page_count(), 3);
    }

    #[test]
    fn test_fill_pages() {
        let (section0, name0, id0, ids0) = read_page(0);
        assert_eq!(section0, b"NAM-Plug");
        assert_eq!(name0, b"Gain & Gate");
        assert_eq!(id0, 0);
        assert_eq!(ids0[0], Some(PARAM_INPUT_GAIN));
        assert_eq!(ids0[1], Some(PARAM_OUTPUT_GAIN));
        assert_eq!(ids0[2], Some(PARAM_GATE_ACTIVE));
        assert_eq!(ids0[3], Some(PARAM_GATE_THRESH));
        assert_eq!(ids0[4], Some(PARAM_GATE_MODE));
        assert_eq!(ids0[5], Some(PARAM_BYPASS));
        assert_eq!(ids0[6], Some(PARAM_ACTIVE_MODEL));
        assert_eq!(ids0[7], Some(PARAM_GATE_PROFILE));

        let (section1, name1, id1, ids1) = read_page(1);
        assert_eq!(section1, b"NAM-Plug");
        assert_eq!(name1, b"Calibration & Cabinet");
        assert_eq!(id1, 1);
        assert_eq!(ids1[0], Some(PARAM_CALIBRATE_INPUT));
        assert_eq!(ids1[1], Some(PARAM_INPUT_CALIBRATION_LEVEL));
        assert_eq!(ids1[2], Some(PARAM_OUTPUT_MODE));
        assert_eq!(ids1[3], Some(PARAM_IR_LEVEL_POLICY));
        assert_eq!(ids1[4], Some(PARAM_CAB_BYPASS));
        assert!(ids1[5..8].iter().all(Option::is_none));

        let (section2, name2, id2, ids2) = read_page(2);
        assert_eq!(section2, b"NAM-Plug");
        assert_eq!(name2, b"Quality & Protection");
        assert_eq!(id2, 2);
        assert_eq!(ids2[0], Some(PARAM_OVERSAMPLE));
        assert_eq!(ids2[1], Some(PARAM_ACTIVATION));
        assert_eq!(ids2[2], Some(PARAM_ADAPTIVE_COMPUTE));
        assert_eq!(ids2[3], Some(PARAM_SLIM_OVERRIDE));
        assert_eq!(ids2[4], Some(PARAM_DC_BLOCKER));
        assert_eq!(ids2[5], Some(PARAM_OUTPUT_LIMIT));
        assert!(ids2[6..8].iter().all(Option::is_none));
    }

    #[test]
    fn test_gate_profile_is_exposed_once_in_gain_and_gate_page() {
        let mut occurrences = 0usize;
        for index in 0..get_page_count() {
            let (_, _, _, ids) = read_page(index);
            occurrences += ids
                .iter()
                .filter(|id| **id == Some(PARAM_GATE_PROFILE))
                .count();
        }
        assert_eq!(occurrences, 1);
        let (_, _, _, ids0) = read_page(0);
        assert_eq!(ids0.iter().filter(|id| id.is_some()).count(), 8);
    }
}
