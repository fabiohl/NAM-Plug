// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Test-only loader hooks.
//!
//! Hooks are keyed by the load scope (plugin instance) **and** the exact model
//! path they target. Two live instances loading the same path therefore own
//! independent hooks instead of replacing each other; the loader scope is
//! published by the same `scope_instance` guard used for diagnostics, both for
//! the off-thread worker and the synchronous main-thread path.
//!
//! A wildcard registration (no scope) is kept for legacy tests that use a
//! unique path and do not care which instance observes it. A hook is consumed
//! by the first matching load, which keeps a panicking hook from lingering into
//! a later load.

use std::path::{Path, PathBuf};

#[cfg(test)]
type TestMidLoadHook = Box<dyn Fn(&Path) + Send + 'static>;

#[cfg(test)]
struct TestMidLoadHookEntry {
    scope: Option<u64>,
    path: PathBuf,
    hook: TestMidLoadHook,
}

#[cfg(test)]
static TEST_MID_LOAD_HOOKS: std::sync::Mutex<Vec<TestMidLoadHookEntry>> =
    std::sync::Mutex::new(Vec::new());

/// Registers a path-scoped (wildcard) hook. Kept for legacy tests with unique
/// paths; prefer [`set_test_mid_load_hook_for_instance`] when the same path may
/// be loaded by more than one live instance.
#[cfg(test)]
pub(crate) fn set_test_mid_load_hook<F: Fn(&Path) + Send + 'static>(target: &Path, f: F) {
    register(None, target, f);
}

/// Registers a hook scoped to one plugin instance, so concurrent loads of the
/// same path on different instances receive their own injection.
#[cfg(test)]
pub(crate) fn set_test_mid_load_hook_for_instance<F: Fn(&Path) + Send + 'static>(
    instance_id: u64,
    target: &Path,
    f: F,
) {
    register(Some(instance_id), target, f);
}

#[cfg(test)]
fn register<F: Fn(&Path) + Send + 'static>(scope: Option<u64>, target: &Path, f: F) {
    let mut hooks = TEST_MID_LOAD_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hooks.retain(|entry| !(entry.scope == scope && entry.path == target));
    hooks.push(TestMidLoadHookEntry {
        scope,
        path: target.to_path_buf(),
        hook: Box::new(f),
    });
}

#[cfg(test)]
pub(crate) fn clear_test_mid_load_hook(target: &Path) {
    let mut hooks = TEST_MID_LOAD_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hooks.retain(|entry| entry.path != target);
}

/// Clears only the hook registered for one instance + path pair.
#[cfg(test)]
pub(crate) fn clear_test_mid_load_hook_for_instance(instance_id: u64, target: &Path) {
    let mut hooks = TEST_MID_LOAD_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hooks.retain(|entry| !(entry.scope == Some(instance_id) && entry.path == target));
}

#[cfg(test)]
pub(crate) fn run_test_mid_load_hook(path: &Path) {
    let scope = neural_amp_modeler_rs::common::diagnostics::current_instance_id();
    let entry = {
        let mut hooks = TEST_MID_LOAD_HOOKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Exact instance scope wins over a legacy wildcard registration for the
        // same path, so a scoped test is never hijacked by another test's hook.
        let exact = scope.and_then(|id| {
            hooks
                .iter()
                .position(|entry| entry.scope == Some(id) && entry.path == path)
        });
        let index = exact.or_else(|| {
            hooks
                .iter()
                .position(|entry| entry.scope.is_none() && entry.path == path)
        });
        match index {
            Some(index) => hooks.swap_remove(index),
            None => return,
        }
    };
    // The hook runs outside the registry lock so a stalled hook never blocks
    // another path's load. It is already removed, so a panic cannot leave it
    // installed for a later load.
    let hook_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (entry.hook)(path);
    }));
    if let Err(payload) = hook_res {
        std::panic::resume_unwind(payload);
    }
}
