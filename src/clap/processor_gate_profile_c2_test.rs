// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Sample-accurate gate-profile automation and its audio-thread timeline (sprint C2.1).
//!
//! Each test renders the same deterministic input through two plugin instances that differ
//! only in the event schedule of the measured block, then compares the outputs. Gate-profile
//! switches must take effect at their exact frame, ramp from that frame, and never leak into
//! the samples that precede them.

use crate::clap::extensions::params::{
    PARAM_BYPASS, PARAM_GATE_ACTIVE, PARAM_GATE_MODE, PARAM_GATE_PROFILE, PARAM_GATE_THRESH,
};
use crate::clap::processor::tests::processor_gate_profile_c0_test::audio_processor_ptr;
use crate::clap::test_util::{self, TestHost};
use clack_common::events::Pckn;
use clack_common::events::event_types::ParamValueEvent;
use clack_common::utils::ClapId;
use clack_extensions::params::PluginAudioProcessorParams;
use clack_host::prelude::*;

const MAX_FRAMES: usize = 256;
const SAMPLE_RATE: f64 = 48_000.0;
const WARMUP_BLOCKS: usize = 8;
const MEASURED_BLOCK: usize = 8;

type Schedule = &'static [(u32, u32, f64)];

const SESSION_SETUP: Schedule = &[
    (0, PARAM_GATE_MODE, 1.0),
    (0, PARAM_GATE_THRESH, -70.0),
    (0, PARAM_GATE_ACTIVE, 1.0),
];

fn audio_config() -> PluginAudioConfiguration {
    PluginAudioConfiguration {
        sample_rate: SAMPLE_RATE,
        min_frames_count: 1,
        max_frames_count: MAX_FRAMES as u32,
    }
}

/// Steady tone at about -75 dBFS: open under the -80 dB profile threshold, closed under the
/// -70 dB user threshold used by these tests.
fn tone(start: usize, n: usize) -> Vec<f32> {
    (start..start + n)
        .map(|i| {
            1.8e-4 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / SAMPLE_RATE).sin() as f32
        })
        .collect()
}

fn render(
    started: &mut StartedPluginAudioProcessor<TestHost>,
    start: usize,
    n: usize,
    schedule: &[(u32, u32, f64)],
) -> Vec<f32> {
    let input = tone(start, n);
    let mut event_buffer = EventBuffer::new();
    for &(time, id, value) in schedule {
        event_buffer.push(&ParamValueEvent::new(
            time,
            ClapId::new(id),
            Pckn::match_all(),
            value,
        ));
    }
    let input_events = InputEvents::from_buffer(&event_buffer);
    let mut in_l = input.clone();
    let mut in_r = input;
    let mut out_l = vec![0.0f32; n];
    let mut out_r = vec![0.0f32; n];
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);
    let mut out_events_buffer = EventBuffer::new();
    {
        let input_channels = [in_l.as_mut_slice(), in_r.as_mut_slice()];
        let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                input_channels.into_iter().map(InputChannel::constant),
            ),
        }]);
        let output_channels = [out_l.as_mut_slice(), out_r.as_mut_slice()];
        let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_output_only(output_channels.into_iter()),
        }]);
        let mut out_events = OutputEvents::from_buffer(&mut out_events_buffer);
        started
            .process(
                &input_audio,
                &mut output_audio,
                &input_events,
                &mut out_events,
                None,
                None,
            )
            .expect("process");
    }
    out_l
}

struct Session {
    started: StartedPluginAudioProcessor<TestHost>,
    instance: PluginInstance<TestHost>,
    _host_info: HostInfo,
    _entry: PluginEntry,
}

/// Renders the warm-up blocks in Musical mode with the user gate closing the tone, applying the
/// given profile value at the first frame, and returns the session positioned after the warm-up.
fn warmed_session(warmup_profile: Option<f64>, frames: usize) -> Session {
    let (entry, host_info, mut instance) = test_util::make_test_plugin();
    let stopped = instance
        .activate(|_, _| (), audio_config())
        .expect("activate");
    let mut started = stopped.start_processing().expect("start_processing");
    let warmup_blocks = WARMUP_BLOCKS * MAX_FRAMES / frames;
    for block in 0..warmup_blocks {
        let mut schedule: Vec<(u32, u32, f64)> = Vec::new();
        if block == 0 {
            schedule.extend_from_slice(SESSION_SETUP);
            if let Some(value) = warmup_profile {
                schedule.push((0, PARAM_GATE_PROFILE, value));
            }
        }
        render(&mut started, block * frames, frames, &schedule);
    }
    Session {
        started,
        instance,
        _host_info: host_info,
        _entry: entry,
    }
}

fn processor(
    instance: &mut PluginInstance<TestHost>,
) -> &mut crate::clap::processor::NamClapProcessor<'static> {
    // SAFETY: the processor pointer comes from the live plugin instance owned by the calling test; the processor is not driven concurrently and the instance outlives the borrow.
    unsafe { &mut *audio_processor_ptr(instance) }
}

fn mean_abs_diff(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.len() as f32
}

fn mean_abs(a: &[f32]) -> f32 {
    a.iter().map(|x| x.abs()).sum::<f32>() / a.len() as f32
}

fn measured_start(frames: usize, block: usize) -> usize {
    block * frames
}

#[test]
fn c2_profile_on_at_offset_is_silent_before_and_ramps_after_the_frame() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(0.0), MAX_FRAMES);
    let ref_out = render(&mut reference.started, start, MAX_FRAMES, &[]);

    let mut session = warmed_session(Some(0.0), MAX_FRAMES);
    let on_out = render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(128, PARAM_GATE_PROFILE, 1.0)],
    );

    assert_eq!(
        &on_out[..128],
        &ref_out[..128],
        "samples before the profile event must match the profile-Off reference"
    );
    let early = mean_abs_diff(&on_out[128..160], &ref_out[128..160]);
    let late = mean_abs_diff(&on_out[224..256], &ref_out[224..256]);
    assert!(
        late > 1e-3 * mean_abs(&ref_out[224..256]),
        "profile On at frame 128 must change the output within the same block; late diff = {late}"
    );
    assert!(
        early < late * 0.5,
        "the profile ramp must start at the event frame and grow: early diff = {early}, late diff = {late}"
    );
}

#[test]
fn c2_profile_on_at_frame_zero_ramps_inside_the_block() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(0.0), MAX_FRAMES);
    let ref_out = render(&mut reference.started, start, MAX_FRAMES, &[]);

    let mut session = warmed_session(Some(0.0), MAX_FRAMES);
    let on_out = render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(0, PARAM_GATE_PROFILE, 1.0)],
    );

    let late = mean_abs_diff(&on_out[224..256], &ref_out[224..256]);
    assert!(
        late > 1e-3 * mean_abs(&ref_out[224..256]),
        "profile On at frame 0 must be audible within the same block; late diff = {late}"
    );
    assert!(
        processor(&mut session.instance).gate_profile_enabled,
        "profile state must be current at the end of the block"
    );
}

#[test]
fn c2_segmented_render_matches_single_block_render() {
    let mut single = warmed_session(Some(0.0), MAX_FRAMES);
    let single_start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let single_out = render(
        &mut single.started,
        single_start,
        MAX_FRAMES,
        &[(128, PARAM_GATE_PROFILE, 1.0)],
    );

    let mut segmented = warmed_session(Some(0.0), 128);
    let half = MAX_FRAMES / 2;
    let first = render(&mut segmented.started, single_start, half, &[]);
    let second = render(
        &mut segmented.started,
        single_start + half,
        half,
        &[(0, PARAM_GATE_PROFILE, 1.0)],
    );

    assert_eq!(
        &single_out[..half],
        first.as_slice(),
        "the first half of a block with a mid-block switch must equal the segment before the switch"
    );
    assert_eq!(
        &single_out[half..],
        second.as_slice(),
        "a mid-block switch must equal a switch applied at the start of the next segment"
    );
}

#[test]
fn c2_profile_on_at_last_index_is_effective_by_block_end() {
    let mut session = warmed_session(Some(0.0), MAX_FRAMES);
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(255, PARAM_GATE_PROFILE, 1.0)],
    );
    let processor = processor(&mut session.instance);
    assert!(
        processor.gate_profile_enabled,
        "profile On at the last frame must be effective by the end of the block"
    );
    assert!(
        processor.musical_gate.profile_target(),
        "profile gate target must be armed by the end of the block"
    );
}

#[test]
fn c2_profile_off_at_offset_releases_the_profile_after_the_frame() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(1.0), MAX_FRAMES);
    let ref_out = render(&mut reference.started, start, MAX_FRAMES, &[]);

    let mut session = warmed_session(Some(1.0), MAX_FRAMES);
    let off_out = render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(128, PARAM_GATE_PROFILE, 0.0)],
    );

    assert_eq!(
        &off_out[..128],
        &ref_out[..128],
        "samples before the profile-Off event must match the profile-On reference"
    );
    let late = mean_abs_diff(&off_out[224..256], &ref_out[224..256]);
    assert!(
        late > 1e-3 * mean_abs(&ref_out[224..256]),
        "profile Off at frame 128 must release the user gate within the same block; late diff = {late}"
    );
    assert!(
        mean_abs(&off_out[224..256]) < mean_abs(&ref_out[224..256]),
        "after the profile is released the user gate attenuates the tone again"
    );
}

#[test]
fn c2_same_frame_on_then_off_leaves_profile_off_without_audible_change() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(0.0), MAX_FRAMES);
    let ref_out = render(&mut reference.started, start, MAX_FRAMES, &[]);

    let mut session = warmed_session(Some(0.0), MAX_FRAMES);
    let out = render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[
            (128, PARAM_GATE_PROFILE, 1.0),
            (128, PARAM_GATE_PROFILE, 0.0),
        ],
    );

    assert_eq!(
        out, ref_out,
        "an On/Off pair at the same frame must apply in order and leave the output unchanged"
    );
    assert!(
        !processor(&mut session.instance).gate_profile_enabled,
        "the last event of the pair must win"
    );
}

#[test]
fn c2_base_threshold_change_during_profile_is_stored_and_profile_stays_selected() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut session = warmed_session(Some(1.0), MAX_FRAMES);
    render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(64, PARAM_GATE_THRESH, -60.0)],
    );
    let processor = processor(&mut session.instance);
    assert_eq!(
        processor.params.gate_threshold_db, -60.0,
        "the base threshold must be stored while the profile is active"
    );
    assert!(
        processor.gate_profile_enabled,
        "the profile must remain selected while the base threshold changes"
    );
}

fn flush_gate_profile(instance: &mut PluginInstance<TestHost>, value: f64) {
    let processor = processor(instance);
    let mut in_buffer = EventBuffer::new();
    in_buffer.push(&ParamValueEvent::new(
        0u32,
        ClapId::new(PARAM_GATE_PROFILE),
        Pckn::match_all(),
        value,
    ));
    let input_events = InputEvents::from_buffer(&in_buffer);
    let mut out_buffer = EventBuffer::new();
    let mut output_events = OutputEvents::from_buffer(&mut out_buffer);
    processor.flush(&input_events, &mut output_events);
}

#[test]
fn c2_audio_flush_profile_on_matches_frame_zero_event_in_next_block() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(0.0), MAX_FRAMES);
    let ref_out = render(
        &mut reference.started,
        start,
        MAX_FRAMES,
        &[(0, PARAM_GATE_PROFILE, 1.0)],
    );

    let mut session = warmed_session(Some(0.0), MAX_FRAMES);
    flush_gate_profile(&mut session.instance, 1.0);
    assert!(
        processor(&mut session.instance).gate_profile_enabled,
        "a host flush of the profile must update the processor state"
    );
    let flush_out = render(&mut session.started, start, MAX_FRAMES, &[]);

    assert_eq!(
        flush_out, ref_out,
        "a flushed profile must act from the first frame of the next process call, as a frame-0 event does"
    );
}

#[test]
fn c2_audio_flush_profile_off_matches_frame_zero_release_in_next_block() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(1.0), MAX_FRAMES);
    let ref_out = render(
        &mut reference.started,
        start,
        MAX_FRAMES,
        &[(0, PARAM_GATE_PROFILE, 0.0)],
    );

    let mut session = warmed_session(Some(1.0), MAX_FRAMES);
    flush_gate_profile(&mut session.instance, 0.0);
    assert!(
        !processor(&mut session.instance).gate_profile_enabled,
        "a host flush releasing the profile must clear the processor state"
    );
    let off_out = render(&mut session.started, start, MAX_FRAMES, &[]);

    assert_eq!(
        off_out, ref_out,
        "releasing the profile by flush must act from the next block's first frame, as a frame-0 release does"
    );
}

#[test]
fn c2_audio_flush_profile_does_not_advance_the_timeline() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let mut reference = warmed_session(Some(0.0), MAX_FRAMES);
    let ref_out = render(&mut reference.started, start, MAX_FRAMES, &[]);

    let mut session = warmed_session(Some(0.0), MAX_FRAMES);
    flush_gate_profile(&mut session.instance, 1.0);
    flush_gate_profile(&mut session.instance, 1.0);
    let repeated_out = render(&mut session.started, start, MAX_FRAMES, &[]);

    let mut single = warmed_session(Some(0.0), MAX_FRAMES);
    flush_gate_profile(&mut single.instance, 1.0);
    let single_out = render(&mut single.started, start, MAX_FRAMES, &[]);

    assert_eq!(
        repeated_out, single_out,
        "repeating the same profile value in a flush must not change the next block"
    );
    assert_ne!(
        repeated_out, ref_out,
        "the flushed profile must be effective in the next block"
    );
}

#[test]
fn c2_profile_never_recovers_stale_gain_after_silence_round_trip() {
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    let round_trip = |mut session: Session| -> Vec<f32> {
        render(
            &mut session.started,
            start,
            MAX_FRAMES,
            &[(0, PARAM_GATE_MODE, 0.0), (0, PARAM_GATE_PROFILE, 0.0)],
        );
        render(
            &mut session.started,
            start + MAX_FRAMES,
            MAX_FRAMES,
            &[(0, PARAM_GATE_MODE, 1.0)],
        )
    };

    let previously_on = round_trip(warmed_session(Some(1.0), MAX_FRAMES));
    let never_on = round_trip(warmed_session(Some(0.0), MAX_FRAMES));

    assert_eq!(
        previously_on, never_on,
        "after Musical returns with the profile Off, no stale -80 dB blend may survive the Silence round trip"
    );
    assert!(
        mean_abs(&never_on[..64]) < 0.5 * mean_abs(&tone(start + MAX_FRAMES, MAX_FRAMES)[..64]),
        "the returned Musical block must be governed by the user gate"
    );
}

#[test]
fn c2_profile_selected_in_silence_is_inoperant_but_kept() {
    let mut session = warmed_session(Some(1.0), MAX_FRAMES);
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(0, PARAM_GATE_MODE, 0.0)],
    );
    let processor = processor(&mut session.instance);
    assert!(
        processor.gate_profile_enabled,
        "the selected profile must stay saved while Silence is active"
    );
    assert!(
        !processor.musical_gate.profile_target(),
        "the profile gain must not be processed in Silence"
    );
}

#[test]
fn c2_profile_round_trip_through_silence_keeps_the_profile_armed_on_return() {
    let mut session = warmed_session(Some(1.0), MAX_FRAMES);
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(0, PARAM_GATE_MODE, 0.0)],
    );
    render(
        &mut session.started,
        start + MAX_FRAMES,
        MAX_FRAMES,
        &[(0, PARAM_GATE_MODE, 1.0)],
    );
    let processor = processor(&mut session.instance);
    assert!(
        processor.gate_profile_enabled && processor.musical_gate.profile_target(),
        "a profile selected through Silence must be re-armed when Musical returns"
    );
}

#[test]
fn c2_profile_selection_survives_a_bypass_round_trip() {
    let mut session = warmed_session(Some(1.0), MAX_FRAMES);
    let start = measured_start(MAX_FRAMES, MEASURED_BLOCK);
    render(
        &mut session.started,
        start,
        MAX_FRAMES,
        &[(0, PARAM_BYPASS, 1.0)],
    );
    render(
        &mut session.started,
        start + MAX_FRAMES,
        MAX_FRAMES,
        &[(0, PARAM_BYPASS, 0.0)],
    );
    render(
        &mut session.started,
        start + 2 * MAX_FRAMES,
        MAX_FRAMES,
        &[],
    );
    let processor = processor(&mut session.instance);
    assert!(!processor.params.bypass, "bypass must be released");
    assert!(
        processor.gate_profile_enabled && processor.musical_gate.profile_target(),
        "the profile selection must survive bypass and be re-armed after it"
    );
}
