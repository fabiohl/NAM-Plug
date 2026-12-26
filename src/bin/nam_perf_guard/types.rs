// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Frequency of the deterministic AC excitation used by the non-timed probe.
pub(crate) const PROBE_SIGNAL_FREQ_HZ: f64 = 440.0;

/// Peak amplitude of the AC probe excitation (`-12 dBFS`).
pub(crate) const PROBE_SIGNAL_AMPLITUDE: f64 = 0.25;

/// Right-channel scale applied to the left probe signal in stereo
/// configurations. The negative factor keeps `R != L` on every non-zero
/// sample, the same dual-mono pattern used by the plugin/engine tests, so the
/// engine's mono detector cannot collapse both inference chains.
pub(crate) const PROBE_STEREO_RIGHT_SCALE: f64 = -0.7;

/// Maximum deviation from the per-sample AC probe input allowed on no-model
/// (`Passthrough_Overhead_64_samp`) scenarios. The `5 Hz` `DcBlocker` may add
/// a small phase shift at `440 Hz`, so passthrough is not assumed to be
/// bit-identical to the input even though no model is loaded.
// Measured: Passthrough_Overhead_64_samp max_abs_diff=0.000e0, rms_diff=0.000e0
pub(crate) const PASSTHROUGH_PROBE_MAX_DIFF: f64 = 1.0e-5;

/// Minimum deviation from the per-sample AC probe input required to prove a
/// neural model actually processed the probe block.
// Measured: WaveNet_A1_64 max_abs_diff=5.432e-1, WaveNet_A2_64 max_abs_diff=4.960e-1, LSTM_64 max_abs_diff=1.768e-1 (vs passthrough 0.000e0)
pub(crate) const MODEL_PROBE_MIN_DIFF: f64 = 1.0e-2;

/// Minimum left/right probe-output divergence required in stereo scenarios
/// with an active model, proving both inference chains processed distinct
/// audio instead of collapsing into the mono fast path.
// Measured: WaveNet_A1_Stereo_64 max_lr_diff=5.109e-1, CabNAM_64 is the narrowest at max_lr_diff=3.582e-2
pub(crate) const STEREO_PROBE_MIN_DIFF: f64 = 1.0e-3;

/// Minimum deviation between cabinet-wet and cabinet-bypassed probe outputs
/// required to prove a configured cabinet (WAV IR or NAM) actively processed audio.
// Measured: WaveNet_A1_Stereo_CabWAV_64 max_abs_diff=1.405e0, WaveNet_A1_Stereo_CabNAM_64 max_abs_diff=2.834e-1
pub(crate) const CAB_PROBE_MIN_DIFF: f64 = 1.0e-3;

/// Warmup blocks discarded by the certification gate before timing.
pub(crate) const CERTIFY_WARMUP_CYCLES: usize = 400;

/// Timed blocks collected by the certification gate.
pub(crate) const CERTIFY_MEASUREMENT_CYCLES: usize = 1000;

/// Warmup blocks used by the functional `smoke` subcommand. Long enough to
/// settle caches and branch predictors, short enough for a hosted runner.
pub(crate) const SMOKE_WARMUP_CYCLES: usize = 16;

/// Timed blocks used by the functional `smoke` subcommand. `smoke` only proves
/// the runtime paths execute without error; these samples are never used as a
/// latency statistic or a deadline gate.
pub(crate) const SMOKE_MEASUREMENT_CYCLES: usize = 10;

pub(crate) const CONFIG_ID_STEREO: u32 = 1;
pub(crate) const PARAM_INPUT_GAIN: u32 = 0;
pub(crate) const PARAM_BYPASS: u32 = 3;
pub(crate) const PARAM_CAB_BYPASS: u32 = 13;

/// Certification gate fraction of the real-time block deadline budget.
///
/// A scenario is certified only when p99 latency stays below 85% of the block
/// budget — the same threshold the audio callback telemetry uses to count a
/// DSP overload (`processor/dsp/telemetry.rs`) — so the certification gate
/// fails strictly before the runtime would report an overload. This reserves
/// headroom for the scheduling jitter a live host adds on top of the isolated
/// measurement and is strictly stricter than the nominal 100% deadline: an
/// artifact that passes here also passes the raw deadline check.
pub(crate) const DEADLINE_GATE_FRACTION: f64 = 0.85;

/// Requests the plugin issued to the harness host.
///
/// Written from `SharedHandler` callbacks and drained by the harness main thread
/// between audio blocks, so a `request_callback` is serviced by an explicit
/// `on_main_thread` call and a `request_restart` is counted, never silently ignored.
#[derive(Default)]
pub(crate) struct HostRequests {
    callback_pending: AtomicBool,
    callback_requests: AtomicUsize,
    restart_requests: AtomicUsize,
}

impl HostRequests {
    /// Clears and returns the pending main-thread callback request.
    pub(crate) fn take_callback(&self) -> bool {
        self.callback_pending.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn callback_requests(&self) -> usize {
        self.callback_requests.load(Ordering::Acquire)
    }

    pub(crate) fn restart_requests(&self) -> usize {
        self.restart_requests.load(Ordering::Acquire)
    }
}

pub(crate) struct PerfHostShared {
    pub(crate) requests: Arc<HostRequests>,
}

impl clack_host::prelude::SharedHandler<'_> for PerfHostShared {
    fn request_restart(&self) {
        self.requests
            .restart_requests
            .fetch_add(1, Ordering::AcqRel);
    }

    fn request_process(&self) {}

    fn request_callback(&self) {
        self.requests
            .callback_requests
            .fetch_add(1, Ordering::AcqRel);
        self.requests
            .callback_pending
            .store(true, Ordering::Release);
    }
}

pub(crate) struct PerfHost;
impl clack_host::prelude::HostHandlers for PerfHost {
    type Shared<'a> = PerfHostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PerfCertificationReport {
    pub schema_version: String,
    pub timestamp_utc: String,
    /// Runner identifier, when the caller/CI exported `NAM_RUN_ID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub clap_artifact_path: String,
    pub clap_artifact_sha256: String,
    pub overall_status: String,
    /// Whether the measurement series itself was stable (low coefficient of
    /// variation). This is a noise statistic, not an isolation claim.
    pub environment_stable: bool,
    /// Whether the host was less isolated than the certification policy expects
    /// (no `isolcpus`/`nohz_full`, shared IRQ affinity, non-RT scheduling,
    /// non-performance governor, or an unpinned affinity mask).
    ///
    /// A degraded host does not by itself fail the deadline gate: the measured
    /// p99 is still valid evidence for *this* host. It is recorded separately so
    /// the number is never read as if it came from a fully isolated machine.
    #[serde(default)]
    pub environment_degraded: bool,
    /// Typed, machine-readable reasons behind `environment_degraded`.
    #[serde(default)]
    pub environment_degraded_reasons: Vec<String>,
    pub total_scenarios: usize,
    pub scenarios: Vec<ScenarioPerfMetrics>,
    /// Measurement environment that produced the numbers above.
    ///
    /// `serde(default)` keeps pre-1.2 reports (and reference reports produced by
    /// them) readable: an old report simply has no host block.
    #[serde(default)]
    pub host: HostEnvironment,
    /// Relative p50 comparison against a `--reference` report, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_check: Option<ReferenceCheck>,
    /// Build provenance loaded from the artifact's `build-receipt.json` when
    /// present and SHA-matched to `clap_artifact_sha256`. Never synthesized
    /// from the runtime environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_provenance: Option<ArtifactBuildProvenance>,
}

/// Typed build provenance bound to a specific `.clap` binary by SHA-256.
/// Reuses `nam_plug::receipt::build`'s existing receipt structures without
/// introducing a parallel provenance schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactBuildProvenance {
    pub receipt_path: String,
    pub receipt_sha256: String,
    pub artifact_sha256: String,
    pub provenance: nam_plug::receipt::build::BuildProvenance,
    pub engine_provenance: nam_plug::receipt::build::EngineProvenance,
    pub pgo_applied: bool,
    pub bolt_applied: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipt_gaps: Vec<String>,
}

/// Host context captured at measurement time.
///
/// The certification gate is only meaningful when it runs under the same
/// core/priority policy as the regression gate; recording the policy in the
/// report makes a pipeline number comparable (or explicitly known not to be)
/// with `.performance-baselines` and with a manual pinned run.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct HostEnvironment {
    /// CPU selected by the affinity mask (or `NAM_BENCH_CORE`), if resolvable.
    pub bench_core: Option<usize>,
    /// `/proc/self/status:Cpus_allowed_list` of the measuring process.
    pub cpus_allowed_list: String,
    /// Kernel scheduling policy of the measuring thread (`SCHED_FIFO`, ...).
    pub sched_policy: String,
    /// `scaling_governor` of the benchmark core, when exposed by cpufreq.
    pub governor: Option<String>,
    /// CPU boost state (`1` enabled, `0` disabled), when exposed.
    pub boost: Option<String>,
    /// `/sys/devices/system/cpu/online`.
    pub cpu_online: String,
    /// `/sys/devices/system/cpu/isolated`.
    pub cpu_isolated: String,
    /// `isolated` when no IRQ affinity mask includes the benchmark core.
    pub irq_isolation: String,
    /// IRQ numbers whose affinity currently includes the benchmark core.
    pub irqs_sharing_bench_core: Vec<String>,
    /// Whether the process affinity was successfully narrowed to `bench_core`.
    #[serde(default)]
    pub affinity_applied: bool,
    /// Core reported by `sched_getcpu()` after applying the affinity.
    #[serde(default)]
    pub affinity_observed_core: Option<usize>,
    /// Typed reason the affinity could not be applied or verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_error: Option<String>,
}

pub(crate) const DEFAULT_NOISE_FLOOR_NS: f64 = 25_000.0;

pub(crate) fn default_noise_floor_ns() -> f64 {
    DEFAULT_NOISE_FLOOR_NS
}

/// Relative p99 tail ceiling against a previous certification report.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReferenceCheck {
    pub reference_path: String,
    pub reference_sha256: String,
    pub status: String,
    pub p99_ratio_max: f64,
    pub p50_ratio_max: f64,
    #[serde(default = "default_noise_floor_ns")]
    pub p99_noise_floor_ns: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_p99_ratio: Option<f64>,
    pub worst_p50_ratio: f64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inconclusive_reason: Option<String>,
    pub comparisons: Vec<ReferenceComparison>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReferenceComparison {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_p50_ns: Option<f64>,
    pub measured_p50_ns: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_p99_ns: Option<f64>,
    pub measured_p99_ns: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_max_ns: Option<f64>,
    pub measured_max_ns: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_passed: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReferenceReport {
    #[serde(default)]
    pub(crate) clap_artifact_sha256: Option<String>,
    #[serde(default)]
    pub(crate) overall_status: Option<String>,
    pub(crate) scenarios: Vec<ReferenceScenario>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReferenceScenario {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) p50_ns: Option<f64>,
    #[serde(default)]
    pub(crate) p99_ns: Option<f64>,
    #[serde(default)]
    pub(crate) max_ns: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ScenarioPerfMetrics {
    pub name: String,
    pub topology: String,
    #[serde(default)]
    pub channels: String,
    pub sample_rate: f64,
    pub block_size: usize,
    #[serde(default)]
    pub oversample: String,
    #[serde(default)]
    pub cabinet: String,
    #[serde(default)]
    pub events: String,
    pub iterations: usize,
    pub p50_ns: f64,
    pub p95_ns: f64,
    pub p99_ns: f64,
    pub max_ns: f64,
    pub mean_ns: f64,
    pub stddev_ns: f64,
    pub ns_per_sample: f64,
    pub deadline_budget_ns: f64,
    pub gate_threshold_ns: f64,
    pub deadline_margin_percent: f64,
    pub gate_headroom_percent: f64,
    pub deadline_passed: bool,
    #[serde(default)]
    pub process_errors: usize,
    #[serde(default)]
    pub status_rejected: usize,
    #[serde(default)]
    pub probe_passed: bool,
    #[serde(default)]
    pub probe_max_abs_diff: f64,
    #[serde(default)]
    pub probe_rms_diff: f64,
    /// Peak left/right difference observed on the probe block. In stereo
    /// scenarios this stays well above `STEREO_PROBE_MIN_DIFF`, proving the
    /// dual-mono chains did not collapse to a single inference.
    #[serde(default)]
    pub probe_stereo_max_diff: f64,
    #[serde(default)]
    pub cab_probe_passed: bool,
    #[serde(default)]
    pub cab_probe_max_abs_diff: f64,
    /// Model-swap lifecycle (all zero for scenarios without swaps). A swap is
    /// `requested` when `PluginState::load` returns success; it is `applied` only
    /// when the published model identity read back through `PluginState::save`
    /// matches the requested payload.
    #[serde(default)]
    pub swap_requests: usize,
    #[serde(default)]
    pub swap_applied: usize,
    /// Requested swaps never confirmed before the next request or the end of the run.
    #[serde(default)]
    pub swap_timeouts: usize,
    /// Requested swaps left unapplied while the host had a `request_restart` outstanding.
    #[serde(default)]
    pub swap_restart_pending: usize,
    /// Main-thread drains that found a requested swap still unapplied.
    #[serde(default)]
    pub swap_retries: usize,
    /// Untimed audio probes that validated an applied model.
    #[serde(default)]
    pub swap_probes_passed: usize,
    #[serde(default)]
    pub swap_probe_failures: usize,
    /// Typed lifecycle verdict: `PASS`, `INCONCLUSIVE`, `FAIL`, or `N/A` without swaps.
    #[serde(default)]
    pub swap_status: String,
    #[serde(default)]
    pub host_callback_requests: usize,
    #[serde(default)]
    pub host_restart_requests: usize,
    /// Blocks outside the swap transition window (p99 below is computed over these).
    #[serde(default)]
    pub steady_blocks: usize,
    #[serde(default)]
    pub steady_p99_ns: f64,
    /// Blocks inside a swap transition window: a swap pending confirmation, plus the
    /// cabinet settle window after confirmation.
    #[serde(default)]
    pub transition_blocks: usize,
    #[serde(default)]
    pub transition_max_ns: f64,
    /// Transition blocks whose time exceeded the full block deadline budget.
    #[serde(default)]
    pub transition_deadline_violations: usize,
}
