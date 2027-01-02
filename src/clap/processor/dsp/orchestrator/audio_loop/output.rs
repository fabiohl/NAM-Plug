// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! Fused output sanitization, SIMD peak/RMS metrics, and host buffer transfers.

#[cfg(test)]
use neural_amp_modeler_rs::math::dsp::sanitize_copy_peak;

#[cfg(test)]
#[inline(always)]
fn compute_sum_sq(samples: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for &s in samples {
        sum += s * s;
    }
    sum
}

/// Computes absolute peak and sum of squared samples over an input slice.
///
/// Non-finite samples (NaN and ±inf) contribute nothing to either metric, matching
/// the sanitizing copy kernels.
#[inline]
pub(crate) fn compute_peak_and_sum_sq(samples: &[f32]) -> (f32, f32) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `x86-64-v3` baseline guarantees AVX2 and FMA unconditionally.
        unsafe { compute_peak_and_sum_sq_avx2(samples) }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is guaranteed unconditionally on `aarch64`.
        unsafe { compute_peak_and_sum_sq_neon(samples) }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        compute_peak_and_sum_sq_scalar(samples)
    }
}

#[cfg(any(not(any(target_arch = "x86_64", target_arch = "aarch64")), test))]
#[inline(always)]
fn compute_peak_and_sum_sq_scalar(samples: &[f32]) -> (f32, f32) {
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f32;
    for &s in samples {
        let abs = s.abs();
        if abs.is_finite() {
            peak = peak.max(abs);
            sum_sq += abs * abs;
        }
    }
    (peak, sum_sq)
}

/// Horizontal max of an AVX2 register, reducing 8 lanes to one scalar.
///
/// # Safety
///
/// AVX2 must be available (guaranteed by the `x86-64-v3` baseline).
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn hmax_avx2(v: core::arch::x86_64::__m256) -> f32 {
    use core::arch::x86_64::*;
    let m128 = _mm_max_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
    let m64 = _mm_max_ps(m128, _mm_movehl_ps(m128, m128));
    let m32 = _mm_max_ss(m64, _mm_shuffle_ps(m64, m64, 0x55));
    _mm_cvtss_f32(m32)
}

/// Horizontal sum of an AVX2 register, reducing 8 lanes to one scalar.
///
/// # Safety
///
/// AVX2 must be available (guaranteed by the `x86-64-v3` baseline).
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn hsum_avx2(v: core::arch::x86_64::__m256) -> f32 {
    use core::arch::x86_64::*;
    let s128 = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
    let s64 = _mm_add_ps(s128, _mm_movehl_ps(s128, s128));
    let s32 = _mm_add_ss(s64, _mm_shuffle_ps(s64, s64, 0x55));
    _mm_cvtss_f32(s32)
}

/// AVX2/FMA peak and sum-of-squares over finite samples, 8 lanes per iteration.
///
/// # Safety
///
/// AVX2 and FMA must be available (guaranteed unconditionally on `x86_64` by the
/// crate's `x86-64-v3` baseline).
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn compute_peak_and_sum_sq_avx2(samples: &[f32]) -> (f32, f32) {
    use core::arch::x86_64::*;

    let len = samples.len();
    let mut i = 0;

    // SAFETY: the loop guard keeps every 8-lane load within `samples`
    // (`i + 8 <= len`). AVX2 and FMA are enabled by `#[target_feature]`.
    let (mut peak, mut sum_sq) = unsafe {
        let abs_mask = _mm256_set1_ps(f32::from_bits(0x7FFF_FFFF));
        let inf = _mm256_set1_ps(f32::INFINITY);
        let mut max_v = _mm256_setzero_ps();
        let mut sum_v = _mm256_setzero_ps();

        while i + 8 <= len {
            let v = _mm256_loadu_ps(samples.as_ptr().add(i));
            let abs = _mm256_and_ps(v, abs_mask);
            // `LT_OQ` is false for NaN and for ±inf, so both are masked out.
            let finite = _mm256_cmp_ps(abs, inf, _CMP_LT_OQ);
            let a = _mm256_and_ps(abs, finite);
            max_v = _mm256_max_ps(max_v, a);
            sum_v = _mm256_fmadd_ps(a, a, sum_v);
            i += 8;
        }

        (hmax_avx2(max_v), hsum_avx2(sum_v))
    };

    while i < len {
        let abs = samples[i].abs();
        if abs.is_finite() {
            peak = peak.max(abs);
            sum_sq += abs * abs;
        }
        i += 1;
    }

    (peak, sum_sq)
}

/// NEON/FMA peak and sum-of-squares over finite samples, 4 lanes per iteration.
///
/// # Safety
///
/// NEON is guaranteed unconditionally on `aarch64`.
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn compute_peak_and_sum_sq_neon(samples: &[f32]) -> (f32, f32) {
    use core::arch::aarch64::*;

    let len = samples.len();
    let mut i = 0;

    // SAFETY: the loop guard keeps every 4-lane load within `samples`
    // (`i + 4 <= len`). NEON is mandatory on `aarch64`.
    let (mut peak, mut sum_sq) = unsafe {
        let abs_mask = vdupq_n_u32(0x7FFF_FFFF);
        let inf_bits = vdupq_n_u32(0x7F80_0000);
        let mut max_v = vdupq_n_f32(0.0);
        let mut sum_v = vdupq_n_f32(0.0);

        while i + 4 <= len {
            let v = vld1q_f32(samples.as_ptr().add(i));
            let abs_bits = vandq_u32(vreinterpretq_u32_f32(v), abs_mask);
            // Unsigned `<` on the magnitude bits excludes ±inf and every NaN.
            let finite = vcltq_u32(abs_bits, inf_bits);
            let a = vreinterpretq_f32_u32(vandq_u32(abs_bits, finite));
            max_v = vmaxq_f32(max_v, a);
            sum_v = vfmaq_f32(sum_v, a, a);
            i += 4;
        }

        (vmaxvq_f32(max_v), vaddvq_f32(sum_v))
    };

    while i < len {
        let abs = samples[i].abs();
        if abs.is_finite() {
            peak = peak.max(abs);
            sum_sq += abs * abs;
        }
        i += 1;
    }

    (peak, sum_sq)
}

#[inline]
pub(crate) fn copy_silence_to_output(
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    output_offset: usize,
    n_samples: usize,
    _process_mono: bool,
) -> (f32, f32, f32, f32) {
    if let Some(o_l) = out_l {
        let end = (output_offset + n_samples).min(o_l.len());
        o_l[output_offset..end].fill(0.0);
    }
    if let Some(o_r) = out_r {
        let end = (output_offset + n_samples).min(o_r.len());
        o_r[output_offset..end].fill(0.0);
    }
    (0.0, 0.0, 0.0, 0.0)
}

/// Zeroes non-finite values (NaN and ±inf) and subnormals (`0 < |s| < f32::MIN_POSITIVE`)
/// using bitwise inspection so MXCSR FTZ/DAZ cannot misclassify subnormals as zero.
/// Signed zeros (`+0.0`, `-0.0`) and all normal values are preserved bit-exact.
#[inline(always)]
fn sanitize_sample_bits(s: f32) -> f32 {
    let abs_bits = s.to_bits() & 0x7FFF_FFFF;
    if abs_bits == 0 || (0x0080_0000..0x7F80_0000).contains(&abs_bits) {
        s
    } else {
        0.0
    }
}

/// Sanitizes non-finite values (NaN and ±inf -> `0.0`) and subnormals
/// (`0 < |s| < f32::MIN_POSITIVE` -> `+0.0`) while copying `src` to `dst` in a
/// single scalar pass, computing absolute peak and sum of squares simultaneously.
/// Signed zeros (`±0.0`) and normal values are preserved bit-exact.
#[cfg(any(not(any(target_arch = "x86_64", target_arch = "aarch64")), test))]
#[inline(always)]
pub(super) fn sanitize_copy_peak_sum_sq_scalar(src: &[f32], dst: &mut [f32]) -> (f32, f32) {
    let len = core::cmp::min(src.len(), dst.len());
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f32;
    for (&s, d) in src[..len].iter().zip(dst[..len].iter_mut()) {
        let clean = sanitize_sample_bits(s);
        *d = clean;
        peak = peak.max(clean.abs());
        sum_sq += clean * clean;
    }
    (peak, sum_sq)
}

/// Fused AVX2/FMA pass: sanitizes non-finite and subnormal samples to `+0.0`
/// (preserving `±0.0` and normal values bit-exact), stores to `dst`, and
/// accumulates both peak magnitude and sum of squares in 8-lane vectors.
///
/// Uses integer bit-pattern comparisons so MXCSR FTZ/DAZ cannot mask subnormals
/// or misclassify `-0.0`.
///
/// # Safety
///
/// `src` and `dst` must be valid slices. AVX2 and FMA must be available
/// (guaranteed unconditionally on `x86_64` by the crate's `x86-64-v3` baseline).
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn sanitize_copy_peak_sum_sq_avx2(src: &[f32], dst: &mut [f32]) -> (f32, f32) {
    use core::arch::x86_64::*;

    let len = core::cmp::min(src.len(), dst.len());
    if len == 0 {
        return (0.0, 0.0);
    }

    let mut i = 0;

    // SAFETY: the loop guards keep every 8-lane load/store within `src` and
    // `dst` (`i + 16 <= len` and `i + 8 <= len`). AVX2 and FMA are enabled by
    // `#[target_feature]`.
    let (mut peak, mut sum_sq) = unsafe {
        let abs_mask_i = _mm256_set1_epi32(0x7FFF_FFFF);
        let inf_i = _mm256_set1_epi32(0x7F80_0000);
        let min_normal_i = _mm256_set1_epi32(0x0080_0000);
        let zero_i = _mm256_setzero_si256();
        let mut max_v0 = _mm256_setzero_ps();
        let mut max_v1 = _mm256_setzero_ps();
        let mut sum_v0 = _mm256_setzero_ps();
        let mut sum_v1 = _mm256_setzero_ps();

        // Unroll 2x with independent accumulators to overlap the integer
        // bitwise subnormal check with the 4-cycle FMA dependency chain.
        while i + 16 <= len {
            let v0 = _mm256_loadu_ps(src.as_ptr().add(i));
            let v1 = _mm256_loadu_ps(src.as_ptr().add(i + 8));

            let abs_i0 = _mm256_and_si256(_mm256_castps_si256(v0), abs_mask_i);
            let abs_i1 = _mm256_and_si256(_mm256_castps_si256(v1), abs_mask_i);

            let finite0 = _mm256_cmpgt_epi32(inf_i, abs_i0);
            let finite1 = _mm256_cmpgt_epi32(inf_i, abs_i1);

            let is_sub0 = _mm256_and_si256(
                _mm256_cmpgt_epi32(abs_i0, zero_i),
                _mm256_cmpgt_epi32(min_normal_i, abs_i0),
            );
            let is_sub1 = _mm256_and_si256(
                _mm256_cmpgt_epi32(abs_i1, zero_i),
                _mm256_cmpgt_epi32(min_normal_i, abs_i1),
            );

            let keep_ps0 = _mm256_castsi256_ps(_mm256_andnot_si256(is_sub0, finite0));
            let keep_ps1 = _mm256_castsi256_ps(_mm256_andnot_si256(is_sub1, finite1));

            let clean0 = _mm256_and_ps(v0, keep_ps0);
            let clean1 = _mm256_and_ps(v1, keep_ps1);
            _mm256_storeu_ps(dst.as_mut_ptr().add(i), clean0);
            _mm256_storeu_ps(dst.as_mut_ptr().add(i + 8), clean1);

            let abs_clean0 = _mm256_and_ps(_mm256_castsi256_ps(abs_i0), keep_ps0);
            let abs_clean1 = _mm256_and_ps(_mm256_castsi256_ps(abs_i1), keep_ps1);
            max_v0 = _mm256_max_ps(max_v0, abs_clean0);
            max_v1 = _mm256_max_ps(max_v1, abs_clean1);
            sum_v0 = _mm256_fmadd_ps(clean0, clean0, sum_v0);
            sum_v1 = _mm256_fmadd_ps(clean1, clean1, sum_v1);

            i += 16;
        }

        let mut max_v = _mm256_max_ps(max_v0, max_v1);
        let mut sum_v = _mm256_add_ps(sum_v0, sum_v1);

        while i + 8 <= len {
            let src_ptr = src.as_ptr().add(i);
            let dst_ptr = dst.as_mut_ptr().add(i);
            let v = _mm256_loadu_ps(src_ptr);

            // Bitwise classification ignores FTZ/DAZ:
            //   abs_i == 0                          -> ±0.0 (preserved bit-exact)
            //   0 < abs_i < 0x0080_0000             -> subnormal (zeroed to +0.0)
            //   0x0080_0000 <= abs_i < 0x7F80_0000  -> normal (preserved)
            //   abs_i >= 0x7F80_0000                -> ±inf / NaN (zeroed to +0.0)
            let abs_i = _mm256_and_si256(_mm256_castps_si256(v), abs_mask_i);
            let finite = _mm256_cmpgt_epi32(inf_i, abs_i);
            let is_subnormal = _mm256_and_si256(
                _mm256_cmpgt_epi32(abs_i, zero_i),
                _mm256_cmpgt_epi32(min_normal_i, abs_i),
            );
            let keep = _mm256_andnot_si256(is_subnormal, finite);
            let keep_ps = _mm256_castsi256_ps(keep);
            let clean = _mm256_and_ps(v, keep_ps);
            _mm256_storeu_ps(dst_ptr, clean);

            let abs_clean = _mm256_and_ps(_mm256_castsi256_ps(abs_i), keep_ps);
            max_v = _mm256_max_ps(max_v, abs_clean);
            sum_v = _mm256_fmadd_ps(clean, clean, sum_v);

            i += 8;
        }

        (hmax_avx2(max_v), hsum_avx2(sum_v))
    };

    while i < len {
        let clean = sanitize_sample_bits(src[i]);
        dst[i] = clean;
        let a = clean.abs();
        if a > peak {
            peak = a;
        }
        sum_sq += clean * clean;
        i += 1;
    }

    (peak, sum_sq)
}

/// Fused NEON/FMA pass: sanitizes non-finite and subnormal samples to `+0.0`
/// (preserving `±0.0` and normal values bit-exact), stores to `dst`, and
/// accumulates both peak magnitude and sum of squares in 4-lane vectors.
///
/// # Safety
///
/// `src` and `dst` must be valid slices. NEON is guaranteed unconditionally on
/// `aarch64`.
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn sanitize_copy_peak_sum_sq_neon(src: &[f32], dst: &mut [f32]) -> (f32, f32) {
    use core::arch::aarch64::*;

    let len = core::cmp::min(src.len(), dst.len());
    if len == 0 {
        return (0.0, 0.0);
    }

    let mut i = 0;

    // SAFETY: the loop guard keeps every 4-lane load/store within `src` and
    // `dst` (`i + 4 <= len`). NEON is mandatory on `aarch64`.
    let (mut peak, mut sum_sq) = unsafe {
        let abs_mask = vdupq_n_u32(0x7FFF_FFFF);
        let inf_bits = vdupq_n_u32(0x7F80_0000);
        let min_normal_bits = vdupq_n_u32(0x0080_0000);
        let zero_u = vdupq_n_u32(0);
        let mut max_v = vdupq_n_f32(0.0);
        let mut sum_v = vdupq_n_f32(0.0);

        while i + 4 <= len {
            let src_ptr = src.as_ptr().add(i);
            let dst_ptr = dst.as_mut_ptr().add(i);
            let v = vld1q_f32(src_ptr);

            // Clearing the sign bit maps ±Inf to `0x7F80_0000` and all NaNs to
            // `> 0x7F80_0000`. Bitwise comparisons ignore FPCR FZ/DAZ.
            let v_bits = vreinterpretq_u32_f32(v);
            let abs_bits = vandq_u32(v_bits, abs_mask);
            let finite = vcltq_u32(abs_bits, inf_bits);
            let is_subnormal = vandq_u32(
                vcgtq_u32(abs_bits, zero_u),
                vcltq_u32(abs_bits, min_normal_bits),
            );
            let keep = vbicq_u32(finite, is_subnormal);
            let clean = vreinterpretq_f32_u32(vandq_u32(v_bits, keep));
            vst1q_f32(dst_ptr, clean);

            let abs_clean = vreinterpretq_f32_u32(vandq_u32(abs_bits, keep));
            max_v = vmaxq_f32(max_v, abs_clean);
            sum_v = vfmaq_f32(sum_v, clean, clean);

            i += 4;
        }

        (vmaxvq_f32(max_v), vaddvq_f32(sum_v))
    };

    while i < len {
        let clean = sanitize_sample_bits(src[i]);
        dst[i] = clean;
        let a = clean.abs();
        if a > peak {
            peak = a;
        }
        sum_sq += clean * clean;
        i += 1;
    }

    (peak, sum_sq)
}

#[inline]
fn sanitize_copy_peak_sum_sq(src: &[f32], dst: &mut [f32]) -> (f32, f32) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `x86-64-v3` baseline guarantees AVX2 and FMA unconditionally.
        unsafe { sanitize_copy_peak_sum_sq_avx2(src, dst) }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is guaranteed unconditionally on `aarch64`.
        unsafe { sanitize_copy_peak_sum_sq_neon(src, dst) }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        sanitize_copy_peak_sum_sq_scalar(src, dst)
    }
}

/// Averages `0.5 * (src_l + src_r)`, sanitizes non-finite values (`0.0`),
/// stores into `dst`, and returns `(peak, sum_sq)` without mutating `src_l`.
#[inline]
fn sanitize_copy_mono_downmix_peak_sum_sq(
    src_l: &[f32],
    src_r: &[f32],
    dst: &mut [f32],
) -> (f32, f32) {
    let mix_len = core::cmp::min(src_l.len(), src_r.len()).min(dst.len());
    let (mut peak, mut sum_sq) =
        mono_downmix_kernel(&src_l[..mix_len], &src_r[..mix_len], &mut dst[..mix_len]);
    if dst.len() > mix_len && src_l.len() > mix_len {
        let (p_tail, sq_tail) = sanitize_copy_peak_sum_sq(&src_l[mix_len..], &mut dst[mix_len..]);
        peak = peak.max(p_tail);
        sum_sq += sq_tail;
    }
    (peak, sum_sq)
}

#[inline]
fn mono_downmix_kernel(src_l: &[f32], src_r: &[f32], dst: &mut [f32]) -> (f32, f32) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: `x86-64-v3` baseline guarantees AVX2 and FMA unconditionally.
        unsafe { mono_downmix_avx2(src_l, src_r, dst) }
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is guaranteed unconditionally on `aarch64`.
        unsafe { mono_downmix_neon(src_l, src_r, dst) }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        mono_downmix_scalar(src_l, src_r, dst)
    }
}

#[cfg(any(not(any(target_arch = "x86_64", target_arch = "aarch64")), test))]
#[inline(always)]
fn mono_downmix_scalar(src_l: &[f32], src_r: &[f32], dst: &mut [f32]) -> (f32, f32) {
    let mix_len = core::cmp::min(src_l.len(), src_r.len()).min(dst.len());
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f32;
    for i in 0..mix_len {
        let s = 0.5 * (src_l[i] + src_r[i]);
        let clean = sanitize_sample_bits(s);
        dst[i] = clean;
        peak = peak.max(clean.abs());
        sum_sq += clean * clean;
    }
    (peak, sum_sq)
}

/// Fused AVX2/FMA mono downmix: `0.5 * (L + R)`, non-finite and subnormal lanes
/// zeroed to `+0.0` (preserving `±0.0` and normal values bit-exact), peak and
/// sum of squares accumulated in 8-lane vectors. Bit-exact to the scalar downmix
/// for every stored sample; `sum_sq` differs only by reduction order.
///
/// # Safety
///
/// AVX2 and FMA must be available (guaranteed unconditionally on `x86_64` by the
/// crate's `x86-64-v3` baseline).
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn mono_downmix_avx2(src_l: &[f32], src_r: &[f32], dst: &mut [f32]) -> (f32, f32) {
    use core::arch::x86_64::*;

    let len = core::cmp::min(src_l.len(), core::cmp::min(src_r.len(), dst.len()));
    let mut i = 0;

    // SAFETY: the loop guard keeps every 8-lane load/store within `len`, which is
    // bounded by all three slice lengths. AVX2 and FMA are enabled by `#[target_feature]`.
    let (mut peak, mut sum_sq) = unsafe {
        let abs_mask_i = _mm256_set1_epi32(0x7FFF_FFFF);
        let inf_i = _mm256_set1_epi32(0x7F80_0000);
        let min_normal_i = _mm256_set1_epi32(0x0080_0000);
        let zero_i = _mm256_setzero_si256();
        let half = _mm256_set1_ps(0.5);
        let mut max_v = _mm256_setzero_ps();
        let mut sum_v = _mm256_setzero_ps();

        while i + 8 <= len {
            let l = _mm256_loadu_ps(src_l.as_ptr().add(i));
            let r = _mm256_loadu_ps(src_r.as_ptr().add(i));
            let s = _mm256_mul_ps(_mm256_add_ps(l, r), half);

            let abs_i = _mm256_and_si256(_mm256_castps_si256(s), abs_mask_i);
            let finite = _mm256_cmpgt_epi32(inf_i, abs_i);
            let is_subnormal = _mm256_and_si256(
                _mm256_cmpgt_epi32(abs_i, zero_i),
                _mm256_cmpgt_epi32(min_normal_i, abs_i),
            );
            let keep = _mm256_andnot_si256(is_subnormal, finite);
            let keep_ps = _mm256_castsi256_ps(keep);
            // Masking with `keep` yields +0.0 for non-finite and subnormal lanes, preserving ±0.0.
            let clean = _mm256_and_ps(s, keep_ps);
            _mm256_storeu_ps(dst.as_mut_ptr().add(i), clean);

            let a = _mm256_and_ps(_mm256_castsi256_ps(abs_i), keep_ps);
            max_v = _mm256_max_ps(max_v, a);
            sum_v = _mm256_fmadd_ps(a, a, sum_v);

            i += 8;
        }

        (hmax_avx2(max_v), hsum_avx2(sum_v))
    };

    while i < len {
        let s = 0.5 * (src_l[i] + src_r[i]);
        let clean = sanitize_sample_bits(s);
        dst[i] = clean;
        peak = peak.max(clean.abs());
        sum_sq += clean * clean;
        i += 1;
    }

    (peak, sum_sq)
}

/// Fused NEON mono downmix: `0.5 * (L + R)`, non-finite and subnormal lanes
/// zeroed to `+0.0` (preserving `±0.0` and normal values bit-exact), peak and
/// sum of squares accumulated in 4-lane vectors.
///
/// # Safety
///
/// NEON is guaranteed unconditionally on `aarch64`.
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn mono_downmix_neon(src_l: &[f32], src_r: &[f32], dst: &mut [f32]) -> (f32, f32) {
    use core::arch::aarch64::*;

    let len = core::cmp::min(src_l.len(), core::cmp::min(src_r.len(), dst.len()));
    let mut i = 0;

    // SAFETY: the loop guard keeps every 4-lane load/store within `len`, which is
    // bounded by all three slice lengths. NEON is mandatory on `aarch64`.
    let (mut peak, mut sum_sq) = unsafe {
        let abs_mask = vdupq_n_u32(0x7FFF_FFFF);
        let inf_bits = vdupq_n_u32(0x7F80_0000);
        let min_normal_bits = vdupq_n_u32(0x0080_0000);
        let zero_u = vdupq_n_u32(0);
        let half = vdupq_n_f32(0.5);
        let mut max_v = vdupq_n_f32(0.0);
        let mut sum_v = vdupq_n_f32(0.0);

        while i + 4 <= len {
            let l = vld1q_f32(src_l.as_ptr().add(i));
            let r = vld1q_f32(src_r.as_ptr().add(i));
            let s = vmulq_f32(vaddq_f32(l, r), half);

            let s_bits = vreinterpretq_u32_f32(s);
            let abs_bits = vandq_u32(s_bits, abs_mask);
            let finite = vcltq_u32(abs_bits, inf_bits);
            let is_subnormal = vandq_u32(
                vcgtq_u32(abs_bits, zero_u),
                vcltq_u32(abs_bits, min_normal_bits),
            );
            let keep = vbicq_u32(finite, is_subnormal);
            let clean = vreinterpretq_f32_u32(vandq_u32(s_bits, keep));
            vst1q_f32(dst.as_mut_ptr().add(i), clean);

            let a = vreinterpretq_f32_u32(vandq_u32(abs_bits, keep));
            max_v = vmaxq_f32(max_v, a);
            sum_v = vfmaq_f32(sum_v, a, a);

            i += 4;
        }

        (vmaxvq_f32(max_v), vaddvq_f32(sum_v))
    };

    while i < len {
        let s = 0.5 * (src_l[i] + src_r[i]);
        let clean = sanitize_sample_bits(s);
        dst[i] = clean;
        peak = peak.max(clean.abs());
        sum_sq += clean * clean;
        i += 1;
    }

    (peak, sum_sq)
}

/// Shared fused transfer kernel for wet output and delayed dry output.
///
/// When the host provides a mono output bus (`out_r.is_none()`) while the processed
/// signal is stereo (`!process_mono`), downmixes `0.5 * (L + R)` directly into
/// `out_l` (matching `NeuralAmpModeler.cpp:906`) without mutating `src_l`.
#[inline(never)]
fn copy_channels_fused(
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    src_l: &[f32],
    src_r: &[f32],
    max_len: usize,
    output_offset: usize,
    process_mono: bool,
) -> (f32, f32, f32, f32) {
    let mut peak_l = 0.0f32;
    let mut sum_sq_l = 0.0f32;
    let mut n_l = 0usize;
    if let Some(o_l) = out_l {
        let n = max_len
            .min(src_l.len())
            .min(o_l.len().saturating_sub(output_offset));
        n_l = n;
        (peak_l, sum_sq_l) = if out_r.is_none() && !process_mono {
            sanitize_copy_mono_downmix_peak_sum_sq(
                &src_l[..n],
                &src_r[..n.min(src_r.len())],
                &mut o_l[output_offset..output_offset + n],
            )
        } else {
            sanitize_copy_peak_sum_sq(&src_l[..n], &mut o_l[output_offset..output_offset + n])
        };
    }
    let mut peak_r = 0.0f32;
    let mut sum_sq_r = 0.0f32;
    if let Some(o_r) = out_r {
        let src = if process_mono { src_l } else { src_r };
        let n_r = max_len
            .min(src.len())
            .min(o_r.len().saturating_sub(output_offset));
        if process_mono
            && let Some(o_l) = out_l
            && n_l == n_r
        {
            o_r[output_offset..output_offset + n_r]
                .copy_from_slice(&o_l[output_offset..output_offset + n_l]);
            peak_r = peak_l;
            sum_sq_r = sum_sq_l;
        } else {
            (peak_r, sum_sq_r) = sanitize_copy_peak_sum_sq(
                &src[..n_r],
                &mut o_r[output_offset..output_offset + n_r],
            );
        }
    }
    (peak_l, peak_r, sum_sq_l, sum_sq_r)
}

/// Copies the wet model output to the host buffers while sanitizing non-finites
/// (`0.0`) and computing absolute peak and sum of squares in a single fused pass.
#[inline(always)]
pub(crate) fn copy_output_from_sub_block(
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    buf_out_l: &mut [f32],
    buf_out_r: &mut [f32],
    n_out: usize,
    output_offset: usize,
    process_mono: bool,
) -> (f32, f32, f32, f32) {
    copy_channels_fused(
        out_l,
        out_r,
        buf_out_l,
        buf_out_r,
        n_out,
        output_offset,
        process_mono,
    )
}

/// Copies the latency-compensated dry signal to the output in the
/// fully-bypassed state while sanitizing non-finites (`0.0`) and computing
/// absolute peak and sum of squares in a single fused pass.
#[inline(always)]
pub(crate) fn copy_delayed_dry_to_output(
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    dry_l: &mut [f32],
    dry_r: &mut [f32],
    output_offset: usize,
    process_mono: bool,
) -> (f32, f32, f32, f32) {
    copy_channels_fused(
        out_l,
        out_r,
        dry_l,
        dry_r,
        usize::MAX,
        output_offset,
        process_mono,
    )
}

#[cfg(test)]
#[inline(always)]
pub(crate) fn copy_output_from_sub_block_two_pass_ref(
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    buf_out_l: &[f32],
    buf_out_r: &[f32],
    n_out: usize,
    output_offset: usize,
    process_mono: bool,
) -> (f32, f32, f32, f32) {
    let mut peak_l = 0.0f32;
    let mut sum_sq_l = 0.0f32;
    if let Some(o_l) = out_l {
        let n = n_out
            .min(buf_out_l.len())
            .min(o_l.len().saturating_sub(output_offset));
        if out_r.is_none() && !process_mono {
            let (p, sq) = sanitize_copy_mono_downmix_peak_sum_sq(
                &buf_out_l[..n],
                &buf_out_r[..n.min(buf_out_r.len())],
                &mut o_l[output_offset..output_offset + n],
            );
            peak_l = p;
            sum_sq_l = sq;
        } else {
            peak_l =
                sanitize_copy_peak(&buf_out_l[..n], &mut o_l[output_offset..output_offset + n]);
            sum_sq_l = compute_sum_sq(&o_l[output_offset..output_offset + n]);
        }
    }
    let mut peak_r = 0.0f32;
    let mut sum_sq_r = 0.0f32;
    if let Some(o_r) = out_r {
        let src: &[f32] = if process_mono { buf_out_l } else { buf_out_r };
        let n = n_out.min(o_r.len().saturating_sub(output_offset));
        peak_r = sanitize_copy_peak(&src[..n], &mut o_r[output_offset..output_offset + n]);
        sum_sq_r = compute_sum_sq(&o_r[output_offset..output_offset + n]);
    }
    (peak_l, peak_r, sum_sq_l, sum_sq_r)
}

#[cfg(test)]
#[inline(always)]
pub(crate) fn copy_output_from_sub_block_fused_scalar(
    out_l: &mut Option<&mut [f32]>,
    out_r: &mut Option<&mut [f32]>,
    buf_out_l: &[f32],
    buf_out_r: &[f32],
    n_out: usize,
    output_offset: usize,
    process_mono: bool,
) -> (f32, f32, f32, f32) {
    let mut peak_l = 0.0f32;
    let mut sum_sq_l = 0.0f32;
    if let Some(o_l) = out_l {
        let n = n_out
            .min(buf_out_l.len())
            .min(o_l.len().saturating_sub(output_offset));
        (peak_l, sum_sq_l) = if out_r.is_none() && !process_mono {
            sanitize_copy_mono_downmix_peak_sum_sq(
                &buf_out_l[..n],
                &buf_out_r[..n.min(buf_out_r.len())],
                &mut o_l[output_offset..output_offset + n],
            )
        } else {
            sanitize_copy_peak_sum_sq_scalar(
                &buf_out_l[..n],
                &mut o_l[output_offset..output_offset + n],
            )
        };
    }
    let mut peak_r = 0.0f32;
    let mut sum_sq_r = 0.0f32;
    if let Some(o_r) = out_r {
        let src: &[f32] = if process_mono { buf_out_l } else { buf_out_r };
        let n = n_out.min(o_r.len().saturating_sub(output_offset));
        (peak_r, sum_sq_r) =
            sanitize_copy_peak_sum_sq_scalar(&src[..n], &mut o_r[output_offset..output_offset + n]);
    }
    (peak_l, peak_r, sum_sq_l, sum_sq_r)
}

#[cfg(test)]
#[path = "output_test.rs"]
mod output_test;
