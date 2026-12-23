// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Pure decision logic and statistical aggregation for the A/B optimization ceremony.
//!
//! Evaluates plain, PGO and (when applied) BOLT benchmark receipts against
//! promotion invariants and derives the structured receipt and machine verdict.

mod ceremony;
mod decision;
mod metrics;

pub use ceremony::{CeremonyBoltLbr, CeremonyProvenance, derive_bolt_lbr, derive_provenance};
pub use decision::{
    AbOptDecision, TopologyEval, evaluate_ceremony, gains, mean_topology_gains, pmu_gains,
};
pub use metrics::{
    RunMetrics, envelope, extract_metrics_map, fmt, fmt_num, median_cycles, median_num, median_pmu,
    median_topology_num, median_topology_pmu, pct, read_runs, require_full_coverage, run_metrics,
    sum_topology_medians, variant_doc,
};

pub const TOPOLOGIES: [&str; 3] = ["wavenet_a1", "wavenet_a2", "lstm"];
pub const MIN_RUNS: u64 = 3;
pub const PROMOTION_MARGIN_PCT: f64 = 1.0;
pub const BOLT_MAX_TAIL_REGRESSION_PCT: f64 = 10.0;
pub const MARGIN_EPSILON: f64 = 1e-9;
