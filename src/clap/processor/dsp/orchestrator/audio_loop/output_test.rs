// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::{sanitize_copy_peak_sum_sq, sanitize_copy_peak_sum_sq_scalar};

#[test]
fn sanitize_copy_peak_sum_sq_matches_scalar_edge_cases() {
    let min_subnormal = f32::from_bits(1);
    let neg_min_subnormal = f32::from_bits(0x8000_0001);
    let max_subnormal = f32::from_bits(0x007F_FFFF);
    let neg_max_subnormal = f32::from_bits(0x807F_FFFF);
    let signaling_nan = f32::from_bits(0x7F80_0001);
    let src = [
        0.0f32,
        -0.0f32,
        0.25,
        -0.75,
        f32::NAN,
        signaling_nan,
        f32::INFINITY,
        f32::NEG_INFINITY,
        min_subnormal,
        neg_min_subnormal,
        max_subnormal,
        neg_max_subnormal,
        f32::MIN_POSITIVE,
        -f32::MIN_POSITIVE,
        f32::MAX,
        -f32::MAX,
        1.5,
        -2.25,
        0.125, // tail lane (len % 8 == 3, len % 4 == 3)
    ];
    let mut dst_simd = vec![-99.0f32; src.len()];
    let mut dst_scalar = vec![-99.0f32; src.len()];

    let (peak_simd, sum_sq_simd) = sanitize_copy_peak_sum_sq(&src, &mut dst_simd);
    let (peak_scalar, sum_sq_scalar) = sanitize_copy_peak_sum_sq_scalar(&src, &mut dst_scalar);

    for (i, (&a, &b)) in dst_simd.iter().zip(dst_scalar.iter()).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "sample mismatch at index {i}");
    }
    // Exact boundary contract:
    // - ±0.0 preserved bit-exact
    assert_eq!(dst_simd[0].to_bits(), 0.0f32.to_bits());
    assert_eq!(dst_simd[1].to_bits(), (-0.0f32).to_bits());
    // - NaN / ±inf / ±subnormals flushed to +0.0
    for idx in [4usize, 5, 6, 7, 8, 9, 10, 11] {
        assert_eq!(
            dst_simd[idx].to_bits(),
            0.0f32.to_bits(),
            "index {idx} ({:?}) must flush to +0.0",
            src[idx]
        );
    }
    // - ±MIN_POSITIVE and ±MAX preserved bit-exact
    assert_eq!(dst_simd[12].to_bits(), f32::MIN_POSITIVE.to_bits());
    assert_eq!(dst_simd[13].to_bits(), (-f32::MIN_POSITIVE).to_bits());
    assert_eq!(dst_simd[14].to_bits(), f32::MAX.to_bits());
    assert_eq!(dst_simd[15].to_bits(), (-f32::MAX).to_bits());

    assert_eq!(peak_simd.to_bits(), peak_scalar.to_bits(), "peak mismatch");
    // `f32::MAX` squared overflows sum_sq to +inf on both paths.
    assert!(
        sum_sq_simd.to_bits() == sum_sq_scalar.to_bits()
            || (sum_sq_simd - sum_sq_scalar).abs() <= 1e-6,
        "sum_sq mismatch: simd={sum_sq_simd} scalar={sum_sq_scalar}"
    );
}

// `FtzDazGuard` toggles MXCSR/FPCR via inline assembly, which Miri does not
// support; the bitwise flushing contract is still exercised under Miri by
// `sanitize_copy_peak_sum_sq_matches_scalar_edge_cases` and the other tests.
#[cfg(not(miri))]
#[test]
fn sanitize_copy_zeroes_subnormals_under_ftz_daz_and_preserves_signed_zeros() {
    let _guard = crate::clap::processor::ftz::FtzDazGuard::new();
    let src = [
        0.0f32,
        -0.0f32,
        f32::from_bits(1),
        f32::from_bits(0x8000_0001),
        f32::from_bits(0x007F_FFFF),
        f32::from_bits(0x807F_FFFF),
        f32::MIN_POSITIVE,
        -f32::MIN_POSITIVE,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.5,
        -0.5,
    ];
    let mut dst_simd = vec![-1.0f32; src.len()];
    let mut dst_scalar = vec![-1.0f32; src.len()];

    let (peak_simd, sum_simd) = sanitize_copy_peak_sum_sq(&src, &mut dst_simd);
    let (peak_scalar, sum_scalar) = sanitize_copy_peak_sum_sq_scalar(&src, &mut dst_scalar);

    for (i, (&a, &b)) in dst_simd.iter().zip(dst_scalar.iter()).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "FTZ/DAZ mismatch at index {i}");
    }
    assert_eq!(dst_simd[0].to_bits(), 0.0f32.to_bits());
    assert_eq!(dst_simd[1].to_bits(), (-0.0f32).to_bits());
    for idx in [2usize, 3, 4, 5, 8, 9, 10] {
        assert_eq!(dst_simd[idx].to_bits(), 0.0f32.to_bits());
    }
    assert_eq!(dst_simd[6].to_bits(), f32::MIN_POSITIVE.to_bits());
    assert_eq!(dst_simd[7].to_bits(), (-f32::MIN_POSITIVE).to_bits());
    assert_eq!(peak_simd.to_bits(), peak_scalar.to_bits());
    assert!((sum_simd - sum_scalar).abs() <= 1e-6);
}

#[test]
fn mono_downmix_zeroes_resulting_subnormals_and_preserves_signed_zeros() {
    let mut src_l = vec![0.0f32; 11];
    let mut src_r = vec![0.0f32; 11];
    src_l[0] = f32::MIN_POSITIVE;
    src_r[0] = 0.0; // 0.5 * MIN_POSITIVE is subnormal
    src_l[1] = -f32::MIN_POSITIVE;
    src_r[1] = 0.0; // -0.5 * MIN_POSITIVE is negative subnormal
    src_l[2] = -0.0;
    src_r[2] = -0.0; // preserves -0.0
    src_l[3] = f32::MIN_POSITIVE;
    src_r[3] = f32::MIN_POSITIVE; // normal MIN_POSITIVE preserved
    src_l[4] = f32::NAN;
    src_r[4] = 1.0;
    src_l[5] = f32::INFINITY;
    src_r[5] = 0.0;
    src_l[9] = f32::MIN_POSITIVE; // tail lane
    src_r[9] = 0.0;

    let mut dst_simd = vec![-99.0f32; src_l.len()];
    let mut dst_scalar = vec![-99.0f32; src_l.len()];
    let (p_simd, s_simd) =
        super::sanitize_copy_mono_downmix_peak_sum_sq(&src_l, &src_r, &mut dst_simd);
    let (p_scalar, s_scalar) = super::mono_downmix_scalar(&src_l, &src_r, &mut dst_scalar);

    for (i, (&a, &b)) in dst_simd.iter().zip(dst_scalar.iter()).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "downmix mismatch at index {i}");
    }
    assert_eq!(dst_simd[0].to_bits(), 0.0f32.to_bits());
    assert_eq!(dst_simd[1].to_bits(), 0.0f32.to_bits());
    assert_eq!(dst_simd[2].to_bits(), (-0.0f32).to_bits());
    assert_eq!(dst_simd[3].to_bits(), f32::MIN_POSITIVE.to_bits());
    assert_eq!(dst_simd[4].to_bits(), 0.0f32.to_bits());
    assert_eq!(dst_simd[5].to_bits(), 0.0f32.to_bits());
    assert_eq!(dst_simd[9].to_bits(), 0.0f32.to_bits());
    assert_eq!(p_simd.to_bits(), p_scalar.to_bits());
    assert_eq!(s_simd.to_bits(), s_scalar.to_bits());
}

#[test]
fn copy_delayed_dry_channel_equivalence_and_subnormal_flush() {
    let input = [
        0.0f32,
        -0.0f32,
        f32::from_bits(1),
        f32::from_bits(0x8000_0001),
        f32::from_bits(0x007F_FFFF),
        f32::from_bits(0x807F_FFFF),
        f32::MIN_POSITIVE,
        -f32::MIN_POSITIVE,
        0.5,
        -0.25,
        f32::NAN,
        f32::INFINITY,
    ];
    let mut dry_l = input.to_vec();
    let mut dry_r = input.to_vec();
    let mut out_l = vec![-1.0f32; input.len()];
    let mut out_r = vec![-1.0f32; input.len()];
    let (pl, pr, sql, sqr) = {
        let mut ol = Some(out_l.as_mut_slice());
        let mut or = Some(out_r.as_mut_slice());
        super::copy_delayed_dry_to_output(&mut ol, &mut or, &mut dry_l, &mut dry_r, 0, false)
    };
    assert_eq!(pl.to_bits(), pr.to_bits());
    assert_eq!(sql.to_bits(), sqr.to_bits());
    for (i, (&l, &r)) in out_l.iter().zip(out_r.iter()).enumerate() {
        assert_eq!(l.to_bits(), r.to_bits(), "L/R mismatch at index {i}");
        assert!(!l.is_subnormal(), "subnormal leaked at index {i}");
        assert!(l.is_finite(), "non-finite leaked at index {i}");
    }
    assert_eq!(out_l[1].to_bits(), (-0.0f32).to_bits());
    assert_eq!(out_l[2].to_bits(), 0.0f32.to_bits());
    assert_eq!(out_l[3].to_bits(), 0.0f32.to_bits());
    assert_eq!(out_l[6].to_bits(), f32::MIN_POSITIVE.to_bits());
}

/// Deterministic sample generator mixing finite values, subnormals, NaN and ±inf.
fn mixed_samples(len: usize, seed: u32) -> Vec<f32> {
    let mut state = seed;
    (0..len)
        .map(|i| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            match i % 17 {
                3 => f32::NAN,
                7 => f32::INFINITY,
                11 => f32::NEG_INFINITY,
                13 => f32::from_bits(1),
                _ => ((state >> 8) as f32 / (1u32 << 24) as f32) * 4.0 - 2.0,
            }
        })
        .collect()
}

#[test]
fn compute_peak_and_sum_sq_matches_scalar_for_all_tail_lengths() {
    for len in 0..=40 {
        let src = mixed_samples(len, 0x5EED ^ len as u32);
        let (peak_simd, sum_simd) = super::compute_peak_and_sum_sq(&src);
        let (peak_scalar, sum_scalar) = super::compute_peak_and_sum_sq_scalar(&src);
        assert_eq!(
            peak_simd.to_bits(),
            peak_scalar.to_bits(),
            "peak mismatch at len={len}"
        );
        let tol = 1e-5 * sum_scalar.abs().max(1.0);
        assert!(
            (sum_simd - sum_scalar).abs() <= tol,
            "sum_sq mismatch at len={len}: simd={sum_simd} scalar={sum_scalar}"
        );
        assert!(peak_simd.is_finite() && sum_simd.is_finite());
    }
}

#[test]
fn compute_peak_and_sum_sq_ignores_non_finite_samples() {
    let src = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.5,
        -0.25,
        f32::NAN,
        0.0,
        -2.0,
        f32::INFINITY,
    ];
    let (peak, sum_sq) = super::compute_peak_and_sum_sq(&src);
    assert_eq!(peak.to_bits(), 2.0f32.to_bits());
    assert!(
        (sum_sq - (0.25 + 0.0625 + 4.0)).abs() <= 1e-6,
        "sum_sq={sum_sq}"
    );
}

#[test]
fn mono_downmix_matches_scalar_for_all_tail_lengths() {
    for len in 0..=40 {
        let src_l = mixed_samples(len, 0xA11CE ^ len as u32);
        let src_r = mixed_samples(len + 1, 0xB0B ^ len as u32);
        let mut dst_simd = vec![-99.0f32; len];
        let mut dst_scalar = vec![-99.0f32; len];

        let (peak_simd, sum_simd) =
            super::sanitize_copy_mono_downmix_peak_sum_sq(&src_l, &src_r, &mut dst_simd);
        let (peak_scalar, sum_scalar) = super::mono_downmix_scalar(&src_l, &src_r, &mut dst_scalar);

        for (i, (&a, &b)) in dst_simd.iter().zip(dst_scalar.iter()).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "sample mismatch at len={len} index {i}"
            );
        }
        assert_eq!(
            peak_simd.to_bits(),
            peak_scalar.to_bits(),
            "peak mismatch at len={len}"
        );
        let tol = 1e-5 * sum_scalar.abs().max(1.0);
        assert!(
            (sum_simd - sum_scalar).abs() <= tol,
            "sum_sq mismatch at len={len}: simd={sum_simd} scalar={sum_scalar}"
        );
    }
}
