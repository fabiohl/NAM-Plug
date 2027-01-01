// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Structured JSONL receipt emitter/verifier for the NAM-Plug long audit suite.
//!
//! `utils/tests-long.sh` appends one machine-readable line per completed phase
//! to `target/logs/long-audit-receipt.jsonl` using the **unified engine receipt
//! schema** ([`neural_amp_modeler_rs::testing::receipt`]), so a single semantic
//! verifier can validate every producer. The suite-level `overall` line is
//! derived in Rust by `summary`, never re-derived from logs by the shell.
//!
//! The phase roster of this suite is `phase1`..`phase6` + terminal `overall`.
//!
//! Subcommands:
//! - `append`:  validate one phase outcome and append its JSONL line. Plug-local
//!   keys `artifact_path` and `artifact_exercised` record provenance and whether
//!   the phase actually loaded the shared object.
//! - `summary`: read the receipt, derive and append the terminal `overall` line.
//! - `validate`: fail-closed semantic verification against the Plug roster
//!   (canonical roster + declared/derived `OVERALL` consistency); `--strict`
//!   additionally rejects any declared gap or failure.
//! - `verify-artifact`: verify that every receipt line declares the installed
//!   CLAP artifact (`match`/`mismatch`/`absent`/`incomplete`).
//! - `artifact-status`: reconcile a receipt's declared hash against the hash
//!   recorded by the build receipt (no file re-hashing).
//! - `validate-clap-validator`: fail-closed verdict over `clap-validator validate
//!   --json` output (zero failures, zero warnings, skips limited to the allowlist).
//!
//! Exit codes: 0 success; 1 I/O or verification error; 2 usage error.
//! `verify-artifact` additionally exits 3 when the receipt declares no artifact
//! (`absent`) and 4 when only some lines declare one (`incomplete`), so the build
//! receipt can record the typed gap without dying in non-strict mode.

#[path = "plug_long_receipt/build_commands.rs"]
mod build_commands;
#[path = "plug_long_receipt/common.rs"]
mod common;
#[path = "plug_long_receipt/compile_provenance/mod.rs"]
mod compile_provenance;
#[path = "plug_long_receipt/phase_commands.rs"]
mod phase_commands;
#[path = "plug_long_receipt/release_commands.rs"]
mod release_commands;

use std::env;
use std::process::exit;

use nam_plug::receipt::LONG_ROSTER;

use crate::build_commands::{
    cmd_build_receipt, cmd_build_status, cmd_ceremony_proof, cmd_engine_check, cmd_pgo_check,
};
use crate::common::DEFAULT_OUT;
use crate::compile_provenance::{
    cmd_build_env_audit, cmd_capture_compile, maybe_run_as_rustc_wrapper,
};
use crate::phase_commands::{
    cmd_append, cmd_artifact_status, cmd_summary, cmd_validate, cmd_validate_clap_validator,
    cmd_verify_artifact,
};
use crate::release_commands::{
    cmd_certify, cmd_flatpak_compat_path, cmd_flatpak_path, cmd_smoke_load, cmd_verify_release,
};

/// Canonical phase roster of the NAM-Plug long audit suite.
pub const PLUG_LONG_ROSTER: [&str; 7] = LONG_ROSTER;

fn main() {
    maybe_run_as_rustc_wrapper();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_help();
        exit(2);
    }
    match args[0].as_str() {
        "append" => cmd_append(&args[1..]),
        "summary" => cmd_summary(&args[1..]),
        "validate" => cmd_validate(&args[1..]),
        "verify-artifact" => cmd_verify_artifact(&args[1..]),
        "artifact-status" => cmd_artifact_status(&args[1..]),
        "validate-clap-validator" => cmd_validate_clap_validator(&args[1..]),
        "build-env-audit" => cmd_build_env_audit(&args[1..]),
        "capture-compile" => cmd_capture_compile(&args[1..]),
        "build-receipt" => cmd_build_receipt(&args[1..]),
        "build-status" => cmd_build_status(&args[1..]),
        "engine-check" => cmd_engine_check(&args[1..]),
        "smoke-load" => cmd_smoke_load(&args[1..]),
        "certify" => cmd_certify(&args[1..]),
        "verify-release" => cmd_verify_release(&args[1..]),
        "flatpak-path" => cmd_flatpak_path(&args[1..]),
        "flatpak-compat-path" => cmd_flatpak_compat_path(&args[1..]),
        "pgo-check" => cmd_pgo_check(&args[1..]),
        "ceremony-proof" => cmd_ceremony_proof(&args[1..]),
        "-h" | "--help" => {
            print_help();
            exit(0);
        }
        other => {
            eprintln!("unknown subcommand: {other}");
            print_help();
            exit(2);
        }
    }
}

fn print_help() {
    println!("NAM-Plug Long-Audit & Build Receipt Tools (unified schema)");
    println!("Usage:");
    println!("  plug_long_receipt append --phase-id <id> --name <name> --status <STATUS>");
    println!("                        --duration-ms <ms> [--tests-executed <n>] [--log <path>]");
    println!("                        [--gaps <a,b,...>] [--out <file>]");
    println!("                        [--artifact-path <path>] [--artifact-sha256 <hex>]");
    println!("                        [--artifact-exercised true|false]");
    println!("  plug_long_receipt summary [--out <file>]");
    println!("  plug_long_receipt validate [--out <file>] [--strict]");
    println!("  plug_long_receipt verify-artifact --out <file> --artifact <path>");
    println!("  plug_long_receipt artifact-status --out <file> --expected-sha256 <hex>");
    println!(
        "  plug_long_receipt validate-clap-validator --path <report.json> --list-tests <list.json> --version-file <ver.txt> --expected-version <ver> --artifact <abs-path>"
    );
    println!("  plug_long_receipt build-env-audit [--project-dir <dir>]");
    println!(
        "  plug_long_receipt capture-compile --target-dir <dir> --out <file> [--project-dir <dir>] [--profile <name>] [--soname <name>] [--bolt-relocs] [--pgo-profile <path>]"
    );
    println!("  plug_long_receipt build-receipt [--out <file>] [--artifact <path>] [options...]");
    println!("  plug_long_receipt build-status --receipt <file> [--run-id <id>]");
    println!("  plug_long_receipt engine-check [--cargo-lock <path>] [--strict]");
    println!("  plug_long_receipt pgo-check --receipt <file> [--log <file>]");
    println!(
        "  plug_long_receipt ceremony-proof --receipt <file> [--git-sha <sha>] [--cargo-lock-sha256 <sha>]"
    );
    println!("  plug_long_receipt smoke-load --artifact <path>");
    println!(
        "  plug_long_receipt verify-release [--release-receipt <path>] [--artifact <path>]   (prints artifact SHA-256)"
    );
    println!(
        "  plug_long_receipt flatpak-path [--release-receipt <path>]   (exit 3 when no bundle)"
    );
    println!(
        "  plug_long_receipt certify [--artifact <path>] [--build-receipt <path>] [--long-receipt <path>] [--out <file>] [--strict] [--run-id <id>]"
    );
    println!();
    println!(
        "Status values: PASSED, FAILED, SKIPPED, INCONCLUSIVE, SKIP_CAPABILITY, NOT_RUN, SIMULATED"
    );
    println!("Canonical roster: {}", PLUG_LONG_ROSTER.join(", "));
    println!("Default output file: {DEFAULT_OUT}");
}
