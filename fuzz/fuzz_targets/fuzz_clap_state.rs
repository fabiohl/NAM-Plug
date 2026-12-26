// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

#![no_main]

use libfuzzer_sys::fuzz_target;
use nam_plug::testing::fuzz_hooks::parse_clap_state_bytes;

fuzz_target!(|data: &[u8]| {
    let _ = parse_clap_state_bytes(data);
});
