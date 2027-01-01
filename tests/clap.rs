// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! CLAP Plugin Integration Test Harness Entrypoint (`NAM-Plug`).
//!
//! This module serves as the primary entrypoint for `NAM-Plug` integration tests.
//! When `heap-audit` is disabled, this harness registers the local
//! `CountingAllocator` as the global allocator. When `heap-audit` is enabled,
//! the engine provides the active global allocator for zero-allocation audio
//! thread verification during `process()` execution.
//!
//! # Submodules
//! - [`artifact_validator`]: Dynamic `.so` binary discovery and SHA256 hashing.
//! - [`clap_cabsim_ir`]: CabSim impulse response convolution and partition size validation.
//! - [`clap_cross_machine`]: Cross-platform float determinism and sample rate conversion.
//! - [`clap_lifecycle_test`]: Plugin activation, audio config renegotiation, and lifecycle FSM.
//! - [`clap_multi_instance`]: Multi-instance concurrency and SPSC queue isolation.
//! - [`clap_multi_instance_isolation`]: Strict memory and state isolation across multiple concurrent plugin instances.
//! - [`clap_parity_multi_sr`]: Multi-sample-rate output parity validation against `NeuralAmpModeler-rs` reference.
//! - [`clap_real_inference_matrix`]: Real model + 1→2 cab ABI matrix across sample rates, block sizes, and V64 limit.
//! - [`clap_state_migration`]: State persistence (`clap.state-context`) and preset restoring.
//! - [`tail_semantics`]: CLAP tail extension (`clap_plugin_tail`) and silence flushing.

mod common;

#[cfg(not(feature = "heap-audit"))]
use common::alloc_audit::CountingAllocator;

#[cfg(not(feature = "heap-audit"))]
#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[path = "clap/artifact_validator.rs"]
mod artifact_validator;
#[path = "clap/clap_cabsim_ir.rs"]
mod clap_cabsim_ir;
#[path = "clap/clap_cross_machine.rs"]
mod clap_cross_machine;
#[path = "clap/clap_lifecycle_test.rs"]
mod clap_lifecycle_test;
#[path = "clap/clap_multi_instance.rs"]
mod clap_multi_instance;
#[path = "clap/clap_multi_instance_isolation.rs"]
mod clap_multi_instance_isolation;
#[path = "clap/clap_parity_multi_sr.rs"]
mod clap_parity_multi_sr;
#[path = "clap/clap_real_inference_matrix.rs"]
mod clap_real_inference_matrix;
#[path = "clap/clap_state_migration.rs"]
mod clap_state_migration;
#[path = "clap/tail_semantics.rs"]
mod tail_semantics;
