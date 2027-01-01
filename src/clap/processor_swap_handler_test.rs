// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Stress tests for the [`RtSwapHandler`](neural_amp_modeler_rs::common::spsc::RtSwapHandler)
//! binding of the CLAP command payloads ([`ClapCommandSwapHandler`]), driven
//! through the engine's generic structural-swap scheduler
//! ([`RtSwapDrain`](neural_amp_modeler_rs::common::spsc::RtSwapDrain) +
//! [`SwapBudget`](neural_amp_modeler_rs::common::spsc::SwapBudget) +
//! [`GcSink`](neural_amp_modeler_rs::common::spsc::GcSink)) with real
//! `ClapParamPayload` traffic against a live processor.
//!
//! Validated contract:
//! - classification (`is_structural`, `coalesce_key`) matches the command
//!   budgeting policy (`Params` light; model/IR/oversample structural and
//!   coalescible; restore transactions structural and atomic);
//! - at most one structural install per callback under the shared budget,
//!   excess parked in the drain's deferred slot (FIFO intact);
//! - same-kind bursts coalesce latest-wins, superseded resources retired
//!   through the GC cascade (never dropped on the audio thread);
//! - the acknowledgment published by `after_drain` stays monotonic and
//!   gapless across deferrals (seed + installs + discards reproduces the
//!   consumer's `processed_seq` exactly);
//! - the whole drain cycle is allocation-free on the simulated audio thread
//!   (heap-audit gate).

#[cfg(test)]
mod tests {
    use crate::clap::plugin::{ClapParamPayload, RestoreTxn};
    use crate::clap::processor::events::command_swap_parts;
    use crate::clap::test_util::{self, TestHost};
    use clack_host::prelude::*;
    use neural_amp_modeler_rs::common::params::RtProcessingParams;
    use neural_amp_modeler_rs::common::spsc::{
        GcItem, RT_STATUS_STRUCTURAL_DEFERRED, RT_STATUS_STRUCTURAL_SUPERSEDED, RtSwapHandler,
        SwapBudget, SwapTunables,
    };
    use neural_amp_modeler_rs::dsp::cabsim::adapter::{CabSimAdapter, CabSimPair};
    use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
    use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
    use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
    use neural_amp_modeler_rs::dsp::resampler::NamResampler;
    use neural_amp_modeler_rs::dsp::resampling::StreamingResampleBuffer;
    use std::sync::atomic::Ordering;

    const N: usize = 512;

    /// Engine tuning mirroring the processor's command consumer: a 64-pop
    /// coalescing window, one structural apply per callback, no backlog flag.
    const TUNABLES: SwapTunables = SwapTunables {
        pops_per_callback: 64,
        swaps_per_callback: 1,
        backlog_flag: false,
    };

    fn audio_config(max_frames: u32) -> PluginAudioConfiguration {
        PluginAudioConfiguration {
            sample_rate: 48000.0,
            min_frames_count: max_frames,
            max_frames_count: max_frames,
        }
    }

    /// Raw pointer to the live RT processor. The caller must keep the plugin
    /// instance (and its started processor) alive while dereferencing it.
    fn audio_processor_ptr(
        plugin_instance: &mut PluginInstance<TestHost>,
    ) -> *mut crate::clap::processor::NamClapProcessor<'static> {
        let raw_ptr = plugin_instance.plugin_handle().as_raw_ptr();
        // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned raw pointer is only dereferenced while the instance remains in scope.
        unsafe {
            clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
                raw_ptr,
                |wrapper| {
                    Ok(wrapper
                        .audio_processor()
                        .expect("processor must be active")
                        .as_ptr())
                },
            )
            .expect("plugin wrapper handle")
        }
    }

    fn main_thread_ptr(
        instance: &mut PluginInstance<TestHost>,
    ) -> *const crate::clap::plugin::NamClapMainThread<'static> {
        let raw_ptr = instance.plugin_handle().as_raw_ptr();
        // SAFETY: `raw_ptr` is the live plugin handle owned by this test's instance; `PluginWrapper::handle` runs the closure synchronously while that instance is alive, and the returned raw pointer is only dereferenced while the instance remains in scope.
        unsafe {
            clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
                raw_ptr,
                |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
            )
            .unwrap()
        }
    }

    /// Activates a fresh test plugin and returns the started processor (kept
    /// alive by the binding), the shared state and the main-thread view.
    fn activate_plugin(
        plugin_instance: &mut PluginInstance<TestHost>,
    ) -> (
        StartedPluginAudioProcessor<TestHost>,
        &'static crate::clap::plugin::NamClapShared,
        &'static crate::clap::plugin::NamClapMainThread<'static>,
    ) {
        let stopped = plugin_instance
            .activate(|_, _| (), audio_config(N as u32))
            .expect("activation");
        let started = stopped.start_processing().expect("start processing");
        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*test_util::extract_shared(plugin_instance) };
        // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
        let mt = unsafe { &*main_thread_ptr(plugin_instance) };
        (started, shared, mt)
    }

    /// Runs one callback drain on the processor's engine drain
    /// (`cmd_drain`, which owns the command consumer and the deferred slot):
    /// splits the processor into the canonical handler + GC sink (exactly the
    /// split the production drain uses) and executes the engine's 3-phase
    /// protocol under the callback budget.
    fn run_drain(proc: &mut crate::clap::processor::NamClapProcessor<'_>) {
        let (mut handler, mut gc) = command_swap_parts!(proc);
        let mut budget = SwapBudget::new(TUNABLES.swaps_per_callback);
        proc.cmd_drain.drain(&mut handler, &mut budget, &mut gc);
    }

    fn make_pair(ir_len: usize) -> Box<CabSimPair> {
        let ir: Vec<f32> = (0..ir_len)
            .map(|i| {
                let t = i as f32;
                (t * 0.05).sin() * (-t * 0.02).exp()
            })
            .collect();
        let l = Box::new(
            CabSimAdapter::new(Box::new(
                ConvEngine::new(&ir, N).expect("ConvEngine must build"),
            ))
            .expect("CabSimAdapter must build"),
        );
        let r = Box::new(
            CabSimAdapter::new(Box::new(
                ConvEngine::new(&ir, N).expect("ConvEngine must build"),
            ))
            .expect("CabSimAdapter must build"),
        );
        Box::new(CabSimPair::new(l, r, 48000, true))
    }

    /// Model envelope with no weights: exercises the resampler/stream swap
    /// and GC retirement without requiring a model fixture.
    fn make_clear_model_payload(generation: u64) -> ClapParamPayload {
        ClapParamPayload::LoadModel {
            generation,
            model_l: None,
            model_r: None,
            new_resampler: Box::new(NamResampler::new(48_000, 48_000).expect("bypass resampler")),
            new_stream: Box::new(
                StreamingResampleBuffer::new(48_000, 48_000, N).expect("stream adapter"),
            ),
            model_rate: 48_000,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
            prewarm_cost_ns: None,
            sri_swap: None,
        }
    }

    fn params_with_gate(db: f32) -> RtProcessingParams {
        // `RtProcessingParams` is `#[non_exhaustive]`: mutate through Default.
        let mut params = RtProcessingParams::default();
        params.gate_threshold_db = db;
        params
    }

    fn make_restore(generation: u64) -> ClapParamPayload {
        ClapParamPayload::RestoreTxn(RestoreTxn {
            generation,
            model: None,
            ir: None,
            params: RtProcessingParams::default(),
            calibration: Default::default(),
            gate_mode: Default::default(),
            cab_bypass: false,
            conditioning: None,
        })
    }

    /// Classification policy: `Params` is the only light kind; model/IR/
    /// oversample are structural and coalescible on distinct kind ids; a
    /// restore transaction is structural but never coalescible (atomic).
    #[test]
    fn test_handler_classification_is_structural_and_coalesce_keys() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, _shared, _mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        let (handler, _gc) = command_swap_parts!(proc);

        let params = ClapParamPayload::Params(RtProcessingParams::default());
        let clear_model = make_clear_model_payload(0);
        let clear_ir = ClapParamPayload::LoadCabIr { pair: None };
        let oversample = ClapParamPayload::SetOversample {
            os_l: Box::new(
                OversampleEngine::new(OversampleFactor::Off, MAX_RESAMP_BUF)
                    .expect("oversample engine (L)"),
            ),
            os_r: Box::new(
                OversampleEngine::new(OversampleFactor::Off, MAX_RESAMP_BUF)
                    .expect("oversample engine (R)"),
            ),
            sri: None,
        };
        let restore = make_restore(0);
        let cab_raw = br#"{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":true},"weights":[1.0,0.0]}"#;
        let (cab_slot, _) = crate::clap::extensions::cabinet::build_cab_nam_slot_for_host(
            crate::clap::extensions::cabinet::CabAssetKind::NamModel,
            cab_raw,
            std::path::Path::new("cab.nam"),
            48_000,
            N,
        )
        .expect("cab slot");
        let rebuild_cab = ClapParamPayload::RebuildCabNam {
            generation: 1,
            slot: cab_slot,
        };

        let cases: [(&str, &ClapParamPayload, bool, Option<u64>); 6] = [
            ("Params", &params, false, None),
            ("LoadModel", &clear_model, true, Some(0)),
            ("LoadCabIr", &clear_ir, true, Some(1)),
            ("SetOversample", &oversample, true, Some(2)),
            ("RestoreTxn", &restore, true, None),
            ("RebuildCabNam", &rebuild_cab, true, Some(4)),
        ];

        for (name, payload, structural, key) in cases {
            assert_eq!(
                handler.is_structural(payload),
                structural,
                "{name}: structural classification"
            );
            assert_eq!(handler.coalesce_key(payload), key, "{name}: coalesce key");
        }
    }

    /// A cab-sim pair built for a stale audio epoch must be rejected visibly
    /// and never overwrite the active adapter (T-09.4/D8 family).
    #[test]
    fn test_drain_rejects_stale_sample_rate_cabsim_pair() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        assert!(proc.cab_slot.is_none());
        let mut pair = make_pair(256);
        pair.sample_rate = 44100;
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr {
                pair: Some(crate::clap::extensions::cabinet::CabSlotDsp::WavIr(pair)),
            })
            .expect("stale IR push");

        run_drain(proc);

        assert!(
            proc.cab_slot.is_none(),
            "a stale-rate pair must never be installed"
        );
        assert!(
            shared
                .cold
                .rt_status
                .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_HOST_CONTRACT_VIOLATION),
            "the rejection must be visible via the host-contract flag"
        );
    }

    /// Command budgeting: with one structural slot per callback, a burst of
    /// three restore transactions installs exactly one per drain; the excess
    /// parks in the deferred slot (FIFO intact) and resolves before new ring
    /// payloads on the next callback. The ack tracks installs 1 → 2 → 3 with
    /// no gaps.
    #[test]
    fn test_drain_installs_one_restore_per_callback_and_parks_excess() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        for restore_gen in 1..=3u64 {
            let seq = mt
                .cmd_producer
                .borrow_mut()
                .push_command(make_restore(restore_gen))
                .expect("command push");
            assert_eq!(seq, restore_gen, "sequence numbers are assigned 1-based");
        }

        run_drain(proc);
        assert_eq!(
            shared.cold.last_applied_generation.load(Ordering::Relaxed),
            1,
            "only the first restore applies in callback 1"
        );
        assert!(
            proc.cmd_drain.has_deferred(),
            "second restore parks in the slot"
        );
        assert!(
            shared
                .cold
                .rt_status
                .check_flag(RT_STATUS_STRUCTURAL_DEFERRED),
            "deferral must raise the RT status flag"
        );
        assert_eq!(shared.cold.cmd_last_ack.load(Ordering::Acquire), 1);
        assert_eq!(
            mt.cmd_producer.borrow().last_acked_seq(),
            1,
            "producer view of the ack must match the shared atomic"
        );

        run_drain(proc);
        assert_eq!(
            shared.cold.last_applied_generation.load(Ordering::Relaxed),
            2,
            "the parked restore resolves before new ring payloads"
        );
        assert!(
            !proc.cmd_drain.has_deferred(),
            "slot freed after the resolve"
        );
        assert_eq!(shared.cold.cmd_last_ack.load(Ordering::Acquire), 2);

        run_drain(proc);
        assert_eq!(
            shared.cold.last_applied_generation.load(Ordering::Relaxed),
            3
        );
        assert!(!proc.cmd_drain.has_deferred());
        assert_eq!(proc.cmd_drain.ring_occupied(), 0, "all commands consumed");
        assert_eq!(
            shared.cold.cmd_last_ack.load(Ordering::Acquire),
            3,
            "ack is gapless: one per consumed command"
        );
    }

    /// Latest-wins coalescing: three IR swaps inside one callback window
    /// collapse into the newest; the two superseded adapters are retired
    /// through the GC cascade (never dropped on the audio thread) and the
    /// ack covers all three popped slots.
    #[test]
    fn test_drain_coalesces_same_kind_burst_and_supersedes_via_gc() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        for ir_len in [512usize, 1024, 2048] {
            mt.cmd_producer
                .borrow_mut()
                .push_command(ClapParamPayload::LoadCabIr {
                    pair: Some(crate::clap::extensions::cabinet::CabSlotDsp::WavIr(
                        make_pair(ir_len),
                    )),
                })
                .expect("command push");
        }

        run_drain(proc);

        assert!(
            shared
                .cold
                .rt_status
                .check_flag(RT_STATUS_STRUCTURAL_SUPERSEDED),
            "coalesced-away commands must raise the superseded flag"
        );
        assert_eq!(
            shared
                .cold
                .rt_status
                .structural_superseded_total
                .load(Ordering::Relaxed),
            2,
            "two IR swaps are superseded by the newest"
        );
        assert_eq!(
            shared.rt_to_ui.cabsim_tail_samples.load(Ordering::Relaxed),
            2048,
            "the newest IR (2048 samples, one partition per 512 block) wins"
        );
        assert!(!proc.cmd_drain.has_deferred());
        assert_eq!(proc.cmd_drain.ring_occupied(), 0);
        assert_eq!(
            shared.cold.cmd_last_ack.load(Ordering::Acquire),
            3,
            "superseded discards consume their ring slots too"
        );
        assert_eq!(mt.cmd_producer.borrow().last_acked_seq(), 3);

        // The retired resources reach the GC cascade: the main thread's GC
        // consumer observes both superseded pairs.
        let mut gc_rx = mt.gc_rx.borrow_mut();
        for _ in 0..2 {
            assert!(
                matches!(gc_rx.pop(), Ok(GcItem::CabSimPair(_))),
                "both superseded pairs must reach the GC cascade"
            );
        }
    }

    /// Acknowledgment gaplessness under deferral with mixed traffic: the
    /// light Params #1 and the IR install inline, the restore parks behind
    /// them (rolling back its slot until resolved), and the ring keeps
    /// Params #4 queued because it is causally after the parked restore.
    /// The ack therefore covers only the resolved prefix — `2` after the
    /// first drain and `4` once the restore resolves and #4 installs — never
    /// skipping a sequence number.
    #[test]
    fn test_drain_ack_gapless_under_deferral() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::Params(params_with_gate(-90.0)))
            .expect("push params #1");
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr {
                pair: Some(crate::clap::extensions::cabinet::CabSlotDsp::WavIr(
                    make_pair(512),
                )),
            })
            .expect("push IR");
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_restore(77))
            .expect("push restore");
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::Params(params_with_gate(-50.0)))
            .expect("push params #2");

        proc.gate_dirty = false;
        run_drain(proc);

        // Params #1 and the IR install (one structural apply), consuming
        // exactly 2 slots. The restore's pop is rolled back into its parked
        // slot, and Params #4 stays queued behind it: FIFO is not bypassed.
        assert_eq!(shared.cold.cmd_last_ack.load(Ordering::Acquire), 2);
        assert!(!mt.cmd_producer.borrow().is_acked(3));
        assert!(
            proc.cmd_drain.has_deferred(),
            "the restore parks behind the IR"
        );
        assert_eq!(
            proc.cmd_drain.ring_occupied(),
            1,
            "Params #4 remains queued behind the parked restore"
        );
        assert_eq!(
            proc.params.gate_threshold_db, -90.0,
            "Params #4 must not overtake the parked restore"
        );
        assert!(
            !proc.gate_dirty,
            "no gate change is applied while Params #4 is still queued"
        );
        assert_ne!(
            shared.cold.last_applied_generation.load(Ordering::Relaxed),
            77,
            "the restore must not apply while parked"
        );

        run_drain(proc);

        // Phase 0 resolves the restore (sequence 3) before Params #4 is
        // popped and applied (sequence 4); the later snapshot wins.
        assert_eq!(
            shared.cold.last_applied_generation.load(Ordering::Relaxed),
            77,
            "the parked restore applies on the next callback"
        );
        assert_eq!(
            shared.cold.cmd_last_ack.load(Ordering::Acquire),
            4,
            "ack catches up gaplessly once the parked slot resolves"
        );
        assert!(mt.cmd_producer.borrow().is_acked(3));
        assert_eq!(
            proc.params.gate_threshold_db, -50.0,
            "Params #4 installs after the restore and wins"
        );
        assert!(
            proc.gate_dirty,
            "gate coefficient change must invalidate cached gate params"
        );
        assert!(!proc.cmd_drain.has_deferred());
        assert_eq!(proc.cmd_drain.ring_occupied(), 0);
        assert_eq!(mt.cmd_producer.borrow().last_acked_seq(), 4);
    }

    /// Light payloads (`Params`) never consume the structural budget and
    /// never park: a lone snapshot installs in one drain and its slot is
    /// acknowledged.
    #[test]
    fn test_drain_params_light_payload_applies_inline() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::Params(params_with_gate(-60.0)))
            .expect("push params");

        proc.gate_dirty = false;
        run_drain(proc);

        assert!(!proc.cmd_drain.has_deferred());
        assert_eq!(proc.cmd_drain.ring_occupied(), 0);
        assert_eq!(shared.cold.cmd_last_ack.load(Ordering::Acquire), 1);
        assert_eq!(proc.params.gate_threshold_db, -60.0);
        assert!(proc.gate_dirty);
    }

    /// Heap-audit gate: the full drain cycle — pops, a coalesced discard,
    /// structural installs (IR, restore transaction, model envelope with
    /// resampler/stream swap) and the ack publication — performs zero heap
    /// allocations on the simulated audio thread. All payloads are pushed
    /// (allocated, boxed) before the counted window opens.
    #[cfg(feature = "heap-audit")]
    #[test]
    fn test_swap_handler_drain_zero_alloc() {
        use neural_amp_modeler_rs::common::spsc::RT_STATUS_SPSC_DRAIN_TRUNCATED;

        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live plugin instance; the processor is stopped and driven exclusively by this test, so the mutable borrow is unique and cannot outlive the instance.
        let proc = unsafe { &mut *proc_ptr };

        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr {
                pair: Some(crate::clap::extensions::cabinet::CabSlotDsp::WavIr(
                    make_pair(512),
                )),
            })
            .expect("push IR A");
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr {
                pair: Some(crate::clap::extensions::cabinet::CabSlotDsp::WavIr(
                    make_pair(1024),
                )),
            })
            .expect("push IR B");
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_restore(5))
            .expect("push restore");
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::Params(params_with_gate(-80.0)))
            .expect("push params");
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_clear_model_payload(9))
            .expect("push model envelope");

        test_util::assert_zero_alloc("swap-handler drain burst", || {
            for _ in 0..3 {
                run_drain(proc);
            }
        });

        // Every pushed payload was consumed across the three drains: IR A
        // superseded, IR B + restore + params + model envelope installed.
        assert_eq!(proc.cmd_drain.ring_occupied(), 0);
        assert!(!proc.cmd_drain.has_deferred());
        assert!(
            !shared
                .cold
                .rt_status
                .check_flag(RT_STATUS_SPSC_DRAIN_TRUNCATED)
        );
        assert_eq!(shared.cold.cmd_last_ack.load(Ordering::Acquire), 5);
        assert_eq!(
            shared.cold.last_applied_generation.load(Ordering::Relaxed),
            5
        );
        // Engine protocol preserves FIFO behind a parked structural head:
        // `Params(-80)` (seq 4) stays queued while the restore transaction
        // (seq 3) is parked in drain 1; in drain 2 the restore resolves first
        // (`-70`) and `Params(-80)` drains after it and wins.
        assert_eq!(proc.params.gate_threshold_db, -80.0);
        assert_eq!(
            shared.rt_to_ui.cabsim_tail_samples.load(Ordering::Relaxed),
            1024,
            "IR B (1024 samples) is the surviving cab-sim"
        );
        assert!(
            shared
                .cold
                .rt_status
                .structural_superseded_total
                .load(Ordering::Relaxed)
                >= 1,
            "IR A is coalesced away into the GC cascade"
        );
    }

    /// An idle callback (nothing installed or discarded) must not touch the
    /// ack: zero atomic load and zero `fetch_max` RMW on the hot path.
    #[test]
    fn test_idle_callback_leaves_ack_untouched() {
        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, _mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this
        // live plugin instance; the processor is stopped and driven exclusively
        // by this test, so the mutable borrow is unique and cannot outlive it.
        let proc = unsafe { &mut *proc_ptr };

        let before = shared.cold.cmd_last_ack.load(Ordering::Acquire);
        let (mut handler, mut gc) = command_swap_parts!(proc);
        assert_eq!(handler.resolved, 0, "fresh handler has nothing resolved");
        handler.after_drain(&mut gc);
        assert_eq!(
            shared.cold.cmd_last_ack.load(Ordering::Acquire),
            before,
            "an idle callback must leave cmd_last_ack unchanged"
        );
    }

    #[test]
    fn r1_swap_cascade_saturation_never_discards_under_backpressure() {
        use crate::clap::extensions::cabinet::{
            CabAssetKind, CabSlotDsp, build_cab_nam_slot_for_host,
        };
        use crate::clap::plugin::SlimmableRebuild;
        use crate::clap::plugin::command_scheduler::PushError;
        use crate::clap::plugin::retired_box::drain_retired_boxes;
        use crate::clap::processor::events::slimmable_swap_parts;
        use neural_amp_modeler_rs::common::spsc::{
            RT_STATUS_GC_OVERFLOW, RT_STATUS_GC_TIER3, drain_gc_channels,
        };
        use neural_amp_modeler_rs::loader::nam_json::model::LinearImplementation;
        use neural_amp_modeler_rs::models::StaticModel;
        use neural_amp_modeler_rs::models::linear::LinearModel;

        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (_started, shared, mt) = activate_plugin(&mut plugin_instance);
        let proc_ptr = audio_processor_ptr(&mut plugin_instance);
        // SAFETY: the processor pointer comes from the active wrapper of this live
        // plugin instance; the processor is stopped and driven exclusively by this
        // test, so the mutable borrow is unique and cannot outlive it.
        let proc = unsafe { &mut *proc_ptr };

        let make_linear = || {
            let m = LinearModel::new(vec![0.1, 0.2, 0.05], 0.0, LinearImplementation::Direct)
                .expect("linear model");
            Box::new(StaticModel::Linear(Box::new(m)))
        };
        let cab_raw = br#"{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":true},"weights":[1.0,0.0]}"#;
        let make_cab_nam = || {
            let (slot, _) = build_cab_nam_slot_for_host(
                CabAssetKind::NamModel,
                cab_raw,
                std::path::Path::new("cab.nam"),
                48_000,
                N,
            )
            .expect("cab nam slot");
            slot
        };
        let make_load_model = |generation: u64| ClapParamPayload::LoadModel {
            generation,
            model_l: Some(make_linear()),
            model_r: Some(make_linear()),
            new_resampler: Box::new(NamResampler::new(48_000, 48_000).expect("resampler")),
            new_stream: Box::new(StreamingResampleBuffer::new(48_000, 48_000, N).expect("stream")),
            model_rate: 48_000,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
            prewarm_cost_ns: None,
            sri_swap: None,
        };

        let mut next_gen = 1u64;
        // Saturate with off-RT GC drain suspended across bursts of dual-mono
        // LoadModel (4 GC items), dual-mono CabNam (3 GC items each),
        // LoadCabIr { pair: None } (retiring active CabNam = 3 GC items), and
        // SlimmableRebuild under the production backpressure guards.
        let mut saw_gc_backpressure = false;
        for round in 0..80u64 {
            if round % 3 == 0 {
                if let Err(err) = mt
                    .cmd_producer
                    .borrow_mut()
                    .try_push_command(ClapParamPayload::LoadCabIr { pair: None })
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
                if let Err(err) = mt
                    .cmd_producer
                    .borrow_mut()
                    .try_push_command(make_load_model(next_gen))
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
                next_gen += 1;
            } else if round % 3 == 1 {
                if let Err(err) = mt
                    .cmd_producer
                    .borrow_mut()
                    .try_push_command(make_load_model(next_gen))
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
                next_gen += 1;
                if let Err(err) =
                    mt.cmd_producer
                        .borrow_mut()
                        .try_push_command(ClapParamPayload::LoadCabIr {
                            pair: Some(make_cab_nam()),
                        })
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
                if let Err(err) =
                    mt.cmd_producer
                        .borrow_mut()
                        .try_push_command(ClapParamPayload::LoadCabIr {
                            pair: Some(CabSlotDsp::WavIr(make_pair(256))),
                        })
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
            } else {
                let txn = RestoreTxn {
                    generation: next_gen,
                    model: Some(crate::clap::plugin::LoadModelPayload {
                        generation: next_gen,
                        model_l: Some(make_linear()),
                        model_r: Some(make_linear()),
                        new_resampler: Box::new(
                            NamResampler::new(48_000, 48_000).expect("resampler"),
                        ),
                        new_stream: Box::new(
                            StreamingResampleBuffer::new(48_000, 48_000, N).expect("stream"),
                        ),
                        model_rate: 48_000,
                        input_mult_adj: 1.0,
                        output_mult_adj: 1.0,
                        cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(
                        ),
                        prewarm_cost_ns: None,
                        sri_swap: None,
                    }),
                    ir: Some(Some(make_cab_nam())),
                    params: RtProcessingParams::default(),
                    calibration: Default::default(),
                    gate_mode: Default::default(),
                    cab_bypass: false,
                    conditioning: None,
                };
                next_gen += 1;
                if let Err(err) = mt
                    .cmd_producer
                    .borrow_mut()
                    .try_push_command(ClapParamPayload::RestoreTxn(txn))
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
                if let Err(err) =
                    mt.cmd_producer
                        .borrow_mut()
                        .try_push_command(ClapParamPayload::SetOversample {
                            os_l: Box::new(
                                OversampleEngine::new(OversampleFactor::Off, MAX_RESAMP_BUF)
                                    .expect("os L"),
                            ),
                            os_r: Box::new(
                                OversampleEngine::new(OversampleFactor::Off, MAX_RESAMP_BUF)
                                    .expect("os R"),
                            ),
                            sri: None,
                        })
                {
                    saw_gc_backpressure |= err.0 == PushError::GcSaturated;
                }
            }

            let _ = mt.try_push_slimmable_with_backpressure(Box::new(SlimmableRebuild {
                request_id: round + 1,
                generation: next_gen.saturating_sub(1),
                model: Some(make_linear()),
                model_r: Some(make_linear()),
                sri_l: None,
                sri_r: None,
            }));

            if round % 2 == 1 {
                for _ in 0..8 {
                    run_drain(proc);
                    let (mut slim_handler, mut slim_gc) = slimmable_swap_parts!(proc);
                    let mut slim_budget = SwapBudget::new(1);
                    proc.slimmable_drain
                        .drain(&mut slim_handler, &mut slim_budget, &mut slim_gc);
                }
            }
        }

        assert!(
            saw_gc_backpressure,
            "R1: saturation burst must genuinely reach GcSaturated backpressure"
        );
        assert!(
            shared.cold.rt_status.check_flag(RT_STATUS_GC_TIER3),
            "R1: saturation burst must exercise Tier-3 GcOverflowBuffer"
        );
        assert_eq!(
            shared.cold.gc_overflow.discarded_total(),
            0,
            "R1: gc_cascade must never hit a full GcOverflowBuffer under control backpressure"
        );
        assert_eq!(
            shared.cold.gc_overflow.overwritten_total(),
            0,
            "R1: GcOverflowBuffer must never overwrite undrained slots"
        );
        assert!(
            !shared.cold.rt_status.check_flag(RT_STATUS_GC_OVERFLOW),
            "R1: RT_STATUS_GC_OVERFLOW must remain clear under control backpressure"
        );
        assert_eq!(
            shared.cold.box_overflow.discarded_total(),
            0,
            "R1: RetiredBoxOverflow must never discard shells under control backpressure"
        );

        let mut rt_lot: [Option<GcItem>; 16] = Default::default();
        let drained_gc = drain_gc_channels(
            &mut mt.gc_rx.borrow_mut(),
            &shared.cold.gc_overflow,
            &mut rt_lot,
            &shared.cold.rt_status,
        );
        assert!(drained_gc > 48, "expected full Tier1+Tier2+Tier3 GC drain");
        let mut box_lot = [const { None }; 16];
        let _ = drain_retired_boxes(
            &mut mt.box_gc_rx.borrow_mut(),
            &shared.cold.box_overflow,
            &mut box_lot,
        );

        // Recovery: after off-RT drain, swaps succeed again without discards.
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_load_model(next_gen))
            .expect("R1: swap must recover after off-RT GC drain");
        run_drain(proc);
        assert_eq!(shared.cold.gc_overflow.discarded_total(), 0);
    }

    #[test]
    fn t1_2_cab_1to2_and_sri_swap_stale_and_off_rt_retirement() {
        use crate::clap::extensions::cabinet::{
            CabAssetKind, CabSlotDsp, build_cab_nam_slot_for_host,
        };
        use crate::clap::plugin::retired_box::RetiredBox;
        use neural_amp_modeler_rs::common::spsc::{
            RT_STATUS_STRUCTURAL_SUPERSEDED, drain_gc_channels,
        };
        use neural_amp_modeler_rs::dsp::oversample::{SriBankPair, SriModelBank};
        use neural_amp_modeler_rs::loader::nam_json::NamModelData;

        let cab_1x2_96k = br#"{
            "version":"0.6.0",
            "architecture":"Linear",
            "sample_rate":96000,
            "config":{"receptive_field":1,"bias":false,"in_channels":1,"out_channels":2},
            "weights":[0.6, -0.3]
        }"#;
        let model_path = crate::clap::test_util::model_path("lstm.nam");
        assert!(
            model_path.exists(),
            "lstm.nam fixture required for real SRI banks"
        );
        let model_json = std::fs::read_to_string(&model_path).expect("read lstm.nam");
        let model_data: NamModelData =
            serde_json::from_str(&model_json).expect("parse lstm.nam NamModelData");

        let make_cab = || -> CabSlotDsp {
            build_cab_nam_slot_for_host(
                CabAssetKind::NamModel,
                cab_1x2_96k,
                std::path::Path::new("cab_1x2_96k.nam"),
                48_000,
                N,
            )
            .expect("build 1->2 96 kHz cab")
            .0
        };
        let make_sri = |generation: u64| -> Box<Option<SriBankPair>> {
            let l = Box::new(
                SriModelBank::from_config(&model_data, OversampleFactor::X2, MAX_RESAMP_BUF)
                    .expect("build SRI bank L"),
            );
            let r = Some(Box::new(
                SriModelBank::from_config(&model_data, OversampleFactor::X2, MAX_RESAMP_BUF)
                    .expect("build SRI bank R"),
            ));
            Box::new(Some(SriBankPair { generation, l, r }))
        };

        let (_entry, _host_info, mut plugin_instance) = test_util::make_test_plugin();
        let (mut started, shared, mt) = activate_plugin(&mut plugin_instance);

        let cab1 = make_cab();
        let cab2 = make_cab();
        let cab_stale = make_cab();
        let sri_gen2 = make_sri(2);
        let sri_stale = make_sri(1);
        let sri_gen3 = make_sri(3);
        let make_os_cmd = |sri| ClapParamPayload::SetOversample {
            os_l: Box::new(OversampleEngine::new(OversampleFactor::X2, MAX_RESAMP_BUF).unwrap()),
            os_r: Box::new(OversampleEngine::new(OversampleFactor::X2, MAX_RESAMP_BUF).unwrap()),
            sri: Some(sri),
        };

        // Pre-fill stereo input before arming heap-audit tracking.
        let mut in_l: Vec<f32> = (0..N)
            .map(|i| 0.4 * (2.0 * std::f32::consts::PI * 220.0 * (i as f32) / 48_000.0).sin())
            .collect();
        let mut in_r: Vec<f32> = (0..N)
            .map(|i| -0.25 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 48_000.0).cos())
            .collect();
        let (mut out_l, mut out_r) = (vec![0.0f32; N], vec![0.0f32; N]);
        let mut in_ports = AudioPorts::with_capacity(2, 1);
        let mut out_ports = AudioPorts::with_capacity(2, 1);
        let ev_buf = EventBuffer::new();
        let in_ev = InputEvents::from_buffer(&ev_buf);
        let mut out_ev = OutputEvents::void();

        let mut step_audio_audited = |proc: &mut StartedPluginAudioProcessor<_>,
                                      il: &mut [f32],
                                      ir: &mut [f32],
                                      ol: &mut [f32],
                                      or: &mut [f32],
                                      label: &str| {
            let _ = label;
            let mut in_ch = [il, ir];
            let in_audio = in_ports.with_input_buffers([AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_input_only(
                    in_ch.iter_mut().map(InputChannel::constant),
                ),
            }]);
            let out_ch = [ol, or];
            let mut out_audio = out_ports.with_output_buffers([AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
            }]);
            #[cfg(feature = "heap-audit")]
            let _audit = neural_amp_modeler_rs::common::alloc_audit::TrackingGuard::new();
            let _ = proc.process(&in_audio, &mut out_audio, &in_ev, &mut out_ev, None, None);
            #[cfg(feature = "heap-audit")]
            {
                use neural_amp_modeler_rs::common::alloc_audit::{
                    get_alloc_count, get_dealloc_count, get_realloc_count,
                };
                assert_eq!(
                    get_alloc_count() + get_dealloc_count() + get_realloc_count(),
                    0,
                    "{label}: RT callback must perform zero heap ops"
                );
            }
        };

        // Disable cab bypass so the 1->2 cabinet processes real stereo audio.
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::CabBypass(false))
            .expect("unbypass cab");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "unbypass cab",
        );

        // 1. Install 1->2 cab (96 kHz) and verify distinct non-silent L/R audio.
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr { pair: Some(cab1) })
            .expect("push cab1");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "install cab1",
        );
        // Pump a couple blocks so the streaming resampler primes past startup latency.
        for _ in 0..4 {
            step_audio_audited(
                &mut started,
                &mut in_l,
                &mut in_r,
                &mut out_l,
                &mut out_r,
                "cab1 steady",
            );
        }
        assert!(
            out_l.iter().chain(out_r.iter()).all(|v| v.is_finite()),
            "cab1 stereo output must be finite"
        );
        let lr_diff = out_l
            .iter()
            .zip(&out_r)
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(
            lr_diff > 1e-3,
            "cab1 1->2 stereo output must produce distinct L/R (diff={lr_diff})"
        );
        let cab_gen = shared.cold.cab_nam_rebuild_req.load(Ordering::Acquire) >> 1;

        // 2. Install fresh SRI pair (gen 2).
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_os_cmd(sri_gen2))
            .expect("push sri gen 2");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "install sri gen 2",
        );

        // 3. Push stale SRI pair (gen 1 <= 2).
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_os_cmd(sri_stale))
            .expect("push stale sri gen 1");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "reject stale sri gen 1",
        );

        // 4. Replace active SRI (gen 3 > 2).
        mt.cmd_producer
            .borrow_mut()
            .push_command(make_os_cmd(sri_gen3))
            .expect("push sri gen 3");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "replace sri gen 3",
        );

        // 5. Rebuild cab (matching gen) and reject stale cab rebuild.
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::RebuildCabNam {
                generation: cab_gen,
                slot: cab2,
            })
            .expect("push cab2 rebuild");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "rebuild cab2",
        );

        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::RebuildCabNam {
                generation: cab_gen.wrapping_add(999),
                slot: cab_stale,
            })
            .expect("push stale cab rebuild");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "reject stale cab",
        );

        // 6. Clear cab so the active 1->2 CabMixBuf retires off-RT.
        mt.cmd_producer
            .borrow_mut()
            .push_command(ClapParamPayload::LoadCabIr { pair: None })
            .expect("clear cab");
        step_audio_audited(
            &mut started,
            &mut in_l,
            &mut in_r,
            &mut out_l,
            &mut out_r,
            "clear cab",
        );

        assert!(
            shared
                .cold
                .rt_status
                .check_flag(RT_STATUS_STRUCTURAL_SUPERSEDED),
            "stale SRI generation must raise RT_STATUS_STRUCTURAL_SUPERSEDED"
        );
        assert!(
            shared
                .cold
                .cab_nam_stale_discarded_total
                .load(Ordering::Relaxed)
                >= 1,
            "stale cab rebuild must increment cab_nam_stale_discarded_total"
        );

        // Count retired shells explicitly before teardown drains them.
        let mut saw_cab_mix = 0usize;
        let mut saw_sri_env = 0usize;
        {
            let mut rx = mt.box_gc_rx.borrow_mut();
            while let Ok(item) = rx.pop() {
                match item {
                    RetiredBox::CabMixBuf(_) => saw_cab_mix += 1,
                    RetiredBox::SriEnvelope(_) => saw_sri_env += 1,
                    _ => {}
                }
                drop(item);
            }
        }
        assert_eq!(
            saw_cab_mix, 3,
            "all 3 1->2 cab mix buffers must retire off-RT"
        );
        assert_eq!(saw_sri_env, 3, "all 3 SRI envelopes must retire off-RT");

        let mut rt_lot: [Option<GcItem>; 16] = Default::default();
        let drained_gc = drain_gc_channels(
            &mut mt.gc_rx.borrow_mut(),
            &shared.cold.gc_overflow,
            &mut rt_lot,
            &shared.cold.rt_status,
        );
        // 3 cabs * 3 (model_l + stream; 1->2 has no model_r -> 2 each = 6) +
        // 3 OS swaps * (os_l + os_r) = 6 + stale/replaced SRI banks (4) = 16 items.
        assert!(
            drained_gc >= 12,
            "expected retired cab models/streams and SRI banks on GC ring, got {drained_gc}"
        );
        assert_eq!(shared.cold.gc_overflow.discarded_total(), 0);
        assert_eq!(shared.cold.box_overflow.discarded_total(), 0);

        plugin_instance.deactivate(started.stop_processing());
        let mut empty_lot: [Option<GcItem>; 16] = Default::default();
        mt.drain_gc_final(&mut empty_lot);
        let mut empty_box_lot: [Option<RetiredBox>; 16] = Default::default();
        mt.drain_retired_boxes_final(&mut empty_box_lot);
    }
}
