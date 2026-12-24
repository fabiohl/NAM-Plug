// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! `FtzDazGuard` per-block MXCSR preservation tests.
//!
//! Validates the RAII guard that owns the steady-state FTZ/DAZ invariant on
//! every `process()` block:
//!
//! * Unit roundtrip: the guard asserts DAZ+FTZ while alive and restores the
//!   host's MXCSR verbatim on drop — including when the scope unwinds.
//! * Host preservation: `process()` never leaks FTZ/DAZ to the host, on every
//!   block (1050 consecutive blocks, past the former 1024-block reassertion
//!   window of `cycles_since_telemetry & 0x3FF`).
//! * Panic path: the MXCSR is still restored when the DSP unwinds through
//!   `catch_unwind` (`Drop` never panics, so restoration provably precedes
//!   the poisoning latch).
//! * Numerical stability: the guard changes no DSP bit — the same input
//!   processed across guard instantiations (separated by `reset()`) is
//!   bit-identical, and subnormal inputs stay finite.
//! * RT-safety: a guarded block performs zero heap allocations.

#[cfg(test)]
mod tests {
    use crate::clap::test_util::{self, StereoTestBuffers};
    use clack_host::prelude::*;

    #[cfg(target_arch = "x86_64")]
    type FpCtrl = u32;
    #[cfg(target_arch = "aarch64")]
    type FpCtrl = u64;

    /// DAZ (bit 6) | FTZ (bit 15) MXCSR bits on x86_64; FPCR.FZ (bit 24) on aarch64.
    #[cfg(target_arch = "x86_64")]
    const FP_DENORMAL_MASK: FpCtrl = 0x8040;
    #[cfg(target_arch = "aarch64")]
    const FP_DENORMAL_MASK: FpCtrl = 1 << 24;

    /// Reads the calling thread's floating-point control register (`MXCSR` or `FPCR`).
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn read_fp_ctrl() -> FpCtrl {
        #[cfg(target_arch = "x86_64")]
        {
            let mut mxcsr: u32 = 0;
            // SAFETY: `stmxcsr` stores into the aligned stack local; SSE2 is part
            // of the x86-64-v3 baseline of this project.
            unsafe {
                core::arch::asm!("stmxcsr [{0}]", in(reg) &mut mxcsr);
            }
            mxcsr
        }
        #[cfg(target_arch = "aarch64")]
        {
            let fpcr: u64;
            // SAFETY: `mrs fpcr` is unprivileged on AArch64 and thread-local.
            unsafe {
                core::arch::asm!(
                    "mrs {0}, fpcr",
                    out(reg) fpcr,
                    options(nomem, nostack, preserves_flags),
                );
            }
            fpcr
        }
    }

    /// Writes the calling thread's floating-point control register (`MXCSR` or `FPCR`).
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn write_fp_ctrl(val: FpCtrl) {
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: `ldmxcsr` from a stack-local `u32` previously read via
            // `stmxcsr` (or derived from it by clearing valid control flags) is
            // unconditionally safe on x86-64.
            unsafe {
                core::arch::asm!("ldmxcsr [{0}]", in(reg) &val);
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: `msr fpcr` with a value previously read from `fpcr` (or
            // derived by clearing bit 24) is unprivileged and thread-local.
            unsafe {
                core::arch::asm!(
                    "msr fpcr, {0}",
                    in(reg) val,
                    options(nomem, nostack, preserves_flags),
                );
            }
        }
    }

    fn audio_config_64() -> PluginAudioConfiguration {
        PluginAudioConfiguration {
            sample_rate: 48000.0,
            min_frames_count: 64,
            max_frames_count: 64,
        }
    }

    /// Processes one stereo block, propagating the CLAP result so panic-path
    /// tests can observe `Err` without the harness panicking.
    fn process_one(
        started: &mut StartedPluginAudioProcessor<test_util::TestHost>,
        bufs: &mut StereoTestBuffers,
    ) -> Result<ProcessStatus, PluginInstanceError> {
        let mut input_channels = [bufs.in_l.as_mut_slice(), bufs.in_r.as_mut_slice()];
        let input_audio = bufs.input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_channels.iter_mut().map(InputChannel::constant),
            ),
        }]);
        let output_channels = [bufs.out_l.as_mut_slice(), bufs.out_r.as_mut_slice()];
        let mut output_audio = bufs.output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
        }]);
        let mut output_events = OutputEvents::from_buffer(&mut bufs.output_events_buffer);
        started.process(
            &input_audio,
            &mut output_audio,
            &InputEvents::empty(),
            &mut output_events,
            None,
            None,
        )
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn ensure_isolated_crash_dir() {
        if std::env::var_os("NAM_CRASH_DIR").is_none() {
            let temp_dir = std::env::temp_dir().join("nam_plug_test_crashes");
            let _ = std::fs::create_dir_all(&temp_dir);
            // SAFETY: test-only env setup before any audio thread spawns.
            unsafe {
                std::env::set_var("NAM_CRASH_DIR", temp_dir.as_os_str());
            }
        }
    }

    /// Unit no-op: a register already asserting FTZ/DAZ stays bit-identical through the guard.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn test_ftz_daz_guard_noop_when_host_already_asserted() {
        let before = read_fp_ctrl() | FP_DENORMAL_MASK;
        write_fp_ctrl(before);

        {
            let _guard = super::super::FtzDazGuard::new();
            assert_eq!(
                read_fp_ctrl() & FP_DENORMAL_MASK,
                FP_DENORMAL_MASK,
                "guard must keep denormal flushing asserted"
            );
        }

        assert_eq!(
            read_fp_ctrl(),
            before,
            "guard must leave an already-asserted register untouched"
        );
        write_fp_ctrl(before);
    }

    /// Unit roundtrip: bits asserted while alive, host value restored verbatim.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn test_ftz_daz_guard_roundtrip_sets_and_restores() {
        let before = read_fp_ctrl();
        let cleared = before & !FP_DENORMAL_MASK;
        write_fp_ctrl(cleared);
        assert_eq!(read_fp_ctrl() & FP_DENORMAL_MASK, 0);

        {
            let _guard = super::super::FtzDazGuard::new();
            assert_eq!(
                read_fp_ctrl() & FP_DENORMAL_MASK,
                FP_DENORMAL_MASK,
                "guard must assert denormal flushing while alive"
            );
            assert_eq!(
                read_fp_ctrl() & !FP_DENORMAL_MASK,
                cleared & !FP_DENORMAL_MASK,
                "guard must preserve every other FP control bit"
            );
        }

        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "guard must restore the host FP control register verbatim on drop"
        );
        write_fp_ctrl(before);
    }

    /// Unit unwind: `Drop` runs (and restores) when the scope panics.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn test_ftz_daz_guard_restores_on_unwind() {
        ensure_isolated_crash_dir();
        let before = read_fp_ctrl();
        let cleared = before & !FP_DENORMAL_MASK;
        write_fp_ctrl(cleared);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = super::super::FtzDazGuard::new();
            assert_eq!(read_fp_ctrl() & FP_DENORMAL_MASK, FP_DENORMAL_MASK);
            panic!("intentional unwind through FtzDazGuard");
        }));
        assert!(result.is_err(), "inner scope must have panicked");

        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "guard Drop must restore FP control register during unwinding"
        );
        write_fp_ctrl(before);
    }

    /// Host preservation on every block, past the old 1024-block window: no
    /// FTZ/DAZ state may ever leak to the host, whatever the host had set.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn test_process_preserves_host_mxcsr_every_block() {
        use std::sync::atomic::Ordering;

        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap();
        let _ = Ordering::Relaxed;
        let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
        let stopped = instance
            .activate(|_, _| (), audio_config_64())
            .expect("activate");
        let mut started = stopped.start_processing().expect("start_processing");

        let mut bufs = StereoTestBuffers::new(64, 0.25, -0.25);
        // Warm-up: first-view port construction + one-shot thread setup settle
        // outside the measured window.
        for _ in 0..4 {
            process_one(&mut started, &mut bufs).expect("warm-up process");
        }

        // Host ships FP control register with FTZ/DAZ clear — the guard must
        // reassert them per block for the DSP yet hand the thread back untouched.
        let host_before = read_fp_ctrl();
        let cleared = host_before & !FP_DENORMAL_MASK;
        write_fp_ctrl(cleared);

        for i in 0..1050 {
            process_one(&mut started, &mut bufs).expect("process");
            assert_eq!(
                read_fp_ctrl(),
                cleared,
                "host FP control register must be preserved after block {i} (no FTZ/DAZ leak)"
            );
        }
        assert!(
            bufs.out_l.iter().all(|s| s.is_finite()) && bufs.out_r.iter().all(|s| s.is_finite()),
            "output must stay finite across the 1050-block run"
        );

        // Guarded blocks allocate nothing on the audio thread (stack register
        // save only — the static RT-alloc scan covers the rest structurally).
        test_util::assert_zero_alloc("FtzDazGuard process() block", || {
            process_one(&mut started, &mut bufs).expect("audited process");
        });
        assert_eq!(read_fp_ctrl(), cleared);

        write_fp_ctrl(host_before);
    }

    /// Panic path: FP control restored even when the DSP unwinds, and the
    /// poisoned fast path (no guard) likewise leaves the host register untouched.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn test_process_restores_host_mxcsr_on_panic_path() {
        use std::sync::atomic::Ordering;

        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ensure_isolated_crash_dir();
        let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
        let shared_ptr = test_util::extract_shared(&mut instance);
        // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
        let shared = unsafe { &*shared_ptr };
        let stopped = instance
            .activate(|_, _| (), audio_config_64())
            .expect("activate");
        let mut started = stopped.start_processing().expect("start_processing");

        let mut bufs = StereoTestBuffers::new(64, 0.25, -0.25);
        process_one(&mut started, &mut bufs).expect("warm-up process");

        let host_before = read_fp_ctrl();
        let cleared = host_before & !FP_DENORMAL_MASK;
        write_fp_ctrl(cleared);

        shared
            .cold
            .test_panic_injection
            .store(true, Ordering::Relaxed);
        let res = process_one(&mut started, &mut bufs);
        assert!(res.is_err(), "injected panic must surface as Err");
        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "FP control register must be restored even when the DSP panics"
        );
        assert!(
            shared
                .cold
                .rt_status
                .check_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_PROCESSOR_POISONED),
            "panic must latch the poisoned state"
        );

        // Poisoned fast path returns before the guard: host FP control trivially kept.
        let res2 = process_one(&mut started, &mut bufs);
        assert!(res2.is_ok());
        assert_eq!(read_fp_ctrl(), cleared);

        write_fp_ctrl(host_before);
    }

    /// Numerical stability: the guard changes no DSP bit. The same input —
    /// including subnormal samples — processed across separate guard
    /// instantiations (split by `reset()`) is bit-identical and finite.
    #[test]
    fn test_ftz_guard_preserves_bit_identical_output() {
        let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
        let stopped = instance
            .activate(|_, _| (), audio_config_64())
            .expect("activate");
        let mut started = stopped.start_processing().expect("start_processing");

        let mut bufs = StereoTestBuffers::new(64, 0.25, -0.25);
        // Subnormal tail: exercises the FTZ path deterministically.
        bufs.in_l[0] = 1e-30;
        bufs.in_l[1] = -1e-30;
        bufs.in_r[0] = 1e-30;

        process_one(&mut started, &mut bufs).expect("first process");
        let first_l = bufs.out_l.clone();
        let first_r = bufs.out_r.clone();
        assert!(
            first_l.iter().all(|s| s.is_finite()) && first_r.iter().all(|s| s.is_finite()),
            "output with subnormal input must stay finite"
        );

        started.reset();
        process_one(&mut started, &mut bufs).expect("second process");

        assert_eq!(
            bufs.out_l, first_l,
            "output L must be bit-identical across FtzDazGuard instantiations"
        );
        assert_eq!(
            bufs.out_r, first_r,
            "output R must be bit-identical across FtzDazGuard instantiations"
        );
    }

    /// Lifecycle: start, process, reset and stop each hand the host's FP control
    /// register back unchanged; FTZ/DAZ exists only inside a block's guard.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn test_start_process_reset_stop_leave_host_fp_control_untouched() {
        let _test_guard = crate::clap::processor::processor_poisoning_test::TEST_MUTEX
            .lock()
            .unwrap();
        let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
        let host_before = read_fp_ctrl();
        let cleared = host_before & !FP_DENORMAL_MASK;
        write_fp_ctrl(cleared);

        let stopped = instance
            .activate(|_, _| (), audio_config_64())
            .expect("activate");
        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "activate must not touch FP control"
        );

        let mut started = stopped.start_processing().expect("start_processing");
        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "start_processing must restore the host FP control register"
        );

        let mut bufs = StereoTestBuffers::new(64, 0.25, -0.25);
        process_one(&mut started, &mut bufs).expect("process");
        assert_eq!(read_fp_ctrl(), cleared, "process must restore FP control");

        started.reset();
        assert_eq!(read_fp_ctrl(), cleared, "reset must restore FP control");
        process_one(&mut started, &mut bufs).expect("process after reset");
        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "post-reset process must restore FP control"
        );

        let stopped = started.stop_processing();
        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "stop_processing must not touch FP control"
        );
        instance.deactivate(stopped);
        assert_eq!(
            read_fp_ctrl(),
            cleared,
            "deactivate must not touch FP control"
        );

        write_fp_ctrl(host_before);
    }
}
