// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Freshness gate for the committed NAM-Plug fixtures.
//!
//! Drives the engine's shared `testing::freshness` checker against this
//! repository's `tests/fixtures/.manifest.sha256`, so a committed asset that
//! drifts, disappears, or is left unregistered fails the build legibly instead
//! of silently invalidating downstream parity evidence.

#[path = "common/temp_dir.rs"]
mod temp_dir;

use neural_amp_modeler_rs::testing::freshness::{FreshnessMode, FreshnessReason, check_freshness};
use std::path::PathBuf;
use temp_dir::UniqueTempDir;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn temp_root(tag: &str) -> UniqueTempDir {
    let root = UniqueTempDir::new(&format!("nam-plug-fixture-freshness-{tag}"))
        .expect("create unique temp root");
    std::fs::create_dir_all(root.path().join("tests/fixtures/models"))
        .expect("create temp fixture tree");
    root
}

#[test]
fn committed_fixtures_are_fresh() {
    let outcome = check_freshness(manifest_dir(), FreshnessMode::HardFail)
        .expect("the committed .manifest.sha256 must be present and parseable");
    assert!(
        outcome.is_ok(),
        "committed fixtures drifted from .manifest.sha256: reason={}, missing={:?}, stale={:?}, orphans={:?}, generator_drift={:?}",
        outcome.reason,
        outcome.missing,
        outcome.stale,
        outcome.orphans,
        outcome.generator_drift,
    );
}

#[test]
fn absent_fixtures_fail_closed() {
    // Isolated root carrying the manifest but none of the assets it attests:
    // the gate must report MISSING and refuse to pass.
    let root = temp_root("fail-closed");
    std::fs::copy(
        manifest_dir().join("tests/fixtures/.manifest.sha256"),
        root.path().join("tests/fixtures/.manifest.sha256"),
    )
    .expect("copy manifest into temp root");

    let outcome = check_freshness(root.path(), FreshnessMode::HardFail)
        .expect("manifest parses in temp root");
    assert!(!outcome.is_ok());
    assert_eq!(outcome.reason, FreshnessReason::MissingFixtures);
    assert!(!outcome.missing.is_empty());
}
