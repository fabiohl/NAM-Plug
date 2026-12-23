// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::{MIN_RUNS, TOPOLOGIES};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunMetrics {
    pub p99: f64,
    pub max: f64,
    pub samples: u64,
}

pub fn run_metrics(r: &Value) -> Option<RunMetrics> {
    let cycles = r.get("cycles")?;
    let p99 = cycles.get("p99")?.as_f64()?;
    let max = cycles.get("max")?.as_f64()?;
    let mean = cycles.get("mean")?.as_f64()?;
    if !p99.is_finite() || !max.is_finite() || !mean.is_finite() {
        return None;
    }
    if p99 <= 0.0 || max <= 0.0 || max < p99 {
        return None;
    }
    let samples = r.get("frames_processed")?.as_u64()?;
    if samples == 0 {
        return None;
    }
    Some(RunMetrics { p99, max, samples })
}

pub fn extract_metrics_map(
    runs: &[Value],
    name: &str,
) -> Result<BTreeMap<(String, u64), RunMetrics>, String> {
    let mut map = BTreeMap::new();
    for r in runs {
        let topo = r
            .get("topology")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| format!("{name} run event is missing a topology"))?;
        let run_idx = r
            .get("run")
            .and_then(Value::as_u64)
            .filter(|run| *run >= 1)
            .ok_or_else(|| format!("{name} run event for topology '{topo}' is missing run"))?;
        let metrics = run_metrics(r).ok_or_else(|| {
            format!(
                "{name} run {run_idx} of topology '{topo}' has non-finite, non-positive or missing cycles/metrics"
            )
        })?;
        if map.insert((topo.to_string(), run_idx), metrics).is_some() {
            return Err(format!(
                "{name} receipt repeats topology '{topo}' run {run_idx}"
            ));
        }
    }
    Ok(map)
}

pub fn require_full_coverage(
    map: &BTreeMap<(String, u64), RunMetrics>,
    name: &str,
    runs: u64,
) -> Result<(), String> {
    if runs < MIN_RUNS {
        return Err(format!(
            "--runs must be at least {MIN_RUNS} (got {runs}); tail comparison below that is not certifiable"
        ));
    }
    for topo in TOPOLOGIES {
        for run_idx in 1..=runs {
            if !map.contains_key(&(topo.to_string(), run_idx)) {
                return Err(format!(
                    "{name} receipt is missing topology '{topo}' run {run_idx} (INCONCLUSIVE/GAP)"
                ));
            }
        }
    }
    let expected = TOPOLOGIES.len() * runs as usize;
    if map.len() != expected {
        return Err(format!(
            "{name} receipt has {} topology/run pairs, expected exactly {expected}",
            map.len()
        ));
    }
    Ok(())
}

pub fn envelope(runs: &[Value], name: &str, expected: u64) -> Result<(f64, f64, f64), String> {
    let actual = runs.len() as u64;
    if actual < expected {
        return Err(format!(
            "{name} receipt has {actual} run events, expected at least {expected}"
        ));
    }
    let get = |field: &str| {
        median_num(runs, field).ok_or_else(|| format!("{name} receipt is missing cycles.{field}"))
    };
    Ok((get("p99")?, get("max")?, get("mean")?))
}

pub fn median_num(runs: &[Value], field: &str) -> Option<f64> {
    if runs.is_empty() {
        return None;
    }
    let mut values: Vec<f64> = runs
        .iter()
        .filter_map(|run| run.get("cycles")?.get(field)?.as_f64())
        .collect();
    if values.len() != runs.len() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values.get(values.len() / 2).copied()
}

pub fn median_topology_num(runs: &[Value], topology: &str, field: &str) -> Option<f64> {
    let mut values: Vec<f64> = runs
        .iter()
        .filter(|r| r.get("topology").and_then(Value::as_str) == Some(topology))
        .filter_map(|run| run.get("cycles")?.get(field)?.as_f64())
        .collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values.get(values.len() / 2).copied()
}

pub fn median_cycles(runs: &[Value], field: &str) -> Option<u64> {
    median_num(runs, field).map(|value| value.round() as u64)
}

pub fn median_pmu(runs: &[Value], key: &str) -> Option<u64> {
    if runs.is_empty() {
        return None;
    }
    let has_pmu_schema = runs
        .iter()
        .all(|run| run.get("pmu").is_some() && run.get("pmu_availability").is_some());
    let mut values: Vec<u64> = if has_pmu_schema {
        let available = runs.iter().all(|run| {
            run.get("pmu_availability")
                .and_then(|a| a.get(key))
                .and_then(Value::as_str)
                == Some("ok")
        });
        if !available {
            return None;
        }
        runs.iter()
            .filter_map(|run| run.get("pmu")?.get(key)?.as_u64())
            .collect()
    } else {
        runs.iter()
            .filter_map(|run| run.get("pmc")?.get(key)?.as_u64())
            .collect()
    };
    if values.len() != runs.len() {
        return None;
    }
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

pub fn median_topology_pmu(runs: &[Value], topology: &str, key: &str) -> Option<u64> {
    let topo_runs: Vec<Value> = runs
        .iter()
        .filter(|r| r.get("topology").and_then(Value::as_str) == Some(topology))
        .cloned()
        .collect();
    median_pmu(&topo_runs, key)
}

pub fn sum_topology_medians(runs: &[Value], field: &str) -> Option<f64> {
    let mut sum = 0.0;
    for topo in TOPOLOGIES {
        sum += median_topology_num(runs, topo, field)?;
    }
    Some(sum)
}

pub fn pct(new: Option<f64>, old: Option<f64>) -> Option<f64> {
    let (new, old) = (new?, old?);
    if old == 0.0 {
        return None;
    }
    Some((new - old) / old * 100.0)
}

pub fn variant_doc(runs: &[Value]) -> Value {
    let p99 = sum_topology_medians(runs, "p99")
        .map(|v| v.round() as u64)
        .or_else(|| median_cycles(runs, "p99"));
    let max = sum_topology_medians(runs, "max")
        .map(|v| v.round() as u64)
        .or_else(|| median_cycles(runs, "max"));
    let mean = sum_topology_medians(runs, "mean").or_else(|| median_num(runs, "mean"));
    json!({
        "aggregation": "sum_of_topology_medians",
        "deprecated": "aggregated across topologies; see 'topologies' for authoritative metrics",
        "median_p99_cycles": p99,
        "median_max_cycles": max,
        "median_mean_cycles": mean,
    })
}

pub fn fmt(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |v| format!("{v:.2}%"))
}

pub fn fmt_num(value: Option<f64>) -> String {
    value.map_or_else(
        || "n/a".to_string(),
        |v| {
            if v.fract() == 0.0 {
                format!("{v:.0}")
            } else {
                format!("{v:.2}")
            }
        },
    )
}

pub fn read_runs(dir: &Path, variant: &str) -> Result<Vec<Value>, String> {
    let mut path = dir.join(format!("ab-opt-{variant}.json"));
    if !path.exists() && variant.contains('+') {
        let alt_dash = dir.join(format!("ab-opt-{}.json", variant.replace('+', "-")));
        let alt_underscore = dir.join(format!("ab-opt-{}.json", variant.replace('+', "_")));
        if alt_dash.exists() {
            path = alt_dash;
        } else if alt_underscore.exists() {
            path = alt_underscore;
        }
    }
    let content =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut runs = Vec::new();
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
        if value.get("event").and_then(Value::as_str) == Some("run") {
            runs.push(value);
        }
    }
    Ok(runs)
}
