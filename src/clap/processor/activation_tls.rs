// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! RAII scope for the thread-local activation precision of one processor entry point.

use neural_amp_modeler_rs::math::activations::{
    ActivationPrecision, clear_activation_tls, set_activation_tls,
    thread_local_activation_precision,
};

/// Scopes the calling thread's activation-precision slot to one processor entry point.
///
/// The slot belongs to the thread, not to the instance: a value left behind by one
/// instance would select its precision for the next instance that runs on the same
/// thread. Entering stores the prior slot value and installs the requested mode;
/// dropping restores that prior value verbatim, including `None`, so nested scopes
/// and unwinding paths leave the thread as they found it. `Drop` never panics and
/// performs no allocation.
#[must_use]
pub(crate) struct ActivationTlsGuard {
    saved: Option<ActivationPrecision>,
}

impl ActivationTlsGuard {
    /// Installs `mode` for the calling thread, remembering the previous slot value.
    #[inline(always)]
    pub(crate) fn enter(mode: ActivationPrecision) -> Self {
        let saved = thread_local_activation_precision();
        set_activation_tls(mode);
        Self { saved }
    }
}

impl Drop for ActivationTlsGuard {
    #[inline(always)]
    fn drop(&mut self) {
        match self.saved {
            Some(mode) => set_activation_tls(mode),
            None => clear_activation_tls(),
        }
    }
}
