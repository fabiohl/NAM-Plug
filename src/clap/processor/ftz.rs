// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! RAII guard asserting DAZ/FTZ denormal flushing for real-time audio scopes.

/// RAII guard that asserts DAZ/FTZ denormal flushing for the scope and
/// restores the host's floating-point control register on drop.
///
/// On `x86_64`, reads the calling thread's MXCSR (`stmxcsr`), sets the DAZ
/// (bit 6, `0x0040`) and FTZ (bit 15, `0x8000`) control bits, and writes the
/// result back (`ldmxcsr`). On `aarch64`, reads `FPCR` (`mrs fpcr`), sets `FZ`
/// (bit 24, `1 << 24`), and writes it back (`msr fpcr`). On drop, restores the
/// saved register value verbatim so no FTZ/DAZ state ever leaks to the host.
/// When the host already asserts the bits, the register is neither written on
/// entry nor on drop: the steady-state `process()` path costs one read.
/// Stack-only (`u32` on `x86_64`, `u64` on `aarch64`), no allocation, no log,
/// no lock — safe on the audio thread. `Drop` never panics, hence `Drop`-safe
/// on the `catch_unwind` panic path as well.
///
/// The guard owns the steady-state FTZ/DAZ invariant per `process()` block,
/// replacing the former periodic reassertion every 1024 blocks
/// (`cycles_since_telemetry & 0x3FF`). The one-shot
/// [`NamClapProcessor::apply_rt_thread_setup`](crate::clap::processor::NamClapProcessor::apply_rt_thread_setup)
/// still applies DAZ/FTZ in `start_processing()` (thread-sticky setup outside any block);
/// the guard reasserts it on every block and guarantees restoration on return.
///
/// On other architectures this is a zero-sized no-op.
#[must_use]
pub(crate) struct FtzDazGuard {
    #[cfg(target_arch = "x86_64")]
    saved: u32,
    #[cfg(target_arch = "aarch64")]
    saved: u64,
    /// `false` when the host already asserted the bits, so `Drop` leaves the register untouched.
    changed: bool,
}

impl FtzDazGuard {
    /// Asserts DAZ/FTZ on the calling thread, saving the previous control register.
    #[inline(always)]
    pub(crate) fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            const DAZ_FTZ: u32 = 0x8040;
            let mut saved: u32 = 0;
            // SAFETY: `stmxcsr` stores the calling thread's MXCSR into an aligned
            // stack-local `u32`; unconditionally safe on x86-64 (SSE2 is part of
            // the x86-64-v3 baseline).
            unsafe {
                core::arch::asm!("stmxcsr [{0}]", in(reg) &mut saved);
            }
            if saved & DAZ_FTZ == DAZ_FTZ {
                return Self {
                    saved,
                    changed: false,
                };
            }
            let next = saved | DAZ_FTZ;
            // SAFETY: `ldmxcsr` from a stack-local `u32` derived from a previously
            // read MXCSR with only the valid DAZ (bit 6) and FTZ (bit 15) flags added.
            unsafe {
                core::arch::asm!("ldmxcsr [{0}]", in(reg) &next);
            }
            Self {
                saved,
                changed: true,
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            const FZ: u64 = 1u64 << 24;
            let saved: u64;
            // SAFETY: `mrs fpcr` is unprivileged on AArch64, touches no process
            // memory, and only reads the calling thread's FP control state.
            unsafe {
                core::arch::asm!(
                    "mrs {0}, fpcr",
                    out(reg) saved,
                    options(nomem, nostack, preserves_flags),
                );
            }
            if saved & FZ == FZ {
                return Self {
                    saved,
                    changed: false,
                };
            }
            let next = saved | FZ;
            // SAFETY: `msr fpcr` writes only the thread-local FP control state with
            // bit 24 (`FZ`) added to the value just read. `nomem` is deliberately
            // omitted so the compiler cannot reorder FP arithmetic across the
            // control-register change.
            unsafe {
                core::arch::asm!(
                    "msr fpcr, {0}",
                    in(reg) next,
                    options(nostack, preserves_flags),
                );
            }
            Self {
                saved,
                changed: true,
            }
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            Self { changed: false }
        }
    }
}

impl Drop for FtzDazGuard {
    /// Restores the floating-point control register saved at construction. Never panics.
    #[inline(always)]
    fn drop(&mut self) {
        if !self.changed {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: restoring a previously read MXCSR value via `ldmxcsr` is always
            // safe on x86-64.
            unsafe {
                core::arch::asm!("ldmxcsr [{0}]", in(reg) &self.saved);
            }
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: restoring a previously read FPCR value via `msr fpcr` is always
            // safe on AArch64; `nomem` is omitted for the same ordering reason as `new`.
            unsafe {
                core::arch::asm!(
                    "msr fpcr, {0}",
                    in(reg) self.saved,
                    options(nostack, preserves_flags),
                );
            }
        }
    }
}
