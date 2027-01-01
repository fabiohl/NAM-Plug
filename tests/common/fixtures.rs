// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Local fixture resolution for NAM-Plug integration tests.
//!
//! Models live under `tests/fixtures/models/` (plugin-owned, license-cleared).
//! Do not call `neural_amp_modeler_rs::testing::fixtures::model_path` — that
//! resolves against the crates.io package tree, which ships no `.nam` assets.

use std::path::PathBuf;

/// Resolves a test model under NAM-Plug's own fixture tree.
///
/// Search order:
/// 1. `NAM_FIXTURES_DIR/{name}` when `NAM_FIXTURES_DIR` is explicitly set (no
///    silent fallback to the checkout tree, so certified runs cannot mix assets)
/// 2. `{CARGO_MANIFEST_DIR}/tests/fixtures/models/{name}`
pub fn model_path(name: &str) -> PathBuf {
    if let Ok(dir) = std::env::var("NAM_FIXTURES_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join(name);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name)
}
