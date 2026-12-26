// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

#![no_main]

use libfuzzer_sys::fuzz_target;
use nam_plug::testing::fuzz_hooks::build_cab_nam_slot_from_bytes;

const SAMPLE_RATES: [u32; 4] = [44_100, 48_000, 88_200, 96_000];
const MAX_BLOCK: usize = 64;

// First byte selects (bit 0: is_namb, bit 1: dual_mono, bits 2..=3: host_rate index).
fuzz_target!(|data: &[u8]| {
    let Some((&flags, payload)) = data.split_first() else {
        return;
    };
    let is_namb = (flags & 1) != 0;
    let dual_mono = (flags & 2) != 0;
    let host_rate = SAMPLE_RATES[((flags >> 2) & 3) as usize];

    let _ = build_cab_nam_slot_from_bytes(payload, is_namb, dual_mono, host_rate, MAX_BLOCK);
});
