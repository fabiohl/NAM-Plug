// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use clack_plugin::{prelude::*, process::audio::PortPair};
use std::sync::atomic::{AtomicU32, Ordering};

type ChannelResult<'a> = (Option<&'a mut [f32]>, Option<&'a mut [f32]>);

/// Maps the host port channels into the contiguous working scratch buffers.
///
/// Channel semantics (mono is the priority default; authentic stereo only
/// when the host track is stereo):
///
/// * **Mono port** (host provides a single input channel, or channel R has no
///   input at all): `buf_host_l` receives the mono source. `buf_host_r` is
///   not speculatively copied because downstream DSP executes strictly mono
///   on channel L when `process_mono` is true; any stereo output mirroring
///   occurs lazily when writing `out_r`. `process_mono` is forced `true`
///   and the output carries the mono signal.
/// * **Stereo port** (host provides two distinct input channels): `buf_host_l`
///   receives channel 0 (L) and `buf_host_r` receives channel 1 (R) verbatim —
///   it is **forbidden** to duplicate L into R when a real R input exists.
///   `process_mono` starts `false`; the engine's mono detector
///   (`apply_input_stage`) reverts to the mono fast path as soon as L == R, so
///   a mono signal never pays the stereo processing cost.
/// * **Aliasing:** `InPlace` reads are copied into the scratch before any
///   output write, so read/write always target disjoint buffers.
#[inline(always)]
pub(super) fn extract_channels<'a>(
    port_pair: &mut PortPair<'a>,
    buf_host_l: &mut [f32],
    buf_host_r: &mut [f32],
    active_channel_count: &AtomicU32,
    process_mono: &mut bool,
    n_samples: usize,
) -> Result<Option<ChannelResult<'a>>, PluginError> {
    let Some(channel_pairs) = port_pair.channels()?.into_f32() else {
        return Ok(None);
    };

    let mut channel_iter = channel_pairs.into_iter();
    let pair_l = channel_iter.next();
    let pair_r = channel_iter.next();

    // A port is stereo-capable only when channel R actually carries an input.
    // `OutputOnly` R (mono-in/stereo-out) stays on the prioritized mono path.
    let has_r_input = matches!(
        pair_r,
        Some(ChannelPair::InputOutput(..) | ChannelPair::InPlace(_) | ChannelPair::InputOnly(_))
    );

    let channel_count = if pair_r.is_some() { 2 } else { 1 };
    if active_channel_count.load(Ordering::Relaxed) != channel_count {
        active_channel_count.store(channel_count, Ordering::Relaxed);
    }

    #[cfg(feature = "dual-mono")]
    {
        *process_mono = !has_r_input;
    }
    #[cfg(not(feature = "dual-mono"))]
    {
        let _ = has_r_input;
        *process_mono = true;
    }

    let mut out_l: Option<&mut [f32]> = None;
    let mut out_r: Option<&mut [f32]> = None;

    if let Some(pair) = pair_l {
        match pair {
            ChannelPair::InputOutput(i, o) => {
                buf_host_l[..n_samples].copy_from_slice(&i[..n_samples]);
                out_l = Some(o);
            }
            ChannelPair::InPlace(io) => {
                buf_host_l[..n_samples].copy_from_slice(&io[..n_samples]);
                out_l = Some(io);
            }
            ChannelPair::InputOnly(i) => {
                buf_host_l[..n_samples].copy_from_slice(&i[..n_samples]);
            }
            ChannelPair::OutputOnly(o) => {
                buf_host_l[..n_samples].fill(0.0);
                out_l = Some(o);
            }
        }
    } else {
        buf_host_l[..n_samples].fill(0.0);
    }

    if let Some(pair) = pair_r {
        match pair {
            ChannelPair::InputOutput(i, o) => {
                buf_host_r[..n_samples].copy_from_slice(&i[..n_samples]);
                out_r = Some(o);
            }
            ChannelPair::InPlace(io) => {
                buf_host_r[..n_samples].copy_from_slice(&io[..n_samples]);
                out_r = Some(io);
            }
            ChannelPair::InputOnly(i) => {
                buf_host_r[..n_samples].copy_from_slice(&i[..n_samples]);
            }
            ChannelPair::OutputOnly(o) => {
                // T-P2.4.3: No R input: process_mono is active. Downstream DSP
                // never reads buf_host_r; the stereo output mirror is applied
                // lazily when writing host out_r. Speculative copy eliminated.
                let _ = buf_host_r;
                out_r = Some(o);
            }
        }
    } else {
        // T-P2.4.3: No R port: process_mono is active. Downstream DSP never reads
        // buf_host_r. Speculative copy eliminated.
        let _ = buf_host_r;
    }

    Ok(Some((out_l, out_r)))
}

/// Slices and copies the input channel into the pre-allocated scratch buffer for an oversize slice.
#[inline(always)]
pub(super) fn copy_channel_input(
    pair: Option<&ChannelPair<f32>>,
    scratch: &mut [f32],
    slice_start: usize,
    slice_len: usize,
) {
    if let Some(pair) = pair {
        match pair {
            ChannelPair::InputOutput(i, _) | ChannelPair::InputOnly(i) => {
                let avail = i.len().saturating_sub(slice_start).min(slice_len);
                scratch[..avail].copy_from_slice(&i[slice_start..slice_start + avail]);
                if avail < slice_len {
                    scratch[avail..slice_len].fill(0.0);
                }
            }
            ChannelPair::InPlace(io) => {
                let avail = io.len().saturating_sub(slice_start).min(slice_len);
                scratch[..avail].copy_from_slice(&io[slice_start..slice_start + avail]);
                if avail < slice_len {
                    scratch[avail..slice_len].fill(0.0);
                }
            }
            ChannelPair::OutputOnly(_) => {
                scratch[..slice_len].fill(0.0);
            }
        }
    } else {
        scratch[..slice_len].fill(0.0);
    }
}

/// Extracts a mutable sub-slice for the output channel for an oversize slice.
#[inline(always)]
pub(super) fn get_channel_output<'a>(
    pair: Option<&'a mut ChannelPair<f32>>,
    slice_start: usize,
    slice_len: usize,
) -> Option<&'a mut [f32]> {
    let slice_end = slice_start + slice_len;
    match pair? {
        ChannelPair::InputOutput(_, o) | ChannelPair::OutputOnly(o) => {
            let end = slice_end.min(o.len());
            if slice_start < end {
                Some(&mut o[slice_start..end])
            } else {
                None
            }
        }
        ChannelPair::InPlace(io) => {
            let end = slice_end.min(io.len());
            if slice_start < end {
                Some(&mut io[slice_start..end])
            } else {
                None
            }
        }
        ChannelPair::InputOnly(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clack_host::prelude::*;

    const N: usize = 8;

    fn extract(
        ins: &mut [&mut [f32]],
        outs: &mut [&mut [f32]],
    ) -> (Vec<f32>, Vec<f32>, Option<usize>, Option<usize>, bool, u32) {
        let mut input_ports = AudioPorts::with_capacity(ins.len(), 1);
        let mut output_ports = AudioPorts::with_capacity(outs.len(), 1);
        let mut buf_host_l = vec![f32::NAN; N];
        let mut buf_host_r = vec![f32::NAN; N];
        let mut process_mono = false;
        let active_channel_count = AtomicU32::new(0);

        let (out_l_idx, out_r_idx) = {
            let input_buffers = input_ports.with_input_buffers([AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_input_only(
                    ins.iter_mut().map(InputChannel::constant),
                ),
            }]);
            let output_buffers = output_ports.with_output_buffers([AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(outs.iter_mut().map(|s| &mut **s)),
            }]);
            let frames_count = input_buffers.min_available_frames_with(&output_buffers);
            let raw_inputs = input_buffers.as_raw_buffers();
            let raw_outputs = output_buffers.into_raw_buffers();
            // SAFETY: `raw_inputs`/`raw_outputs` hold the `clap_audio_buffer`
            // structs whose channel pointers reference the caller-owned `ins`/
            // `outs` buffers (alive for the whole scope), and `frames_count` is
            // bounded by every channel length (validated by the buffers above).
            let mut audio = unsafe {
                clack_plugin::process::Audio::from_raw_buffers(
                    raw_inputs,
                    raw_outputs,
                    frames_count,
                )
            };
            let mut port_pair = audio.port_pair(0).unwrap();

            let result = extract_channels(
                &mut port_pair,
                &mut buf_host_l,
                &mut buf_host_r,
                &active_channel_count,
                &mut process_mono,
                N,
            )
            .expect("extract_channels failed");

            let (out_l, out_r) = result.unwrap();
            (
                out_l.map(|o| o.as_ptr() as usize),
                out_r.map(|o| o.as_ptr() as usize),
            )
        };

        (
            buf_host_l,
            buf_host_r,
            out_l_idx,
            out_r_idx,
            process_mono,
            active_channel_count.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn stereo_input_output_reads_each_channel_independently() {
        let mut in_l = [0.1f32; N];
        let mut in_r = [0.2f32; N];
        let mut out_l = [0.0f32; N];
        let mut out_r = [0.0f32; N];
        let out_l_ptr = out_l.as_ptr() as usize;
        let out_r_ptr = out_r.as_ptr() as usize;
        let mut ins = [in_l.as_mut_slice(), in_r.as_mut_slice()];
        let mut outs = [out_l.as_mut_slice(), out_r.as_mut_slice()];

        let (buf_l, buf_r, ol, or, process_mono, count) = extract(&mut ins, &mut outs);

        assert_eq!(buf_l, vec![0.1; N]);
        assert_eq!(buf_r, vec![0.2; N]);
        assert_eq!(ol, Some(out_l_ptr));
        assert_eq!(or, Some(out_r_ptr));
        #[cfg(feature = "dual-mono")]
        assert!(!process_mono, "stereo port must start in stereo mode");
        #[cfg(not(feature = "dual-mono"))]
        assert!(process_mono, "lean build forces the mono path");
        assert_eq!(count, 2);
    }

    #[test]
    fn mono_port_avoids_speculative_r_copy_and_stays_mono() {
        let mut in_l = [0.5f32; N];
        let mut out_l = [0.0f32; N];
        let out_l_ptr = out_l.as_ptr() as usize;
        let mut ins = [in_l.as_mut_slice()];
        let mut outs = [out_l.as_mut_slice()];

        let (buf_l, buf_r, ol, or, process_mono, count) = extract(&mut ins, &mut outs);

        assert_eq!(buf_l, vec![0.5; N]);
        assert!(
            buf_r.iter().all(|x| x.is_nan()),
            "buf_host_r must remain untouched on mono input"
        );
        assert_eq!(ol, Some(out_l_ptr));
        assert_eq!(or, None);
        assert!(process_mono, "mono port must stay on the mono path");
        assert_eq!(count, 1);
    }

    #[test]
    fn mono_in_stereo_out_output_only_r_lazy_mirrors_l() {
        let mut in_l = [0.3f32; N];
        let mut out_l = [0.0f32; N];
        let mut out_r = [0.0f32; N];
        let out_l_ptr = out_l.as_ptr() as usize;
        let out_r_ptr = out_r.as_ptr() as usize;
        let mut ins = [in_l.as_mut_slice()];
        let mut outs = [out_l.as_mut_slice(), out_r.as_mut_slice()];

        let (buf_l, buf_r, ol, or, process_mono, count) = extract(&mut ins, &mut outs);

        assert_eq!(buf_l, vec![0.3; N]);
        assert!(
            buf_r.iter().all(|x| x.is_nan()),
            "buf_host_r must remain untouched on mono input; lazy mirror happens at host out_r"
        );
        assert_eq!(ol, Some(out_l_ptr));
        assert_eq!(or, Some(out_r_ptr));
        assert!(process_mono, "no R input => mono broadcast to R output");
        assert_eq!(count, 2);
    }

    #[test]
    fn stereo_in_place_reads_before_writing_and_detects_aliasing() {
        let mut shared_l = [0.4f32; N];
        let mut shared_r = [0.7f32; N];
        let l_ptr = shared_l.as_ptr() as usize;
        let r_ptr = shared_r.as_ptr() as usize;

        let mut buf_host_l = vec![f32::NAN; N];
        let mut buf_host_r = vec![f32::NAN; N];
        let mut process_mono = false;
        let active_channel_count = AtomicU32::new(0);

        let mut in_ptrs = [shared_l.as_mut_ptr(), shared_r.as_mut_ptr()];
        let mut out_ptrs = [shared_l.as_mut_ptr(), shared_r.as_mut_ptr()];

        let raw_inputs = [clap_sys::audio_buffer::clap_audio_buffer {
            data32: in_ptrs.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        }];
        let mut raw_outputs = [clap_sys::audio_buffer::clap_audio_buffer {
            data32: out_ptrs.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        }];

        let (ol, or) = {
            // SAFETY: `raw_inputs`/`raw_outputs` point into the stack arrays
            // above, which stay alive for this scope, and `N` matches their
            // channel capacity.
            let mut audio = unsafe {
                clack_plugin::process::Audio::from_raw_buffers(
                    &raw_inputs,
                    &mut raw_outputs,
                    N as u32,
                )
            };
            let mut port_pair = audio.port_pair(0).unwrap();

            let result = extract_channels(
                &mut port_pair,
                &mut buf_host_l,
                &mut buf_host_r,
                &active_channel_count,
                &mut process_mono,
                N,
            )
            .expect("extract_channels failed");

            let (out_l, out_r) = result.unwrap();
            (
                out_l.map(|o| o.as_ptr() as usize),
                out_r.map(|o| o.as_ptr() as usize),
            )
        };

        assert_eq!(buf_host_l, vec![0.4; N]);
        assert_eq!(buf_host_r, vec![0.7; N]);
        assert_eq!(ol, Some(l_ptr));
        assert_eq!(or, Some(r_ptr));
        #[cfg(feature = "dual-mono")]
        assert!(!process_mono);
        #[cfg(not(feature = "dual-mono"))]
        assert!(process_mono);
        assert_eq!(active_channel_count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn stereo_input_only_r_reads_input_without_output() {
        let mut in_l = [0.1f32; N];
        let mut in_r = [0.9f32; N];
        let mut out_l = [0.0f32; N];
        let out_l_ptr = out_l.as_ptr() as usize;
        let mut ins = [in_l.as_mut_slice(), in_r.as_mut_slice()];
        let mut outs = [out_l.as_mut_slice()];

        let (buf_l, buf_r, ol, or, process_mono, count) = extract(&mut ins, &mut outs);

        assert_eq!(buf_l, vec![0.1; N]);
        assert_eq!(buf_r, vec![0.9; N]);
        assert_eq!(ol, Some(out_l_ptr));
        assert_eq!(or, None);
        #[cfg(feature = "dual-mono")]
        assert!(!process_mono, "a real R input marks the port stereo");
        #[cfg(not(feature = "dual-mono"))]
        assert!(process_mono, "lean build forces the mono path");
        assert_eq!(count, 2);
    }

    #[test]
    fn stereo_output_only_uses_l_as_input() {
        let mut out_l = [0.0f32; N];
        let mut out_r = [0.0f32; N];
        let out_l_ptr = out_l.as_ptr() as usize;
        let out_r_ptr = out_r.as_ptr() as usize;
        let mut ins: [&mut [f32]; 0] = [];
        let mut outs = [out_l.as_mut_slice(), out_r.as_mut_slice()];

        let (buf_l, buf_r, ol, or, process_mono, count) = extract(&mut ins, &mut outs);

        assert_eq!(buf_l, vec![0.0; N]);
        assert!(
            buf_r.iter().all(|x| x.is_nan()),
            "buf_host_r must remain untouched on mono output-only; lazy mirror happens at host out_r"
        );
        assert_eq!(ol, Some(out_l_ptr));
        assert_eq!(or, Some(out_r_ptr));
        assert!(process_mono);
        assert_eq!(count, 2);
    }
}
