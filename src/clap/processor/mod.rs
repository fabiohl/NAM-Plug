// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! # CLAP Real-Time Audio Processor Subsystem
//!
//! Handles real-time audio sample processing inside DAW audio threads in compliance with CLAP specifications.
//!
//! ## Key Architectural Invariants
//! - **RT-Safety**: Zero heap allocations, zero dynamic drops, zero blocking I/O, zero mutexes on the audio thread.
//! - **Submodules Breakdown**:
//!   - **`activate`**: Off-RT buffer pre-allocation, resource extraction, DSP pipeline assembly, and initial latency publishing.
//!   - **`activation_tls`**: RAII scope (`ActivationTlsGuard`) restoring the thread-local activation precision on every DSP entry point.
//!   - **`deactivated`**: `DeactivatedDspState` struct and resource preservation across deactivate/activate cycles.
//!   - **`dsp`**: Real-time DSP engine (channel extraction, dry delay line, input stage, neural inference, oversampling resampler, peak metering).
//!   - **`events`**: SPSC event drainage (Main Thread → Audio Thread) and CLAP input event parameter parsing.
//!   - **`ftz`**: RAII guard (`FtzDazGuard`) asserting DAZ/FTZ denormal flushing during audio processing with zero leakage.
//!   - **`gc`**: Garbage collection queue for offloading obsolete engine models/IRs off the audio thread.
//!   - **`heap_audit`**: Allocation auditing interceptors and tracking guards (active under `heap-audit` feature).
//!   - **`params`**: Parameter smoothing (`ParamSmoother`) and atomic parameter synchronization.
//!   - **`prewarm_policy`**: Proportional stabilization budget policy and execution step calculation for two-phase model resets.
//!   - **`rollback`**: Panic-resilient resource recovery guards (`ActivateRollbackGuard`).
//!   - **`state`**: `NamClapProcessor` struct declaration and bypass crossfader state machine.

pub(crate) mod activate;
mod activation_tls;
mod deactivated;

/// Highest host sample rate the DSP path runs at. Activations above it are
/// accepted but pass audio through dry, latency-compensated, instead of
/// processing the stream at a rate the resamplers and cabinets were not built for.
pub(crate) const MAX_DSP_SAMPLE_RATE: u32 = 384_000;

/// Resolves the activation precision actually in effect for a render mode:
/// offline rendering always uses `Standard`, while live mode preserves the
/// user-selected `realtime` precision.
#[inline]
pub(crate) fn effective_activation(
    render_mode: u32,
    realtime: neural_amp_modeler_rs::common::params::ActivationPrecision,
) -> neural_amp_modeler_rs::common::params::ActivationPrecision {
    if render_mode == crate::clap::plugin::RENDER_MODE_OFFLINE {
        neural_amp_modeler_rs::common::params::ActivationPrecision::Standard
    } else {
        realtime
    }
}
mod dsp;
#[cfg(any(test, feature = "testing"))]
pub(crate) use dsp::orchestrator::audio_loop;
mod events;
mod ftz;
mod gc;
#[cfg(feature = "heap-audit")]
pub(crate) mod heap_audit;
mod params;
mod prewarm;
mod reset;
pub use prewarm::MAX_PLAUSIBLE_ELAPSED_NS;
#[cfg(test)]
pub(crate) use prewarm::PREWARM_STEP_SAMPLES_PER_CALLBACK;
#[cfg(any(test, feature = "testing"))]
pub(crate) use prewarm::TEST_PREWARM_ELAPSED_NS;

use crate::clap::plugin::errors;
use crate::clap::plugin::{NamClapMainThread, NamClapShared};
use clack_plugin::prelude::*;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use neural_amp_modeler_rs::common::tsc::rdtsc_nanos;
use neural_amp_modeler_rs::dsp::gate::GateParams;
use neural_amp_modeler_rs::models::NamModel;
use std::sync::atomic::Ordering;

pub(crate) mod prewarm_policy;
mod rollback;
mod state;

pub(crate) use activation_tls::ActivationTlsGuard;
pub(crate) use deactivated::DeactivatedDspState;
pub(crate) use ftz::FtzDazGuard;
pub(crate) use prewarm_policy::{ModelFamily, compute_prewarm_step};
pub use state::BYPASS_XFADE_SAMPLES;
pub use state::BypassCrossfader;
pub(crate) use state::NamClapProcessor;
pub(crate) use state::{CMD_SWAP_TUNABLES, SLIMMABLE_SWAP_TUNABLES};

/// Test-only drain-latency probe: latest duration (ns) of the canonical
/// per-callback drain window (`SwapBudget` construction + both
/// `RtSwapDrain::drain` calls), recorded by `events::process_events` on x86_64
/// test builds via calibrated TSC reads. Consumed by the drain-latency
/// certification gate; absent from every non-test build.
#[cfg(all(test, target_arch = "x86_64", feature = "heap-audit"))]
pub(crate) static DRAIN_PROBE_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Test-only hook to inject a synthetic stalled block into telemetry:
/// when non-zero, `process_telemetry` clamps the measured `elapsed_nanos` up
/// to at least this value (`elapsed.max(stall)`) and then resets the hook to
/// zero (one-shot). Lets tests inject exactly one over-budget block
/// deterministically through the real `process()` path without sleeping on the
/// audio thread. `#[cfg]`-gated: absent from every non-test build, zero cost in
/// production.
#[cfg(any(test, feature = "testing"))]
pub(crate) static TEST_TELEMETRY_STALL_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Test-only hook to bind `TEST_TELEMETRY_STALL_NS` to a specific instance ID.
/// When non-zero, only the matching plugin instance will consume the stall.
#[cfg(any(test, feature = "testing"))]
pub(crate) static TEST_TELEMETRY_STALL_TARGET_INSTANCE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Serializes test modules that share the process-wide telemetry stall hooks:
/// a stall armed for one instance must never be re-targeted or consumed by a
/// concurrently running test.
#[cfg(test)]
pub(crate) static TEST_TELEMETRY_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Converts a panic payload into `PluginError` for `catch_unwind` guards.
///
/// Runs on the audio thread after a terminal panic. The payload is intentionally
/// forgotten rather than dropped: its `drop` would call `free()` on a `SCHED_FIFO`
/// thread, while the processor is poisoned and never produces another payload.
/// The hook installed by the engine only defers the report on the RT thread;
/// persistence happens in the main-thread housekeeping via
/// `flush_deferred_panic_reports`.
#[cold]
#[inline(never)]
pub(crate) fn panic_to_error(panic_info: Box<dyn std::any::Any + Send>) -> PluginError {
    core::mem::forget(panic_info);
    PluginError::Message(errors::processor::AUDIO_CALLBACK_PANICKED)
}

/// Helper to zero all output channels in the provided CLAP audio ports.
///
/// Used for deterministic O(1) silence on processor failure / poisoning without allocations.
/// Directly targets output ports to eliminate buffer-pairing sample type mismatches
/// and handles both f32 and f64 host audio ports defensively in depth.
#[inline(always)]
fn silence_audio_ports(audio: &mut Audio) {
    for mut port_pair in audio {
        if let Some(mut output) = port_pair.output()
            && let Ok(channels) = output.channels()
        {
            match channels {
                clack_plugin::process::audio::SampleType::F32(channels) => {
                    for ch in channels {
                        ch.fill(0.0f32);
                    }
                }
                clack_plugin::process::audio::SampleType::F64(channels) => {
                    for ch in channels {
                        ch.fill(0.0f64);
                    }
                }
                clack_plugin::process::audio::SampleType::Both(c32, c64) => {
                    for ch in c32 {
                        ch.fill(0.0f32);
                    }
                    for ch in c64 {
                        ch.fill(0.0f64);
                    }
                }
            }
        }
    }
}

thread_local! {
    /// Per-thread nesting count of active `NamClapProcessor` instances executing
    /// on the current audio thread. Keeps the engine's realtime panic-hook flag
    /// asserted while ANY instance remains active on this thread.
    static RT_THREAD_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn acquire_rt_thread_depth(held: &mut bool) {
    if !*held {
        *held = true;
        RT_THREAD_DEPTH.with(|depth| {
            let prev = depth.get();
            depth.set(prev + 1);
            if prev == 0 {
                neural_amp_modeler_rs::common::panic_hook::set_current_thread_realtime(true);
            }
        });
    }
}

fn release_rt_thread_depth(held: &mut bool) {
    if *held {
        *held = false;
        RT_THREAD_DEPTH.with(|depth| {
            let next = depth.get().saturating_sub(1);
            depth.set(next);
            if next == 0 {
                neural_amp_modeler_rs::common::panic_hook::set_current_thread_realtime(false);
            }
        });
    }
}

// Note: the entire `PluginAudioProcessor` impl must live in a single block
// (Rust E0119 — trait impls cannot be split across modules).
impl<'a> NamClapProcessor<'a> {
    /// Latches the poisoned containment state after a panic caught on the audio
    /// thread: later callbacks take the O(1) silence path, the status flag lets the
    /// main-thread watchdog request a restart, and the host is called back so the
    /// restart is serviced promptly. Every containment site routes through here so
    /// no panic path can silently continue processing.
    pub(crate) fn latch_poisoned(&mut self) {
        self.poisoned = true;
        self.rt_status
            .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_PROCESSOR_POISONED);
        self.host.request_callback();
    }

    /// One-shot RT-thread setup for the *current* audio thread.
    ///
    /// Runs from [`PluginAudioProcessor::start_processing`] (the CLAP
    /// audio-thread callback) with a cheap `rt_thread_setup_done` re-check
    /// kept as a defensive fallback at the top of `process()`. It:
    /// 1. publishes the thread's confirmed scheduling parameters (POSIX
    ///    `pthread_getschedparam`) and pinned core (`sched_getcpu`) into the
    ///    RT telemetry;
    /// 2. primes the activation-precision TLS slot with the mode in effect —
    ///    the first TLS access of a `dlopen`ed module on a fresh thread may
    ///    allocate that thread's TLS block, so it is kept off the `process()`
    ///    hot path;
    /// 3. applies DAZ/FTZ denormal flushing for this setup scope only.
    ///
    /// Both scopes restore the host's prior thread state on return: neither
    /// the TLS precision nor the FP control register outlives this call, and
    /// each `process()` block asserts its own scope.
    ///
    /// Idempotent and allocation-free: `stop_processing()` re-arms the latch so a
    /// host that migrates the audio thread re-runs this setup on the new thread
    /// before any further block is processed. `reset()` never re-arms it.
    #[cold]
    #[inline(never)]
    pub(crate) fn apply_rt_thread_setup(&mut self) {
        self.rt_thread_setup_done = true;
        acquire_rt_thread_depth(&mut self.rt_depth_held);
        self.shared
            .cold
            .is_processing
            .store(true, Ordering::Relaxed);

        // Query RT thread scheduling parameters via POSIX FFI.
        // SAFETY: `pthread_self()` is POSIX FFI with no arguments; always succeeds
        // and returns the calling thread's ID safely.
        let thread_id = unsafe { libc::pthread_self() };

        let mut policy = 0i32;
        let mut param = libc::sched_param { sched_priority: 0 };
        // SAFETY: `pthread_getschedparam` takes valid thread ID and valid pointers
        // to stack-local variables with proper alignment and lifetime.
        let getsched_res =
            unsafe { libc::pthread_getschedparam(thread_id, &mut policy, &mut param) };
        if getsched_res == 0 {
            self.rt_status
                .rt_priority
                .store(param.sched_priority, Ordering::Relaxed);
            self.rt_status
                .confirmed_priority
                .store(param.sched_priority, Ordering::Relaxed);
            self.rt_status.rt_policy.store(policy, Ordering::Relaxed);
            if policy == libc::SCHED_FIFO || policy == libc::SCHED_RR {
                self.rt_status
                    .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_RT_IS_FIFO);
            }
        }

        // SAFETY: `sched_getcpu()` takes no arguments, is thread-safe (POSIX/vDSO),
        // and never accesses or dereferences user memory.
        let cpu = unsafe { libc::sched_getcpu() };
        self.rt_status.rt_cpu.store(cpu, Ordering::Relaxed);

        // Prime the activation-precision TLS slot (first-touch allocation) and
        // restore the prior value on return; `process()` installs the instance
        // mode again for every block.
        let _activation_tls = ActivationTlsGuard::enter(self.params.activation_precision);

        // DAZ/FTZ for this setup scope only; `process()` asserts it per block and
        // restores the host's MXCSR/FPCR on exit.
        let _ftz_daz = FtzDazGuard::new();
    }
}

impl<'a> PluginAudioProcessor<'a, NamClapShared, NamClapMainThread<'a>> for NamClapProcessor<'a> {
    /// `activate` is the ONLY allocation site — kept out of `process`.
    fn activate(
        host: HostAudioProcessorHandle<'a>,
        main_thread: &NamClapMainThread<'a>,
        shared: &'a NamClapShared,
        audio_config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        Self::activate(host, main_thread, shared, audio_config)
    }

    fn deactivate(self, main_thread: &NamClapMainThread<'a>) {
        deactivated::deactivate(self, main_thread);
    }

    /// Starts continuous audio processing (CLAP audio thread).
    ///
    /// Runs the one-shot RT-thread setup (confirmed scheduling telemetry,
    /// activation TLS priming, DAZ/FTZ) on this thread so `process()` never
    /// carries first-block setup costs. CLAP invokes this on the audio thread
    /// immediately before the first block; a host that stops and restarts
    /// processing (possibly on another thread) triggers it again after
    /// [`stop_processing`](Self::stop_processing) re-armed the latch.
    fn start_processing(&mut self) -> Result<(), PluginError> {
        self.shared
            .cold
            .is_processing
            .store(true, Ordering::Relaxed);
        // Containment mirrors process()/reset(): any panic in the one-shot
        // setup latches the poisoned state (silenced O(1) processing) instead
        // of unwinding through the C ABI into the host.
        if !self.poisoned {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.apply_rt_thread_setup();
            }));
            if let Err(err) = result {
                // Processor poisoning containment: latch poisoned state and signal to main
                // thread via atomic status flag.
                self.latch_poisoned();
                drop(err);
            }
        }
        Ok(())
    }

    /// Stops continuous audio processing (CLAP audio thread).
    ///
    /// Invalidates the one-shot RT-thread setup: the next
    /// [`start_processing`](Self::start_processing) re-runs it on the calling
    /// thread, keeping priority/CPU telemetry and FTZ/DAZ current even when a
    /// pool host migrates processing to another thread.
    fn stop_processing(&mut self) {
        self.shared
            .cold
            .is_processing
            .store(false, Ordering::Relaxed);
        self.rt_thread_setup_done = false;
        release_rt_thread_depth(&mut self.rt_depth_held);
    }

    fn process(
        &mut self,
        _process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        // Processor poisoning containment: Fast O(1) containment path if processor is poisoned.
        // Zero allocations, zero I/O, zero log calls on the RT hot-path.
        if self.poisoned {
            silence_audio_ports(&mut audio);
            return Ok(ProcessStatus::Continue);
        }

        // Per-block DAZ/FTZ guard: asserts flush-to-zero/denormals-are-zero
        // for the DSP below and restores the host's MXCSR on scope exit —
        // including the `catch_unwind` panic path (`Drop` never panics, so
        // the restoration provably runs before the poisoning latch below).
        // Instantiated OUTSIDE `catch_unwind` (a `&mut self` borrow cannot
        // cross into the `AssertUnwindSafe` closure, and the guard owns no
        // processor state — only a stack `u32`).
        let _ftz_daz = FtzDazGuard::new();
        // The activation-precision slot is per thread: scope this instance's mode to the
        // block so a sibling instance sharing the audio thread never observes it.
        let _activation_tls = ActivationTlsGuard::enter(self.params.activation_precision);

        // Isolate panics in this instance's audio callback.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(any(test, feature = "testing"))]
            if self
                .shared
                .cold
                .test_panic_injection
                .swap(false, Ordering::Relaxed)
            {
                panic!("Test injected audio processing panic");
            }

            #[cfg(feature = "heap-audit")]
            let _guard = if heap_audit::is_armed()
                && !neural_amp_modeler_rs::common::alloc_audit::is_tracking_active()
            {
                Some(neural_amp_modeler_rs::common::alloc_audit::TrackingGuard::new())
            } else {
                None
            };

            // One-shot RT-thread setup fallback: CLAP-conformant hosts call
            // `start_processing()` (which already ran `apply_rt_thread_setup`
            // on this thread) before the first block. The flag re-check is the
            // cheap defensive path for hosts that skip it — the full setup
            // still runs here exactly once per start, never per block.
            if !self.rt_thread_setup_done {
                core::hint::cold_path();
                self.apply_rt_thread_setup();
            }

            // Per-block telemetry: every block is measured.
            // On an isolated core, the full cost (rdtsc pair + Relaxed stores +
            // histogram + budget + FSM) was measured at ~90-105 cycles (~0.004%
            // of a 64-sample @ 48 kHz block), well below 0.05%. Sampling 1/16
            // would miss 15 of every 16 deadline overruns and skew p99/adaptive
            // compute, so every block is measured without decimation.
            //
            // NOTE (Architecture): rdtsc_nanos() is backed by serialized cycle counters:
            // RDTSC on x86_64, and CNTVCT_EL0 generic timer on aarch64.
            // On other architectures, fallback returns 0u64.
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            let start_nanos = rdtsc_nanos();
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            let start_nanos = 0u64;

            // Event drainage (SPSC + Host + GUI sync + Latency)
            self.process_events(events.output);

            // Host rates above `MAX_DSP_SAMPLE_RATE`: the engine was built at the
            // clamped rate, so the block takes the latency-compensated dry path
            // (no model, crossfade, gate or FSM advance) instead of processing the
            // stream at a mismatched rate.
            if self.rate_passthrough {
                core::hint::cold_path();
                return self.process_dry_contained_block(&mut audio, events.input, start_nanos);
            }

            // Two-phase reset amortization window: exactly one
            // `model_l.prewarm_step(k)` drain per callback — after
            // `process_events` (a model swapped in mid-window is converged
            // and clears the latch, never trained stale) and before
            // `process_dsp_audio` (the input stage/gate). Drained callbacks
            // that have not converged hold their block on the
            // latency-compensated dry path (bypass-leg semantics: no
            // crossfade trigger, no gate/FSM advance, telemetry covered); the
            // callback where the model reports convergence clears the latch
            // and processes the host audio through the normal pipeline, so
            // the first wet block equals a fresh instance's first block.
            // `poisoned` never reaches here (O(1) silence above). The
            // latch-armed-but-model-less case is defensively degenerate: it
            // clears and takes the normal path.
            if self.prewarm_pending {
                core::hint::cold_path();
                if let Some(early) =
                    self.handle_prewarm_pending(&mut audio, events.input, start_nanos)
                {
                    return early;
                }
            }

            // DSP block (gate, inference, resampling, output, telemetry)
            // Host parameter events are handled sample-accurately via block-splitting.
            self.process_dsp_audio(&mut audio, events.input, start_nanos)
        }));
        match result {
            Ok(r) => r,
            Err(err) => {
                core::hint::cold_path();
                // Processor poisoning containment: Latch poisoned state and signal to main thread via atomic status flag.
                self.latch_poisoned();
                silence_audio_ports(&mut audio);
                Err(panic_to_error(err))
            }
        }
    }

    fn reset(&mut self) {
        self.reset_state();
    }
}

impl<'a> NamClapProcessor<'a> {
    #[cold]
    #[inline(never)]
    fn handle_prewarm_pending(
        &mut self,
        audio: &mut Audio,
        input_events: &InputEvents,
        start_nanos: u64,
    ) -> Option<Result<ProcessStatus, PluginError>> {
        if let Some(model) = self.model_l.as_mut() {
            let frames_count = audio.frames_count() as usize;
            let family = ModelFamily::from_model(model);
            let is_stereo_config = self
                .shared
                .cold
                .selected_port_config
                .load(Ordering::Relaxed)
                == crate::clap::plugin::CONFIG_ID_STEREO;
            let base_chains = if is_stereo_config && self.model_r.is_some() {
                2
            } else {
                1
            };
            // Each active SRI polyphase bank owns `M` independent model
            // instances advanced in lockstep with the base chain(s).
            let sri_chains = self.sri_l.as_ref().map_or(0, |b| b.factor().multiplier())
                + self.sri_r.as_ref().map_or(0, |b| b.factor().multiplier());
            let chains = base_chains + sri_chains;
            // The frozen family table replaces the runtime EWMA when the latch is set.
            let measured_cost = if self.prewarm_static {
                None
            } else {
                self.prewarm_cost_ns_per_sample
            };
            let step = compute_prewarm_step(
                frames_count,
                self.min_frames_count,
                self.sample_rate,
                family,
                measured_cost,
                chains,
            );
            let sri_pending;
            if step > 0 {
                self.prewarm_zero_budget_count = 0;
                #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
                let step_start = rdtsc_nanos();
                let _ = model.prewarm_step(step);
                if is_stereo_config && let Some(model_r) = self.model_r.as_mut() {
                    let _ = model_r.prewarm_step(step);
                }
                // A polyphase bank owns its own model instances: they must be
                // stabilized in lockstep with the bank, otherwise the polyphase
                // classes would drift apart and inject a spurious carrier.
                let mut sri_pending_step = false;
                if let Some(bank) = self.sri_l.as_mut() {
                    sri_pending_step |= bank.prewarm_step(step) > 0;
                }
                if let Some(bank) = self.sri_r.as_mut() {
                    sri_pending_step |= bank.prewarm_step(step) > 0;
                }
                sri_pending = sri_pending_step;
                #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
                {
                    if !self.prewarm_static {
                        #[cfg(any(test, feature = "testing"))]
                        let elapsed = {
                            let injected = TEST_PREWARM_ELAPSED_NS.swap(0, Ordering::Relaxed);
                            if injected > 0 {
                                injected
                            } else {
                                rdtsc_nanos().wrapping_sub(step_start)
                            }
                        };
                        #[cfg(not(any(test, feature = "testing")))]
                        let elapsed = rdtsc_nanos().wrapping_sub(step_start);

                        if elapsed <= MAX_PLAUSIBLE_ELAPSED_NS {
                            let effective_frames = if frames_count > 0 {
                                frames_count
                            } else {
                                self.min_frames_count.max(1)
                            };
                            let effective_rate = if self.sample_rate > 0.0 {
                                self.sample_rate
                            } else {
                                48000.0
                            };
                            let period_ns = (effective_frames as f64 / effective_rate) * 1e9;
                            let total_samples = (step * chains) as f64;
                            let sample_cost = elapsed as f64 / total_samples;
                            const EWMA_ALPHA: f64 = 0.25;
                            let mut ewma = match self.prewarm_cost_ns_per_sample {
                                Some(prev) if prev.is_finite() && prev > 0.0 => {
                                    f64::from(prev) * (1.0 - EWMA_ALPHA) + sample_cost * EWMA_ALPHA
                                }
                                _ => sample_cost,
                            };
                            if elapsed as f64 > 0.5 * period_ns {
                                ewma = ewma.max(sample_cost);
                            }
                            self.prewarm_cost_ns_per_sample = Some(ewma as f32);
                        }
                    }
                }
                #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                {
                    #[cfg(any(test, feature = "testing"))]
                    let _ = TEST_PREWARM_ELAPSED_NS.swap(0, Ordering::Relaxed);
                }
            } else {
                sri_pending = self.sri_l.as_mut().is_some_and(|b| b.prewarm_step(0) > 0)
                    || self.sri_r.as_mut().is_some_and(|b| b.prewarm_step(0) > 0);
                self.prewarm_zero_budget_count = self.prewarm_zero_budget_count.saturating_add(1);
                if self.prewarm_zero_budget_count
                    == prewarm_policy::PREWARM_ZERO_BUDGET_STARVATION_LIMIT
                {
                    self.shared
                        .rt_to_ui
                        .prewarm_starvation_epoch
                        .fetch_add(1, Ordering::Relaxed);
                    self.prewarm_cost_ns_per_sample = None;
                    self.host.request_callback();
                }
            }
            let right_incomplete =
                is_stereo_config && self.model_r.as_ref().is_some_and(|m| !m.prewarm_complete());
            if !model.prewarm_complete() || right_incomplete || sri_pending {
                return Some(self.process_dry_contained_block(audio, input_events, start_nanos));
            }
        }
        self.prewarm_pending = false;
        self.shared
            .rt_to_ui
            .prewarm_pending
            .store(false, Ordering::Relaxed);
        self.prewarm_zero_budget_count = 0;
        None
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::processor_poisoning_test;

#[cfg(test)]
mod rt_depth_tests {
    use super::*;

    #[test]
    fn t9_2_rt_thread_depth_nesting_balanced() {
        let before = RT_THREAD_DEPTH.with(std::cell::Cell::get);
        let mut a = false;
        let mut b = false;

        acquire_rt_thread_depth(&mut a);
        acquire_rt_thread_depth(&mut a); // idempotent double acquire
        assert_eq!(RT_THREAD_DEPTH.with(std::cell::Cell::get), before + 1);

        acquire_rt_thread_depth(&mut b);
        assert_eq!(RT_THREAD_DEPTH.with(std::cell::Cell::get), before + 2);

        release_rt_thread_depth(&mut a);
        release_rt_thread_depth(&mut a); // idempotent double release
        assert_eq!(
            RT_THREAD_DEPTH.with(std::cell::Cell::get),
            before + 1,
            "stopping instance A must keep RT depth active while instance B runs"
        );

        release_rt_thread_depth(&mut b);
        assert_eq!(RT_THREAD_DEPTH.with(std::cell::Cell::get), before);
    }
}
