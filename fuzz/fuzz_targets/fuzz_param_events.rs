// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

#![no_main]

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use nam_plug::clap::extensions::params::{
    narrow_param_f64, sanitize_param_value, sanitize_param_value_f64,
};
use nam_plug::testing::fuzz_hooks::decode_pending_restart_os_raw;

#[derive(Arbitrary, Debug)]
struct ParamEvent {
    param_id: u32,
    val_f32: f32,
    val_f64: f64,
}

#[derive(Arbitrary, Debug)]
struct ParamEventInput {
    pending_restart_raw: u32,
    events: Vec<ParamEvent>,
}

fuzz_target!(|input: ParamEventInput| {
    let _ = decode_pending_restart_os_raw(input.pending_restart_raw);

    for ev in input.events.iter().take(64) {
        let s32 = sanitize_param_value(ev.param_id, ev.val_f32);
        assert!(
            s32.is_finite(),
            "sanitize_param_value returned non-finite for id={}: {s32}",
            ev.param_id
        );

        let narrowed = narrow_param_f64(ev.val_f64);
        let s_narrowed = sanitize_param_value(ev.param_id, narrowed);
        assert!(
            s_narrowed.is_finite(),
            "sanitized narrowed value non-finite for id={}: {s_narrowed}",
            ev.param_id
        );

        let s64 = sanitize_param_value_f64(ev.param_id, ev.val_f64);
        assert!(
            s64.is_finite(),
            "sanitize_param_value_f64 returned non-finite for id={}: {s64}",
            ev.param_id
        );
    }
});
