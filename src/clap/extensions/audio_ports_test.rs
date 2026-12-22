// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use crate::clap::test_util;
use crate::clap::test_util::TestHost;
use clack_extensions::audio_ports::{AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::audio_ports_activation::{PluginAudioPortsActivationSetImpl, SampleSize};
use clack_extensions::audio_ports_config::{
    AudioPortsConfigBuffer, PluginAudioPortsConfig, PluginAudioPortsConfigInfo,
};
use clack_host::prelude::{PluginAudioConfiguration, PluginInstance};

#[test]
fn test_audio_ports_default_is_mono() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let handle = instance.plugin_handle();
    let ports_ext = handle
        .get_extension::<PluginAudioPorts>()
        .expect("PluginAudioPorts must be declared");

    // Only 1 main audio port is exposed for input and output.
    assert_eq!(ports_ext.count(&handle, true), 1);
    assert_eq!(ports_ext.count(&handle, false), 1);

    // Default configuration must be Mono (1 channel, MONO port type).
    let mut info_buf = AudioPortInfoBuffer::new();
    let port_in = ports_ext
        .get(&handle, 0, true, &mut info_buf)
        .expect("Input port 0 must exist");
    assert_eq!(port_in.id, ClapId::new(0));
    assert_eq!(port_in.name, b"Main Input");
    assert_eq!(port_in.channel_count, 1);
    assert_eq!(port_in.port_type, Some(AudioPortType::MONO));
    assert!(port_in.flags.contains(AudioPortFlags::IS_MAIN));
    assert_eq!(port_in.in_place_pair, Some(ClapId::new(0)));

    let mut info_buf_out = AudioPortInfoBuffer::new();
    let port_out = ports_ext
        .get(&handle, 0, false, &mut info_buf_out)
        .expect("Output port 0 must exist");
    assert_eq!(port_out.id, ClapId::new(0));
    assert_eq!(port_out.name, b"Main Output");
    assert_eq!(port_out.channel_count, 1);
    assert_eq!(port_out.port_type, Some(AudioPortType::MONO));
}

#[test]
fn test_audio_ports_config_declarations_and_switching() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let handle = instance.plugin_handle();
    let ports_ext = handle
        .get_extension::<PluginAudioPorts>()
        .expect("PluginAudioPorts must be declared");
    let config_ext = handle
        .get_extension::<PluginAudioPortsConfig>()
        .expect("PluginAudioPortsConfig must be declared");
    let info_ext = handle
        .get_extension::<PluginAudioPortsConfigInfo>()
        .expect("PluginAudioPortsConfigInfo must be declared");

    // Configurations declared: Mono (and Stereo only when dual-mono is enabled).
    assert_eq!(config_ext.count(&handle), 2);

    let mut cfg_buf = AudioPortsConfigBuffer::new();
    let cfg0 = config_ext
        .get(&handle, 0, &mut cfg_buf)
        .expect("Configuration 0 must exist");
    assert_eq!(cfg0.id, ClapId::new(CONFIG_ID_MONO));
    assert_eq!(cfg0.name, b"Mono");
    assert_eq!(cfg0.input_port_count, 1);
    assert_eq!(cfg0.output_port_count, 1);
    let main_in0 = cfg0.main_input.expect("Mono main_input");
    assert_eq!(main_in0.channel_count, 1);
    assert_eq!(main_in0.port_type, Some(AudioPortType::MONO));

    {
        let cfg1 = config_ext
            .get(&handle, 1, &mut cfg_buf)
            .expect("Configuration 1 must exist");
        assert_eq!(cfg1.id, ClapId::new(CONFIG_ID_STEREO));
        assert_eq!(cfg1.name, b"Stereo");
        assert_eq!(cfg1.input_port_count, 1);
        assert_eq!(cfg1.output_port_count, 1);
        let main_in1 = cfg1.main_input.expect("Stereo main_input");
        assert_eq!(main_in1.channel_count, 2);
        assert_eq!(main_in1.port_type, Some(AudioPortType::STEREO));
    }

    // Initially active configuration is Mono.
    assert_eq!(
        info_ext.current_config(&handle),
        Some(ClapId::new(CONFIG_ID_MONO))
    );

    {
        // Switch to Stereo configuration.
        config_ext
            .select(&handle, ClapId::new(CONFIG_ID_STEREO))
            .expect("Switch to Stereo must succeed while deactivated");

        assert_eq!(
            info_ext.current_config(&handle),
            Some(ClapId::new(CONFIG_ID_STEREO))
        );

        // After switching, PluginAudioPorts must report 2 channels and STEREO type.
        let mut info_buf = AudioPortInfoBuffer::new();
        let port_in_stereo = ports_ext
            .get(&handle, 0, true, &mut info_buf)
            .expect("Input port 0 in stereo mode");
        assert_eq!(port_in_stereo.channel_count, 2);
        assert_eq!(port_in_stereo.port_type, Some(AudioPortType::STEREO));

        // Switch back to Mono.
        config_ext
            .select(&handle, ClapId::new(CONFIG_ID_MONO))
            .expect("Switch back to Mono must succeed");

        assert_eq!(
            info_ext.current_config(&handle),
            Some(ClapId::new(CONFIG_ID_MONO))
        );
        let port_in_mono = ports_ext
            .get(&handle, 0, true, &mut info_buf)
            .expect("Input port 0 back in mono mode");
        assert_eq!(port_in_mono.channel_count, 1);
        assert_eq!(port_in_mono.port_type, Some(AudioPortType::MONO));
    }

    // Unknown configuration ID must be rejected.
    assert!(config_ext.select(&handle, ClapId::new(999)).is_err());
}

fn assert_config_select_outcome(
    instance: &mut PluginInstance<TestHost>,
    accepted: bool,
    label: &str,
) {
    let handle = instance.plugin_handle();
    let config_ext = handle
        .get_extension::<PluginAudioPortsConfig>()
        .expect("PluginAudioPortsConfig must be declared");
    let result = config_ext.select(&handle, ClapId::new(CONFIG_ID_STEREO));
    assert_eq!(result.is_ok(), accepted, "{label}");
}

#[test]
fn test_audio_ports_config_rejected_while_active() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let config = PluginAudioConfiguration {
        sample_rate: 48_000.0,
        min_frames_count: 1,
        max_frames_count: 256,
    };

    assert_config_select_outcome(&mut instance, true, "accepted while deactivated");

    let stopped = instance
        .activate(|_, _| (), config)
        .expect("activate must succeed");
    assert_config_select_outcome(
        &mut instance,
        false,
        "rejected between activate() and start_processing()",
    );

    let started = stopped
        .start_processing()
        .expect("start_processing must succeed");
    assert_config_select_outcome(&mut instance, false, "rejected while processing");

    let stopped = started.stop_processing();
    assert_config_select_outcome(
        &mut instance,
        false,
        "rejected between stop_processing() and deactivate()",
    );

    instance.deactivate(stopped);
    assert_config_select_outcome(&mut instance, true, "accepted again after deactivate()");
}

#[test]
fn test_audio_ports_config_info_unknown_config_id_writes_nothing() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let handle = instance.plugin_handle();
    let info_ext = handle
        .get_extension::<PluginAudioPortsConfigInfo>()
        .expect("PluginAudioPortsConfigInfo must be declared");

    let mut unknown_buf = AudioPortInfoBuffer::new();
    assert!(
        info_ext
            .get(&handle, ClapId::new(999), 0, true, &mut unknown_buf)
            .is_none(),
        "Unknown config ID must not fill port info"
    );

    let mut stereo_buf = AudioPortInfoBuffer::new();
    let stereo = info_ext
        .get(
            &handle,
            ClapId::new(CONFIG_ID_STEREO),
            0,
            false,
            &mut stereo_buf,
        )
        .expect("Stereo config must report port 0");
    assert_eq!(stereo.channel_count, 2);
    assert_eq!(stereo.port_type, Some(AudioPortType::STEREO));
}

#[test]
fn test_audio_ports_activation_and_f64_rejection() {
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    // SAFETY: `extract_plugin_shared`/`extract_shared` returns a pointer into the live plugin instance owned by this test; the instance is kept alive and unmoved for the borrow, access goes through atomics/interior-mutable fields, and no `&mut` to the same shared state is alive.
    let shared = unsafe { &*test_util::extract_shared(&mut instance) };

    // Initially both input and output are active.
    assert!(shared.cold.port_input_active.load(Ordering::Relaxed));
    assert!(shared.cold.port_output_active.load(Ordering::Relaxed));

    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let main_thread = unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<crate::clap::NamClapPlugin>::handle(
            raw_ptr,
            |w| Ok(w.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>),
        )
        .expect("main thread pointer")
    };
    // SAFETY: the main-thread pointer is obtained from the live plugin instance's wrapper; the instance outlives this borrow, the main thread is accessed through `&self` with interior mutability, and no `&mut` to it is alive.
    let mt = unsafe { &*main_thread };

    // 1. Deactivating port 0 input via Float32 succeeds and updates atomic.
    let ok = mt.set_active(true, 0, false, SampleSize::Float32);
    assert!(ok);
    assert!(!shared.cold.port_input_active.load(Ordering::Relaxed));

    // Re-activating input.
    let ok = mt.set_active(true, 0, true, SampleSize::Float32);
    assert!(ok);
    assert!(shared.cold.port_input_active.load(Ordering::Relaxed));

    // 2. Deactivating port 0 output via Unspecified succeeds and updates atomic.
    let ok = mt.set_active(false, 0, false, SampleSize::Unspecified);
    assert!(ok);
    assert!(!shared.cold.port_output_active.load(Ordering::Relaxed));

    // Re-activating output.
    let ok = mt.set_active(false, 0, true, SampleSize::Float32);
    assert!(ok);
    assert!(shared.cold.port_output_active.load(Ordering::Relaxed));

    // 3. Port index != 0 must be rejected (returns false).
    assert!(!mt.set_active(true, 1, true, SampleSize::Float32));
    assert!(!mt.set_active(false, 1, true, SampleSize::Float32));

    // 4. SampleSize::Float64 must be strictly rejected (returns false) per D-13.
    assert!(
        !mt.set_active(true, 0, true, SampleSize::Float64),
        "Float64 buffer sample size must be rejected"
    );
    assert!(
        !mt.set_active(false, 0, true, SampleSize::Float64),
        "Float64 buffer sample size must be rejected"
    );
}

#[test]
fn test_audio_ports_config_vs_two_mono_ports_protocol_comparison() {
    // Protocol demonstration (D-12 / E-10):
    // In CLAP, declaring two separate mono ports (Port 0 [1 ch] and Port 1 [1 ch]) causes DAWs
    // (such as Bitwig, Reaper) to classify Port 1 as an auxiliary/sidechain input or secondary bus,
    // rather than the Right channel of an authentic stereo pair.
    //
    // By providing audio-ports-config, the plugin explicitly allows host layout negotiation:
    // - Config 0 (Mono): 1 input port (1 channel), 1 output port (1 channel).
    //   Zero DSP waste, single model inference chain active.
    // - Config 1 (Stereo): 1 input port (2 channels), 1 output port (2 channels).
    //   True dual-mono inference with zero downmixing and zero crosstalk.
    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let handle = instance.plugin_handle();
    let ports_ext = handle
        .get_extension::<PluginAudioPorts>()
        .expect("PluginAudioPorts");
    let config_ext = handle
        .get_extension::<PluginAudioPortsConfig>()
        .expect("PluginAudioPortsConfig");

    // The plugin must never expose 2 independent ports to simulate stereo.
    assert_eq!(ports_ext.count(&handle, true), 1);
    assert_eq!(ports_ext.count(&handle, false), 1);

    // The configuration count is 2 with dual-mono, or 1 without.
    assert_eq!(config_ext.count(&handle), 2);
}

#[test]
fn test_configurable_audio_ports_negotiation_and_validation() {
    use clack_extensions::configurable_audio_ports::{
        AudioPortRequest, AudioPortRequestDetails, PluginConfigurableAudioPorts,
    };

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    let mut handle = instance
        .inactive_plugin_handle()
        .expect("newly created test instance must be inactive");
    let ports_ext = handle
        .get_extension::<PluginAudioPorts>()
        .expect("PluginAudioPorts must be declared");
    let info_ext = handle
        .get_extension::<PluginAudioPortsConfigInfo>()
        .expect("PluginAudioPortsConfigInfo must be declared");
    let cfg_ports_ext = handle
        .get_extension::<PluginConfigurableAudioPorts>()
        .expect("PluginConfigurableAudioPorts must be declared");

    // 1. Symmetric Stereo request switches both input and output cleanly.
    let stereo_req = [
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::stereo()),
        AudioPortRequest::new(false, 0, AudioPortRequestDetails::stereo()),
    ];
    assert!(cfg_ports_ext.can_apply_configuration(&mut handle, &stereo_req));
    assert!(cfg_ports_ext.apply_configuration(&mut handle, &stereo_req));
    assert_eq!(
        info_ext.current_config(&handle),
        Some(ClapId::new(CONFIG_ID_STEREO))
    );
    let mut buf = AudioPortInfoBuffer::new();
    let in_port = ports_ext.get(&handle, 0, true, &mut buf).unwrap();
    assert_eq!(in_port.channel_count, 2);
    assert_eq!(in_port.port_type, Some(AudioPortType::STEREO));
    let out_port = ports_ext.get(&handle, 0, false, &mut buf).unwrap();
    assert_eq!(out_port.channel_count, 2);
    assert_eq!(out_port.port_type, Some(AudioPortType::STEREO));

    // 2. Single-direction request matching the current layout is accepted.
    let single_stereo_in = [AudioPortRequest::new(
        true,
        0,
        AudioPortRequestDetails::stereo(),
    )];
    assert!(cfg_ports_ext.can_apply_configuration(&mut handle, &single_stereo_in));

    // 3. Single-direction request that would make the pair asymmetric is rejected.
    let single_mono_in = [AudioPortRequest::new(
        true,
        0,
        AudioPortRequestDetails::mono(),
    )];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &single_mono_in));
    assert!(!cfg_ports_ext.apply_configuration(&mut handle, &single_mono_in));

    // 4. Untyped 1-ch symmetric request switches back to Mono.
    let mono_untyped_req = [
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::untyped(1)),
        AudioPortRequest::new(false, 0, AudioPortRequestDetails::untyped(1)),
    ];
    assert!(cfg_ports_ext.can_apply_configuration(&mut handle, &mono_untyped_req));
    assert!(cfg_ports_ext.apply_configuration(&mut handle, &mono_untyped_req));
    assert_eq!(
        info_ext.current_config(&handle),
        Some(ClapId::new(CONFIG_ID_MONO))
    );
    let in_mono = ports_ext.get(&handle, 0, true, &mut buf).unwrap();
    assert_eq!(in_mono.channel_count, 1);
    assert_eq!(in_mono.port_type, Some(AudioPortType::MONO));

    // 5. Invalid configurations (empty, asymmetric, >2 ch, out-of-range port index,
    //    duplicate entry, mismatched type/count) are all rejected without changing state.
    let empty: [AudioPortRequest<'_>; 0] = [];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &empty));

    let asymmetric = [
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::mono()),
        AudioPortRequest::new(false, 0, AudioPortRequestDetails::stereo()),
    ];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &asymmetric));

    let quad = [
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::untyped(4)),
        AudioPortRequest::new(false, 0, AudioPortRequestDetails::untyped(4)),
    ];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &quad));

    let wrong_index = [AudioPortRequest::new(
        true,
        1,
        AudioPortRequestDetails::mono(),
    )];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &wrong_index));

    let duplicate = [
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::mono()),
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::mono()),
    ];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &duplicate));

    // SAFETY: test exercises rejection of a mismatched (STEREO, 1-ch) request with null details.
    let mismatched = [AudioPortRequest::new(true, 0, unsafe {
        AudioPortRequestDetails::from_raw(Some(AudioPortType::STEREO), 1, std::ptr::null())
    })];
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &mismatched));
    assert_eq!(
        info_ext.current_config(&handle),
        Some(ClapId::new(CONFIG_ID_MONO))
    );
}

#[test]
fn test_configurable_audio_ports_rejected_while_active() {
    use clack_extensions::configurable_audio_ports::{
        AudioPortRequest, AudioPortRequestDetails, PluginConfigurableAudioPorts,
    };

    let (_entry, _host_info, mut instance) = test_util::make_test_plugin();
    // SAFETY: `main_ptr` points into the live instance owned by this test; the cell is touched only through `&self`.
    let main_ptr = test_util::extract_main_thread(&mut instance);
    let mut handle = instance
        .inactive_plugin_handle()
        .expect("newly created test instance must be inactive");
    let cfg_ports_ext = handle
        .get_extension::<PluginConfigurableAudioPorts>()
        .expect("PluginConfigurableAudioPorts must be declared");
    let stereo_req = [
        AudioPortRequest::new(true, 0, AudioPortRequestDetails::stereo()),
        AudioPortRequest::new(false, 0, AudioPortRequestDetails::stereo()),
    ];

    // SAFETY: `shared_ptr` points into the live instance; mutation is through atomics only.
    unsafe { &*main_ptr }.is_active.set(true);
    assert!(!cfg_ports_ext.can_apply_configuration(&mut handle, &stereo_req));
    assert!(!cfg_ports_ext.apply_configuration(&mut handle, &stereo_req));

    // SAFETY: `shared_ptr` points into the live instance; mutation is through atomics only.
    unsafe { &*main_ptr }.is_active.set(false);
    assert!(cfg_ports_ext.can_apply_configuration(&mut handle, &stereo_req));
    assert!(cfg_ports_ext.apply_configuration(&mut handle, &stereo_req));
}
