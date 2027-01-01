// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Lifecycle test loads the freshly built `.so` via
//! `artifact_validator::TestedArtifact::resolve_and_hash()`, recording
//! the SHA256 of the tested binary in the test log.
//!
//! This eliminates the false confidence from loading a stale install
//! at `~/.clap/nam-plug.clap` when no `CLAP_PLUGIN_PATH` is set.

use clack_host::prelude::*;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

struct MyHostShared {
    _restart_was_called: Arc<AtomicBool>,
}
impl SharedHandler<'_> for MyHostShared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

struct MyHost;
impl HostHandlers for MyHost {
    type Shared<'a> = MyHostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

#[test]
fn test_clap_lifecycle() {
    let artifact = super::artifact_validator::TestedArtifact::resolve_and_hash();

    // SAFETY: `PluginEntry::load` dynamically loads the just-built CLAP artifact and initializes its entry point; the test host keeps the artifact path and returned entry alive for the plugin lifetime and only calls through that validated entry.
    let entry = unsafe { PluginEntry::load(&artifact.path).expect("Failed to load plugin entry") };
    let host_info = HostInfo::new(
        "NAM-Plug Test Host",
        "NAM",
        "https://github.com/fabiohl/NAM-Plug",
        "0.1.0",
    )
    .unwrap();

    let mut plugin_instance = PluginInstance::<MyHost>::new(
        |_| MyHostShared {
            _restart_was_called: Arc::new(AtomicBool::new(false)),
        },
        |_| (),
        &entry,
        c"br.eti.fabiolima.nam-plug",
        &host_info,
    )
    .expect("Failed to create plugin instance");

    let audio_config = PluginAudioConfiguration {
        sample_rate: 48000.0,
        min_frames_count: 512,
        max_frames_count: 512,
    };

    let stopped_processor = plugin_instance
        .activate(|_, _| (), audio_config)
        .expect("Failed to activate plugin");

    let mut started_processor = stopped_processor
        .start_processing()
        .expect("Failed to start processing");

    let mut input_audio_buffers = [[0.0f32; 512]; 2];
    let mut output_audio_buffers = [[0.0f32; 512]; 2];

    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);

    let mut output_events_buffer = EventBuffer::with_capacity(10);

    for _ in 0..4 {
        let input_events = InputEvents::empty();
        let mut output_events = OutputEvents::from_buffer(&mut output_events_buffer);

        let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_audio_buffers.iter_mut().map(InputChannel::constant),
            ),
        }]);

        let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(
                output_audio_buffers.iter_mut().map(|b| b.as_mut_slice()),
            ),
        }]);

        let status = started_processor
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut output_events,
                None,
                None,
            )
            .expect("Process failed");

        assert!(
            status == ProcessStatus::Continue || status == ProcessStatus::Sleep,
            "Unexpected process status: {:?}",
            status
        );
    }

    let stopped_processor = started_processor.stop_processing();
    plugin_instance.deactivate(stopped_processor);
}

#[cfg(target_os = "linux")]
#[test]
fn t9_1_real_so_unload_leaves_zero_plugin_threads() {
    const CHILD_ENV: &str = "NAM_T9_1_UNLOAD_CHILD";
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        let artifact = super::artifact_validator::TestedArtifact::resolve_and_hash();
        // SAFETY: `PluginEntry::load` dynamically loads the freshly built CLAP
        // artifact for this isolated subprocess; we drop all instances and the
        // entry before verifying zero plugin threads remain live.
        let entry = unsafe {
            PluginEntry::load(&artifact.path).expect("Failed to load plugin entry in subprocess")
        };
        let host_info = HostInfo::new(
            "NAM-Plug Unload Test",
            "NAM",
            "https://github.com/fabiohl/NAM-Plug",
            "0.1.0",
        )
        .expect("Failed to create HostInfo");
        let mut instance = PluginInstance::<MyHost>::new(
            |_| MyHostShared {
                _restart_was_called: Arc::new(AtomicBool::new(false)),
            },
            |_| (),
            &entry,
            c"br.eti.fabiolima.nam-plug",
            &host_info,
        )
        .expect("Failed to instantiate plugin");
        let cfg = PluginAudioConfiguration {
            sample_rate: 48000.0,
            min_frames_count: 64,
            max_frames_count: 256,
        };
        let stopped = instance.activate(|_, _| (), cfg).expect("activate");
        let started = stopped.start_processing().expect("start_processing");
        instance.deactivate(started.stop_processing());
        drop(instance);
        drop(entry);

        let mut survivors = Vec::new();
        for entry in std::fs::read_dir("/proc/self/task").expect("read /proc/self/task") {
            let entry = entry.expect("task dir entry");
            if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
                let name = comm.trim();
                if name.starts_with("nam-slint-gui")
                    || name.starts_with("nam-gui-reaper")
                    || name.starts_with("nam-dialog-reaper")
                    || name.starts_with("nam-model-loader")
                {
                    survivors.push(name.to_string());
                }
            }
        }
        assert!(
            survivors.is_empty(),
            "plugin threads survived unload: {survivors:?}"
        );
        return;
    }

    let exe = std::env::current_exe().expect("current_exe");
    let status = std::process::Command::new(exe)
        .arg("--exact")
        .arg("clap_lifecycle_test::t9_1_real_so_unload_leaves_zero_plugin_threads")
        .env(CHILD_ENV, "1")
        .status()
        .expect("spawn unload quiescence subprocess");
    assert!(
        status.success(),
        "unload quiescence subprocess failed: {status:?}"
    );
}
