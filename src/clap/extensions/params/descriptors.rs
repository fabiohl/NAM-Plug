// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::{
    INPUT_GAIN_MAX_DB, INPUT_GAIN_MIN_DB, OUTPUT_GAIN_MAX_DB, OUTPUT_GAIN_MIN_DB, PARAM_ACTIVATION,
    PARAM_ACTIVE_MODEL, PARAM_ADAPTIVE_COMPUTE, PARAM_BYPASS, PARAM_CAB_BYPASS,
    PARAM_CALIBRATE_INPUT, PARAM_COUNT, PARAM_DC_BLOCKER, PARAM_GATE_ACTIVE, PARAM_GATE_MODE,
    PARAM_GATE_PROFILE, PARAM_GATE_THRESH, PARAM_INPUT_CALIBRATION_LEVEL, PARAM_INPUT_GAIN,
    PARAM_IR_LEVEL_POLICY, PARAM_OUTPUT_GAIN, PARAM_OUTPUT_LIMIT, PARAM_OUTPUT_MODE,
    PARAM_OVERSAMPLE, PARAM_SLIM_OVERRIDE,
};
use crate::clap::extensions::calibration::{
    INPUT_CALIBRATION_LEVEL_DEFAULT_DBU, INPUT_CALIBRATION_LEVEL_MAX_DBU,
    INPUT_CALIBRATION_LEVEL_MIN_DBU,
};
use crate::clap::extensions::ir_level_policy::IrLevelPolicy;
use clack_extensions::params::ParamInfoFlags;

pub(super) struct ParamDesc {
    pub(super) id: u32,
    pub(super) flags: u32,
    pub(super) name: &'static [u8],
    pub(super) module: &'static [u8],
    pub(super) min_value: f64,
    pub(super) max_value: f64,
    pub(super) default_value: f64,
}

pub(super) const A: u32 = ParamInfoFlags::IS_AUTOMATABLE.bits();
pub(super) const M: u32 = ParamInfoFlags::IS_MODULATABLE.bits();
pub(super) const S: u32 = ParamInfoFlags::IS_STEPPED.bits();
pub(super) const E: u32 = ParamInfoFlags::IS_ENUM.bits();
pub(super) const B: u32 = ParamInfoFlags::IS_BYPASS.bits();
pub(super) const R: u32 = ParamInfoFlags::IS_READONLY.bits();

pub(super) const PARAMS: [ParamDesc; PARAM_COUNT] = [
    ParamDesc {
        id: PARAM_INPUT_GAIN,
        flags: A | M,
        name: b"Input Gain",
        module: b"",
        min_value: INPUT_GAIN_MIN_DB as f64,
        max_value: INPUT_GAIN_MAX_DB as f64,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_OUTPUT_GAIN,
        flags: A | M,
        name: b"Output Gain",
        module: b"",
        min_value: OUTPUT_GAIN_MIN_DB as f64,
        max_value: OUTPUT_GAIN_MAX_DB as f64,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_GATE_THRESH,
        flags: A | M,
        name: b"Gate Threshold",
        module: b"",
        min_value: -90.0,
        max_value: 0.0,
        default_value: -70.0,
    },
    ParamDesc {
        id: PARAM_BYPASS,
        flags: A | S | B,
        name: b"Bypass",
        module: b"",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_ACTIVE_MODEL,
        flags: R,
        name: b"Active Model",
        module: b"",
        min_value: 0.0,
        max_value: 1000.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_ADAPTIVE_COMPUTE,
        flags: A | S | E,
        name: b"Adaptive Compute",
        module: b"",
        min_value: 0.0,
        max_value: 2.0,
        default_value: 1.0,
    },
    ParamDesc {
        id: PARAM_SLIM_OVERRIDE,
        flags: A | S | E,
        name: b"Slim Override",
        module: b"",
        min_value: 0.0,
        max_value: 2.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_OVERSAMPLE,
        flags: A | S | E,
        name: b"Oversampling",
        module: b"",
        min_value: 0.0,
        max_value: 2.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_ACTIVATION,
        flags: A | S | E,
        name: b"Activation Precision",
        module: b"",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 1.0,
    },
    ParamDesc {
        id: PARAM_CALIBRATE_INPUT,
        flags: A | S,
        name: b"Calibrate Input",
        module: b"Calibration",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_INPUT_CALIBRATION_LEVEL,
        flags: A,
        name: b"Input Cal Level",
        module: b"Calibration",
        min_value: INPUT_CALIBRATION_LEVEL_MIN_DBU as f64,
        max_value: INPUT_CALIBRATION_LEVEL_MAX_DBU as f64,
        default_value: INPUT_CALIBRATION_LEVEL_DEFAULT_DBU as f64,
    },
    ParamDesc {
        id: PARAM_OUTPUT_MODE,
        flags: A | S | E,
        name: b"Output Mode",
        module: b"Calibration",
        min_value: 0.0,
        max_value: 2.0,
        default_value: 1.0,
    },
    ParamDesc {
        id: PARAM_GATE_MODE,
        flags: A | S | E,
        name: b"Gate Mode",
        module: b"",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 1.0,
    },
    ParamDesc {
        id: PARAM_CAB_BYPASS,
        flags: A | S,
        name: b"Cabinet Bypass",
        module: b"Cabinet",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_IR_LEVEL_POLICY,
        flags: A | S | E,
        name: b"IR Level Policy",
        module: b"Cabinet",
        min_value: 0.0,
        max_value: 4.0,
        default_value: IrLevelPolicy::LoudnessNormalized.to_u8() as f64,
    },
    ParamDesc {
        id: PARAM_DC_BLOCKER,
        flags: A | S,
        name: b"DC Blocker",
        module: b"Protection",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 1.0,
    },
    ParamDesc {
        id: PARAM_GATE_ACTIVE,
        flags: A | S,
        name: b"Gate Active",
        module: b"",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_OUTPUT_LIMIT,
        flags: A | S | E,
        name: b"Output Limit",
        module: b"Protection",
        min_value: 0.0,
        max_value: 2.0,
        default_value: 0.0,
    },
    ParamDesc {
        id: PARAM_GATE_PROFILE,
        flags: A | S,
        name: b"Gate Profile -80 dB",
        module: b"",
        min_value: 0.0,
        max_value: 1.0,
        default_value: 0.0,
    },
];
