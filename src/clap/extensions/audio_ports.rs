// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Implementation of the audio ports and audio ports configuration CLAP extensions for NAM-Plug.

use crate::clap::plugin::NamClapMainThread;
use crate::clap::plugin::shared::{CONFIG_ID_MONO, CONFIG_ID_STEREO};
use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPortsImpl,
};
use clack_extensions::audio_ports_config::{
    AudioPortConfigWriter, AudioPortsConfiguration, MainPortInfo, PluginAudioPortsConfigImpl,
    PluginAudioPortsConfigInfoImpl,
};
use clack_extensions::configurable_audio_ports::{
    AudioPortRequest, PluginConfigurableAudioPortsImpl,
};
use clack_plugin::prelude::{ClapId, PluginError};
use std::sync::atomic::Ordering;

// ---------------------------------------------------------------------------
// Audio Ports extension
// ---------------------------------------------------------------------------

impl PluginAudioPortsImpl for NamClapMainThread<'_> {
    /// Returns the number of audio ports (input or output).
    ///
    /// NAM-Plug exposes exactly 1 main audio port (either Mono or Stereo).
    fn count(&self, _is_input: bool) -> u32 {
        1
    }

    /// Fills in the audio port info at the specified index for the active configuration.
    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index == 0 {
            let is_stereo = self
                .shared
                .cold
                .selected_port_config
                .load(Ordering::Acquire)
                == CONFIG_ID_STEREO;
            writer.set(&AudioPortInfo {
                id: ClapId::new(0),
                name: if is_input {
                    b"Main Input"
                } else {
                    b"Main Output"
                },
                channel_count: if is_stereo { 2 } else { 1 },
                flags: AudioPortFlags::IS_MAIN,
                port_type: Some(if is_stereo {
                    AudioPortType::STEREO
                } else {
                    AudioPortType::MONO
                }),
                in_place_pair: Some(ClapId::new(0)),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Audio Ports Config extension
// ---------------------------------------------------------------------------

impl PluginAudioPortsConfigImpl for NamClapMainThread<'_> {
    /// Returns the number of available audio port configurations:
    /// - 0: Mono (1 input [1 ch], 1 output [1 ch])
    /// - 1: Stereo / Dual-Mono (1 input [2 ch], 1 output [2 ch])
    fn count(&self) -> u32 {
        2
    }

    fn get(&self, index: u32, writer: &mut AudioPortConfigWriter) {
        match index {
            0 => {
                writer.write(&AudioPortsConfiguration {
                    id: ClapId::new(CONFIG_ID_MONO),
                    name: b"Mono",
                    input_port_count: 1,
                    output_port_count: 1,
                    main_input: Some(MainPortInfo {
                        channel_count: 1,
                        port_type: Some(AudioPortType::MONO),
                    }),
                    main_output: Some(MainPortInfo {
                        channel_count: 1,
                        port_type: Some(AudioPortType::MONO),
                    }),
                });
            }
            1 => {
                writer.write(&AudioPortsConfiguration {
                    id: ClapId::new(CONFIG_ID_STEREO),
                    name: b"Stereo",
                    input_port_count: 1,
                    output_port_count: 1,
                    main_input: Some(MainPortInfo {
                        channel_count: 2,
                        port_type: Some(AudioPortType::STEREO),
                    }),
                    main_output: Some(MainPortInfo {
                        channel_count: 2,
                        port_type: Some(AudioPortType::STEREO),
                    }),
                });
            }
            _ => {}
        }
    }

    fn select(&self, config_id: ClapId) -> Result<(), PluginError> {
        if self.is_active.get() {
            return Err(PluginError::Message(
                "Audio ports configuration can only be changed while plugin is deactivated",
            ));
        }

        match config_id.get() {
            CONFIG_ID_MONO => {
                self.shared
                    .cold
                    .selected_port_config
                    .store(CONFIG_ID_MONO, Ordering::Release);
                Ok(())
            }
            CONFIG_ID_STEREO => {
                self.shared
                    .cold
                    .selected_port_config
                    .store(CONFIG_ID_STEREO, Ordering::Release);
                Ok(())
            }
            _ => Err(PluginError::Message("Unknown audio ports configuration ID")),
        }
    }
}

// ---------------------------------------------------------------------------
// Audio Ports Config Info extension
// ---------------------------------------------------------------------------

impl PluginAudioPortsConfigInfoImpl for NamClapMainThread<'_> {
    fn current_config(&self) -> Option<ClapId> {
        Some(ClapId::new(
            self.shared
                .cold
                .selected_port_config
                .load(Ordering::Acquire),
        ))
    }

    fn get(&self, config_id: ClapId, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index != 0 {
            return;
        }
        let is_stereo = match config_id.get() {
            CONFIG_ID_MONO => false,
            CONFIG_ID_STEREO => true,
            _ => return,
        };
        writer.set(&AudioPortInfo {
            id: ClapId::new(0),
            name: if is_input {
                b"Main Input"
            } else {
                b"Main Output"
            },
            channel_count: if is_stereo { 2 } else { 1 },
            flags: AudioPortFlags::IS_MAIN,
            port_type: Some(if is_stereo {
                AudioPortType::STEREO
            } else {
                AudioPortType::MONO
            }),
            in_place_pair: Some(ClapId::new(0)),
        });
    }
}

// ---------------------------------------------------------------------------
// Configurable Audio Ports extension (host-driven push negotiation)
// ---------------------------------------------------------------------------

/// Resolves a batch of `clap.configurable-audio-ports` requests atomically into
/// `CONFIG_ID_MONO` or `CONFIG_ID_STEREO`, or `None` if unsupported/inconsistent.
///
/// NAM-Plug exposes exactly one symmetric main port pair (port index `0` for
/// input and output), either both Mono (`1 ch`) or both Stereo (`2 ch`).
fn resolve_configurable_audio_ports_request(
    list: &[AudioPortRequest<'_>],
    current_config: u32,
) -> Option<u32> {
    if list.is_empty() {
        return None;
    }

    let mut in_target: Option<u32> = None;
    let mut out_target: Option<u32> = None;

    for req in list {
        if req.port_index() != 0 {
            return None;
        }
        let details = req.details();
        if !details.raw_details().is_null() {
            return None;
        }
        let target = match (details.channel_count(), details.port_type()) {
            (1, None) => CONFIG_ID_MONO,
            (1, Some(t)) if t == AudioPortType::MONO => CONFIG_ID_MONO,
            (2, None) => CONFIG_ID_STEREO,
            (2, Some(t)) if t == AudioPortType::STEREO => CONFIG_ID_STEREO,
            _ => return None,
        };

        let slot = if req.is_input() {
            &mut in_target
        } else {
            &mut out_target
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(target);
    }

    match (in_target, out_target) {
        (Some(i), Some(o)) if i == o => Some(i),
        // Single-direction requests are only valid when they match the active
        // layout on the opposite side, keeping the symmetric main pair honest.
        (Some(i), None) if i == current_config => Some(i),
        (None, Some(o)) if o == current_config => Some(o),
        _ => None,
    }
}

impl PluginConfigurableAudioPortsImpl for NamClapMainThread<'_> {
    fn can_apply_configuration(&self, list: &[AudioPortRequest<'_>]) -> bool {
        if self.is_active.get() {
            return false;
        }
        let current = self
            .shared
            .cold
            .selected_port_config
            .load(Ordering::Acquire);
        resolve_configurable_audio_ports_request(list, current).is_some()
    }

    fn apply_configuration(&self, list: &[AudioPortRequest<'_>]) -> bool {
        if self.is_active.get() {
            return false;
        }
        let current = self
            .shared
            .cold
            .selected_port_config
            .load(Ordering::Acquire);
        let Some(target) = resolve_configurable_audio_ports_request(list, current) else {
            return false;
        };
        self.shared
            .cold
            .selected_port_config
            .store(target, Ordering::Release);
        true
    }
}

#[cfg(test)]
#[path = "audio_ports_test.rs"]
mod audio_ports_test;
