// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Test-only loader hooks.
//!
//! Hooks are keyed by the exact model path they target, so a load only ever
//! observes the hook registered for its own path. There is no process-global
//! slot shared between instances: concurrent tests (and concurrent plugin
//! instances) cannot receive each other's injection even when they overlap in
//! time. A hook is consumed by the first matching load, which keeps a
//! panicking hook from lingering into a later load.

use std::path::{Path, PathBuf};

#[cfg(test)]
type TestMidLoadHook = Box<dyn Fn(&Path) + Send + 'static>;

#[cfg(test)]
struct TestMidLoadHookEntry {
    path: PathBuf,
    hook: TestMidLoadHook,
}

#[cfg(test)]
static TEST_MID_LOAD_HOOKS: std::sync::Mutex<Vec<TestMidLoadHookEntry>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn set_test_mid_load_hook<F: Fn(&Path) + Send + 'static>(target: &Path, f: F) {
    let mut hooks = TEST_MID_LOAD_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hooks.retain(|entry| entry.path != target);
    hooks.push(TestMidLoadHookEntry {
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

#[cfg(test)]
pub(crate) fn run_test_mid_load_hook(path: &Path) {
    let entry = {
        let mut hooks = TEST_MID_LOAD_HOOKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match hooks.iter().position(|entry| entry.path == path) {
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
