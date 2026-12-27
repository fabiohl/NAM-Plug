// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::lossy_cstring;

#[test]
fn lossy_cstring_replaces_embedded_nul_and_keeps_suffix() {
    let converted = lossy_cstring("before\0after");
    assert_eq!(
        converted.to_str().expect("sanitized message is UTF-8"),
        "before\u{FFFD}after"
    );
}

#[test]
fn lossy_cstring_preserves_clean_messages() {
    let converted = lossy_cstring("NAM-Plug: clean message");
    assert_eq!(
        converted.to_str().expect("clean message is UTF-8"),
        "NAM-Plug: clean message"
    );
}
