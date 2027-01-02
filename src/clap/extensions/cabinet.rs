// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Single Cabinet Slot domain contracts, off-RT WAV/NAM/NAMB builders, and RT wrapper.
//!
//! The cabinet slot hosts strictly **one** cabinet asset at a time:
//! - `.wav` impulse response ([`CabSimPair`], partitioned UPOLS convolution)
//! - `.nam` / `.namb` 1-in/1-out or 1-in/2-out neural cabinet model ([`CabNamSlot`])
//!
//! Architecture metadata (`gear_type`, `gear_make`, `gear_model`) is treated strictly as
//! display/hint metadata — compatible 1-in/1-out or 1-in/2-out models are never rejected based on tags.
//! WaveNet post-stack `config.head` is supported via the engine's canonical
//! `PostStackHead` builder; topologies outside 1-in/1-out and 1-in/2-out (for example MIMO
//! `in_channels != 1` or `num_output_channels > 2`) are rejected fail-closed in the cabinet slot
//! without affecting the amp slot.
//!
//! Cabinet neural models run at unity gain without applying amp-slot calibration
//! (`input_level_dbu`, `output_level_dbu`, `loudness`) or WAV `IrLevelPolicy`.

mod builder;

pub use crate::clap::plugin::retired_box::CabMixBuf;
use crate::clap::plugin::retired_box::RetiredBox;
pub use builder::build_cab_nam_from_bytes;
#[cfg(test)]
pub use builder::build_cab_nam_slot_for_host;
use builder::prewarm_model_to_completion;
pub(crate) use builder::{build_cab_nam_from_cold, build_cab_nam_from_shared};
use neural_amp_modeler_rs::common::spsc::GcItem;
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimPair;
use neural_amp_modeler_rs::dsp::pipeline::MAX_RESAMP_BUF;
use neural_amp_modeler_rs::dsp::resampling::{MAX_STREAM_BLOCK, StreamingResampleBuffer};
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Supported file formats for the single cabinet slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CabAssetKind {
    /// Standard PCM/IEEE-float WAV cabinet impulse response.
    #[default]
    WavIr,
    /// Upstream NAM JSON neural cabinet model (`.nam`).
    NamModel,
    /// Rust-native binary NAM cabinet model (`.namb`).
    NambModel,
}

impl CabAssetKind {
    /// Detects the cabinet asset format from its path extension (case-insensitive).
    #[must_use]
    pub fn detect_from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("wav") {
            Some(Self::WavIr)
        } else if ext.eq_ignore_ascii_case("nam") {
            Some(Self::NamModel)
        } else if ext.eq_ignore_ascii_case("namb") {
            Some(Self::NambModel)
        } else {
            None
        }
    }

    /// Short uppercase format badge for UI display and diagnostics.
    #[must_use]
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::WavIr => "WAV",
            Self::NamModel => "NAM",
            Self::NambModel => "NAMB",
        }
    }

    /// Whether this cabinet asset runs neural inference rather than WAV convolution.
    #[must_use]
    pub const fn is_neural(self) -> bool {
        !matches!(self, Self::WavIr)
    }

    /// Encodes as `u8` for lock-free atomic UI publication (`0 = none`).
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::WavIr => 1,
            Self::NamModel => 2,
            Self::NambModel => 3,
        }
    }

    /// Decodes from atomic `u8` (`0` or unknown -> `None`).
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::WavIr),
            2 => Some(Self::NamModel),
            3 => Some(Self::NambModel),
            _ => None,
        }
    }
}

/// Optional display metadata extracted from a neural cabinet model (hint/UI only).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CabNamMeta {
    /// Asset kind (`NamModel` or `NambModel`).
    pub kind: CabAssetKind,
    /// Primary model architecture string (`Linear`, `LSTM`, `WaveNet`, `Sequential`, etc.).
    pub architecture: String,
    /// Native sample rate declared by the model in Hz.
    pub sample_rate: u32,
    /// Model receptive field in native samples.
    pub receptive_field: usize,
    /// Optional declared `gear_type` tag (informational only; never gates loading).
    pub gear_type: Option<String>,
    /// Optional declared `gear_make` tag.
    pub gear_make: Option<String>,
    /// Optional declared `gear_model` tag.
    pub gear_model: Option<String>,
    /// Estimated weight footprint in bytes (`model_l` + `model_r`).
    pub memory_bytes: usize,
}

/// Snapshot metadata published to ColdShared for disambiguated GUI display.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CabUiMeta {
    /// Asset format in the slot.
    pub kind: CabAssetKind,
    /// Basename for primary display.
    pub file_name: String,
    /// Compact parent-qualified path label (e.g., `dirA/cab.wav`) for collision clarity.
    pub disambiguated_name: String,
    /// Native asset sample rate (Hz).
    pub source_rate: u32,
    /// Status summary (`128 spl • 48k` for WAV or `WaveNet • 48k` for NAM).
    pub status_summary: String,
    /// Optional `gear_type` / model subtitle.
    pub gear_summary: Option<String>,
}

impl CabUiMeta {
    /// Builds display metadata for a WAV cabinet IR without double-applying amp tags.
    #[must_use]
    pub fn from_wav(path: &Path, num_samples: usize, source_rate: u32) -> Self {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let rate_k = (source_rate as f32) / 1000.0;
        Self {
            kind: CabAssetKind::WavIr,
            file_name,
            disambiguated_name: disambiguated_cab_label(path),
            source_rate,
            status_summary: format!("{num_samples} spl • {rate_k:.1}k"),
            gear_summary: None,
        }
    }

    /// Builds display metadata for a `.nam`/`.namb` neural cabinet model.
    #[must_use]
    pub fn from_nam(path: &Path, meta: &CabNamMeta) -> Self {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let rate_k = (meta.sample_rate as f32) / 1000.0;
        let mut gear_parts = Vec::new();
        if let Some(ref gt) = meta.gear_type
            && !gt.trim().is_empty()
        {
            gear_parts.push(gt.trim().to_owned());
        }
        if let Some(ref gm) = meta.gear_model
            && !gm.trim().is_empty()
        {
            gear_parts.push(gm.trim().to_owned());
        } else if let Some(ref mk) = meta.gear_make
            && !mk.trim().is_empty()
        {
            gear_parts.push(mk.trim().to_owned());
        }
        Self {
            kind: meta.kind,
            file_name,
            disambiguated_name: disambiguated_cab_label(path),
            source_rate: meta.sample_rate,
            status_summary: format!("{} • {rate_k:.1}k [1x1]", meta.architecture),
            gear_summary: if gear_parts.is_empty() {
                None
            } else {
                Some(gear_parts.join(" • "))
            },
        }
    }
}

/// Neural cabinet processor state stored inside [`CabSlotDsp::NamModel`].
///
/// Kept unboxed intentionally so RT GC retirement decomposes its heap-allocated
/// members (`model_l`, `model_r`, `stream`, `mono_mix_buf`) directly into
/// [`GcItem::Model`], [`GcItem::Streaming`], and [`RetiredBox::CabMixBuf`] with
/// **zero** audio-thread deallocations and no engine changes.
pub struct CabNamSlot {
    /// Left-channel (or coupled `1 -> 2`) neural cabinet model.
    pub model_l: Box<StaticModel>,
    /// Independent right-channel clone for dual-mono `1 -> 1` stereo (`None` for mono or `1 -> 2`).
    pub model_r: Option<Box<StaticModel>>,
    /// Dedicated bidirectional host<->model streaming resampler (strict block cardinality).
    pub stream: Box<StreamingResampleBuffer>,
    /// Pre-allocated mono-downmix scratch (`0.5 * (L + R)`) for `1 -> 2` models fed stereo audio.
    /// Retired off-RT via [`RetiredBox::CabMixBuf`] so no heap drop ever runs on the audio thread.
    pub mono_mix_buf: Option<Box<CabMixBuf>>,
    /// Worst-case model-rate chunk size configured on `model_l` (and `model_r`).
    pub max_model_block: usize,
    /// Native sample rate of the neural cabinet model (Hz).
    pub model_rate: u32,
    /// Host sample rate this slot's resampler was built for (Hz).
    pub host_rate: u32,
    /// Host-rate group delay introduced by `stream` (`0` when `host_rate == model_rate`).
    pub latency_samples: u32,
    /// Receptive field in native samples (reported for diagnostics/tail estimate).
    pub receptive_field: usize,
    /// Maximum tail drain budget in host-rate samples after input gate closure.
    pub tail_budget: usize,
    /// Remaining tail samples eligible for draining when the gate is closed.
    pub remaining_tail: usize,
}

impl CabNamSlot {
    /// Returns `true` when the active neural cabinet is a coupled `1 -> 2` model.
    #[inline]
    #[must_use]
    pub fn is_stereo_out(&self) -> bool {
        self.model_l.num_output_channels() == 2
    }

    /// Host-rate algorithmic latency contributed by this neural cabinet slot.
    #[inline]
    #[must_use]
    pub fn latency_samples(&self) -> u32 {
        self.latency_samples
    }

    /// Advertised host-rate tail length for CLAP `HostTail`.
    #[inline]
    #[must_use]
    pub fn tail_samples(&self) -> u32 {
        self.tail_budget.min(u32::MAX as usize) as u32
    }

    /// Remaining tail samples for gate-closed draining.
    #[inline]
    #[must_use]
    pub fn remaining_tail_samples(&self) -> usize {
        self.remaining_tail
    }

    /// Rearms the tail budget on active audio input.
    #[inline]
    pub fn rearm_tail(&mut self) {
        self.remaining_tail = self.tail_budget;
    }

    /// Off-RT full reset and convergence prewarm (used only during `activate()`
    /// when a preserved neural cabinet slot crosses deactivate/activate).
    /// Never called from the audio thread (`process()` or `processor::reset()`).
    pub(crate) fn reset_and_prewarm_off_rt(&mut self) {
        self.stream.reset();
        prewarm_model_to_completion(&mut self.model_l);
        if let Some(ref mut mr) = self.model_r {
            prewarm_model_to_completion(mr);
        }
        self.remaining_tail = 0;
    }

    /// Processes `n_samples` frames cleanly via `StreamingResampleBuffer` with zero RT allocs.
    ///
    /// For `1 -> 1` cabinets, preserves independent dual-mono `L/R` (or mono mirror).
    /// For `1 -> 2` cabinets fed stereo input (`!process_mono`), averages input channels
    /// `0.5 * (L + R)` before running the coupled model into disjoint `out_l`/`out_r`.
    ///
    /// `in_l`/`in_r` must NOT alias `out_l`/`out_r` and all slices must have length >= `n_samples`.
    #[inline]
    pub fn process_block(
        &mut self,
        in_l: &[f32],
        in_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        n_samples: usize,
        process_mono: bool,
    ) {
        if n_samples == 0 {
            return;
        }
        let max_chunk = self.stream.max_block().max(1);
        let max_model_block = self.max_model_block;
        let model_l = &mut self.model_l;
        let model_r = &mut self.model_r;
        let mono_mix_buf = &mut self.mono_mix_buf;
        let is_one_to_two = model_l.in_channels() == 1 && model_l.num_output_channels() == 2;
        let mut offset = 0usize;
        while offset < n_samples {
            let end = (offset + max_chunk).min(n_samples);
            self.stream.process(
                &in_l[offset..end],
                &in_r[offset..end],
                &mut out_l[offset..end],
                &mut out_r[offset..end],
                |ml_in, mr_in, ml_out, mr_out| {
                    let n_mod = ml_out
                        .len()
                        .min(ml_in.len())
                        .min(mr_in.len())
                        .min(mr_out.len());
                    if n_mod == 0 || max_model_block == 0 {
                        return 0;
                    }
                    if is_one_to_two {
                        let chunk_cap = if process_mono {
                            max_model_block
                        } else {
                            let mix_len = mono_mix_buf.as_deref().map_or(0, CabMixBuf::len);
                            max_model_block.min(mix_len)
                        };
                        if chunk_cap == 0 {
                            return 0;
                        }
                        let mut sub_off = 0usize;
                        while sub_off < n_mod {
                            let sub_n = (n_mod - sub_off).min(chunk_cap);
                            let sub_end = sub_off + sub_n;
                            let in_ptr = if process_mono {
                                ml_in[sub_off..sub_end].as_ptr()
                            } else {
                                let Some(mix) = mono_mix_buf.as_deref_mut() else {
                                    return sub_off;
                                };
                                let mix_slice = &mut mix.as_mut_slice()[..sub_n];
                                for ((dst, &l), &r) in mix_slice
                                    .iter_mut()
                                    .zip(&ml_in[sub_off..sub_end])
                                    .zip(&mr_in[sub_off..sub_end])
                                {
                                    *dst = 0.5 * (l + r);
                                }
                                mix_slice.as_ptr()
                            };
                            let in_ptrs = [in_ptr];
                            let out_ptrs = [
                                ml_out[sub_off..sub_end].as_mut_ptr(),
                                mr_out[sub_off..sub_end].as_mut_ptr(),
                            ];
                            // SAFETY: `in_ptrs` holds 1 valid mono buffer covering at least
                            // `sub_n` frames (`sub_n <= mix.len()` in stereo mode and
                            // `sub_n <= max_model_block`), and `out_ptrs` holds 2 disjoint
                            // writable stereo planes covering `sub_n` frames.
                            unsafe {
                                model_l.process_raw(in_ptrs.as_ptr(), out_ptrs.as_ptr(), sub_n);
                            }
                            sub_off = sub_end;
                        }
                    } else {
                        let mut sub_off = 0usize;
                        while sub_off < n_mod {
                            let sub_n = (n_mod - sub_off).min(max_model_block);
                            let sub_end = sub_off + sub_n;
                            model_l
                                .process(&ml_in[sub_off..sub_end], &mut ml_out[sub_off..sub_end]);
                            if !process_mono {
                                if let Some(mr) = model_r.as_mut() {
                                    mr.process(
                                        &mr_in[sub_off..sub_end],
                                        &mut mr_out[sub_off..sub_end],
                                    );
                                } else {
                                    mr_out[sub_off..sub_end]
                                        .copy_from_slice(&ml_out[sub_off..sub_end]);
                                }
                            } else {
                                mr_out[sub_off..sub_end].copy_from_slice(&ml_out[sub_off..sub_end]);
                            }
                            sub_off = sub_end;
                        }
                    }
                    n_mod
                },
            );
            offset = end;
        }
    }

    /// Drains up to `n_samples` tail frames using zero input without re-arming tail budget.
    #[inline]
    pub fn drain_tail(
        &mut self,
        zero_l: &[f32],
        zero_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
        n_samples: usize,
        process_mono: bool,
    ) -> usize {
        let count = n_samples.min(self.remaining_tail);
        if count == 0 {
            return 0;
        }
        self.process_block(zero_l, zero_r, out_l, out_r, count, process_mono);
        self.remaining_tail -= count;
        count
    }

    /// Retires all owned heap allocations into `GcItem` / `RetiredBox` sinks off-RT. RT-safe.
    #[inline]
    pub(crate) fn retire_to_gc_and_box(
        self,
        mut gc_sink: impl FnMut(GcItem),
        mut box_sink: impl FnMut(RetiredBox),
    ) {
        gc_sink(GcItem::Model(self.model_l));
        if let Some(mr) = self.model_r {
            gc_sink(GcItem::Model(mr));
        }
        gc_sink(GcItem::Streaming(self.stream));
        if let Some(buf) = self.mono_mix_buf {
            box_sink(RetiredBox::CabMixBuf(buf));
        }
    }
}

/// Exclusive occupant of the single Cabinet Slot (`WAV IR` OR `NAM/NAMB`).
pub enum CabSlotDsp {
    /// Partitioned UPOLS convolution engine pair from a `.wav` IR.
    WavIr(Box<CabSimPair>),
    /// 1-in/1-out or 1-in/2-out neural cabinet model from a `.nam` or `.namb` file.
    NamModel(CabNamSlot),
}

impl CabSlotDsp {
    /// Host-rate latency contributed by the active cabinet in samples.
    #[inline]
    #[must_use]
    pub fn latency_samples(&self) -> u32 {
        match self {
            Self::WavIr(pair) => pair.partition_size() as u32,
            Self::NamModel(nam) => nam.latency_samples(),
        }
    }

    /// Host-rate tail length for CLAP `HostTail`.
    #[inline]
    #[must_use]
    pub fn tail_samples(&self) -> u32 {
        match self {
            Self::WavIr(pair) => (pair.l.num_partitions() * pair.l.latency_samples()) as u32,
            Self::NamModel(nam) => nam.tail_samples(),
        }
    }

    /// Host sample rate this cabinet resource was constructed for.
    #[inline]
    #[must_use]
    pub fn host_sample_rate(&self) -> u32 {
        match self {
            Self::WavIr(pair) => pair.sample_rate,
            Self::NamModel(nam) => nam.host_rate,
        }
    }

    /// Remaining tail samples eligible for draining during noise-gate closure.
    #[inline]
    #[must_use]
    pub fn remaining_tail_samples(&self, process_mono: bool) -> usize {
        match self {
            Self::WavIr(pair) => {
                if pair.l.is_passthrough() && pair.r.is_passthrough() {
                    0
                } else if !process_mono {
                    pair.remaining_tail_samples()
                } else {
                    pair.l.remaining_tail_samples()
                }
            }
            Self::NamModel(nam) => nam.remaining_tail_samples(),
        }
    }

    /// Resets WAV convolution FDL/FIFO state in place on the audio thread.
    /// Does NOT touch `NamModel` — neural cabinet transitions rebuild off-RT
    /// instead of calling `prewarm_reset()`/`prewarm_step()` on RT.
    #[inline]
    pub fn reset_wav_ir(&mut self) {
        if let Self::WavIr(pair) = self {
            pair.l.reset();
            pair.r.reset();
        }
    }

    /// Resets the cabinet slot off the audio thread (used only in `activate()`),
    /// completing neural stabilization before the first RT callback.
    pub(crate) fn reset_and_prewarm_off_rt(&mut self) {
        match self {
            Self::WavIr(pair) => {
                pair.l.reset();
                pair.r.reset();
            }
            Self::NamModel(nam) => nam.reset_and_prewarm_off_rt(),
        }
    }

    /// Whether this cabinet slot matches the host audio configuration without rebuilding
    /// during deactivation -> reactivation quantum renegotiation (`WavIr` reuses existing partition).
    #[inline]
    #[must_use]
    pub fn is_compatible_with_host(&self, host_rate: u32, max_block: usize) -> bool {
        match self {
            Self::WavIr(pair) => pair.sample_rate == host_rate,
            Self::NamModel(nam) => {
                let required = max_block.clamp(1, MAX_STREAM_BLOCK.min(MAX_RESAMP_BUF));
                let required_model =
                    StreamingResampleBuffer::max_model_samples(required, host_rate, nam.model_rate);
                nam.host_rate == host_rate
                    && nam.stream.max_block() >= required
                    && nam.max_model_block >= required_model
                    && (!nam.is_stereo_out()
                        || nam
                            .mono_mix_buf
                            .as_deref()
                            .is_some_and(|b| b.len() >= required_model))
            }
        }
    }

    /// Whether a pre-built staged cabinet matches the exact initial activation host rate
    /// and block partition size (used for `staged_restore` / `staged_swap` before first `activate()`).
    #[inline]
    #[must_use]
    pub fn is_exact_host_config(&self, host_rate: u32, max_block: usize) -> bool {
        match self {
            Self::WavIr(pair) => {
                pair.sample_rate == host_rate && pair.partition_size() == max_block
            }
            Self::NamModel(nam) => {
                let required = max_block.clamp(1, MAX_STREAM_BLOCK.min(MAX_RESAMP_BUF));
                let required_model =
                    StreamingResampleBuffer::max_model_samples(required, host_rate, nam.model_rate);
                nam.host_rate == host_rate
                    && nam.stream.max_block() >= required
                    && nam.max_model_block >= required_model
                    && (!nam.is_stereo_out()
                        || nam
                            .mono_mix_buf
                            .as_deref()
                            .is_some_and(|b| b.len() >= required_model))
            }
        }
    }

    /// Retires all heap-allocated DSP objects off-RT without dropping anything on the audio thread.
    #[inline]
    pub(crate) fn retire_to_gc_and_box(
        self,
        mut gc_sink: impl FnMut(GcItem),
        box_sink: impl FnMut(RetiredBox),
    ) {
        match self {
            Self::WavIr(pair) => gc_sink(GcItem::CabSimPair(pair)),
            Self::NamModel(nam) => nam.retire_to_gc_and_box(gc_sink, box_sink),
        }
    }
}

/// Formats a compact collision-resistant label (`parent/file.ext` or `file.ext`) from `path`.
#[must_use]
pub fn disambiguated_cab_label(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    if let Some(parent_name) = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        && !parent_name.is_empty()
    {
        return format!("{parent_name}/{file_name}");
    }
    file_name
}

#[cfg(test)]
#[path = "cabinet_test.rs"]
mod tests;
