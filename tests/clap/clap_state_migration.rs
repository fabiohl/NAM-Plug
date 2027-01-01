// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use clack_extensions::params::PluginParams;
use clack_extensions::state::PluginState;
use clack_host::prelude::*;
use nam_plug::clap::extensions::params::{
    PARAM_ACTIVE_MODEL, PARAM_BYPASS, PARAM_GATE_THRESH, PARAM_INPUT_GAIN, PARAM_OUTPUT_GAIN,
};

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

struct TestHostShared {
    restart_was_called: Arc<AtomicBool>,
}
impl<'a> SharedHandler<'a> for TestHostShared {
    fn request_restart(&self) {
        self.restart_was_called
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

struct TestHost;
impl HostHandlers for TestHost {
    type Shared<'a> = TestHostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

/// Creates a plugin instance by loading the freshly built `.so`.
/// Uses `artifact_validator` to resolve the artifact and record its SHA256.
fn create_plugin_instance() -> PluginInstance<TestHost> {
    let artifact = super::artifact_validator::TestedArtifact::resolve_and_hash();

    // SAFETY: `PluginEntry::load` dynamically loads the just-built CLAP artifact and initializes its entry point; the test host keeps the artifact path and returned entry alive for the plugin lifetime and only calls through that validated entry.
    let entry = unsafe {
        PluginEntry::load(&artifact.path).expect("Failed to load plugin entry from build artifact")
    };

    let host_info = HostInfo::new(
        "NAM-Plug-Test",
        "NAM",
        "https://github.com/fabiohl/NAM-Plug",
        "0.1.0",
    )
    .expect("Failed to create HostInfo");

    PluginInstance::<TestHost>::new(
        |_| TestHostShared {
            restart_was_called: Arc::new(AtomicBool::new(false)),
        },
        |_| (),
        &entry,
        c"br.eti.fabiolima.nam-plug",
        &host_info,
    )
    .expect("Failed to instantiate plugin")
}

/// Reads a parameter value strictly through the public CLAP `params` ABI
/// (no private Rust layout casts across the loaded `.so` boundary).
fn get_param_value(instance: &mut PluginInstance<TestHost>, param_id: u32) -> f64 {
    let params_ext = instance
        .plugin_handle()
        .get_extension::<PluginParams>()
        .expect("PluginParams extension not found");
    let handle = instance.plugin_handle();
    params_ext
        .get_value(&handle, ClapId::new(param_id))
        .unwrap_or_else(|| panic!("Failed to read param {param_id} via CLAP ABI"))
}

#[test]
fn test_integration_v0_legacy_load() {
    let mut instance = create_plugin_instance();
    let state_ext = instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("PluginState extension not found");

    // Payload v0 without envelope (raw JSON of ProcessingParams)
    let v0_json = r#"{"input_gain_db": 3.0,"output_gain_db": -6.0,"gate_threshold_db": -50.0,"model_path": null,"bypass": true}"#;

    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut v0_json.as_bytes())
            .expect("Failed to load v0 state");
    }

    assert_eq!(get_param_value(&mut instance, PARAM_INPUT_GAIN), 3.0);
    assert_eq!(get_param_value(&mut instance, PARAM_OUTPUT_GAIN), -6.0);
    assert_eq!(get_param_value(&mut instance, PARAM_GATE_THRESH), -50.0);
    assert_eq!(get_param_value(&mut instance, PARAM_BYPASS), 1.0);
}

#[test]
fn test_integration_v1_round_trip() {
    let mut instance = create_plugin_instance();
    let state_ext = instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("PluginState extension not found");

    // 1. Load known state via public CLAP state ABI
    let initial_json = r#"{
        "version": 1,
        "params": {
            "input_gain_db": 1.5,
            "output_gain_db": -2.0,
            "gate_threshold_db": -65.0,
            "model_path": null,
            "model_basename": null,
            "model_search_paths": [],
            "bypass": false
        }
    }"#;
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut initial_json.as_bytes())
            .expect("Failed to load initial v1 state");
    }

    // 2. Save state through the plugin's CLAP state ABI
    let mut output_buf = Vec::new();
    {
        let handle = instance.plugin_handle();
        state_ext
            .save(&handle, &mut output_buf)
            .expect("Failed to save state");
    }

    // 3. Overwrite parameters with distinct values via CLAP state ABI
    let overwrite_json = r#"{
        "version": 1,
        "params": {
            "input_gain_db": 0.0,
            "output_gain_db": 0.0,
            "gate_threshold_db": 0.0,
            "model_path": null,
            "model_basename": null,
            "model_search_paths": [],
            "bypass": true
        }
    }"#;
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut overwrite_json.as_bytes())
            .expect("Failed to overwrite state");
    }
    assert_eq!(get_param_value(&mut instance, PARAM_BYPASS), 1.0);

    // 4. Restore the saved blob
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut output_buf.as_slice())
            .expect("Failed to load saved state");
    }

    // 5. Verify values were properly restored strictly via public CLAP ABI
    assert_eq!(get_param_value(&mut instance, PARAM_INPUT_GAIN), 1.5);
    assert_eq!(get_param_value(&mut instance, PARAM_OUTPUT_GAIN), -2.0);
    assert_eq!(get_param_value(&mut instance, PARAM_GATE_THRESH), -65.0);
    assert_eq!(get_param_value(&mut instance, PARAM_BYPASS), 0.0);
    assert_eq!(
        get_param_value(&mut instance, PARAM_ACTIVE_MODEL),
        0.0,
        "active model parameter must remain 0 when restoring state without a model"
    );
}

#[test]
fn test_integration_forward_v1_to_v2() {
    let mut instance = create_plugin_instance();
    let state_ext = instance
        .plugin_handle()
        .get_extension::<PluginState>()
        .expect("PluginState extension not found");

    // Payload with future version (version: 2) and hypothetical additional parameters
    let v2_json = r#"{
        "version": 2,
        "params": {
            "input_gain_db": 4.5,
            "output_gain_db": -5.0,
            "gate_threshold_db": -60.0,
            "model_path": null,
            "model_basename": null,
            "model_search_paths": [],
            "bypass": false,
            "new_future_gain": 12.0
        }
    }"#;

    // Should load successfully applying the migration (or ignoring unknown fields) without panics
    {
        let handle = instance.plugin_handle();
        state_ext
            .load(&handle, &mut v2_json.as_bytes())
            .expect("Failed to process future v2 envelope");
    }

    assert_eq!(get_param_value(&mut instance, PARAM_INPUT_GAIN), 4.5);
    assert_eq!(get_param_value(&mut instance, PARAM_OUTPUT_GAIN), -5.0);
    assert_eq!(get_param_value(&mut instance, PARAM_GATE_THRESH), -60.0);
    assert_eq!(get_param_value(&mut instance, PARAM_BYPASS), 0.0);
}
