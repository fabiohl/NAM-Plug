// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::{sanitize_copy_peak_sum_sq, sanitize_copy_peak_sum_sq_scalar};

#[test]
fn sanitize_copy_peak_sum_sq_matches_scalar_edge_cases() {
    let subnormal = f32::from_bits(1);
    let neg_subnormal = f32::from_bits(0x8000_0001);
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
        subnormal,
        neg_subnormal,
        1.5,
        -2.25,
        0.125, // tail lane (len % 8 == 5, len % 4 == 1)
    ];
    let mut dst_simd = vec![-99.0f32; src.len()];
    let mut dst_scalar = vec![-99.0f32; src.len()];

    let (peak_simd, sum_sq_simd) = sanitize_copy_peak_sum_sq(&src, &mut dst_simd);
    let (peak_scalar, sum_sq_scalar) = sanitize_copy_peak_sum_sq_scalar(&src, &mut dst_scalar);

    for (i, (&a, &b)) in dst_simd.iter().zip(dst_scalar.iter()).enumerate() {
        assert_eq!(a.to_bits(), b.to_bits(), "sample mismatch at index {i}");
    }
    assert_eq!(peak_simd.to_bits(), peak_scalar.to_bits(), "peak mismatch");
    // FMA vs separate mul+add can differ by at most a few ULPs.
    assert!(
        (sum_sq_simd - sum_sq_scalar).abs() <= 1e-6,
        "sum_sq mismatch: simd={sum_sq_simd} scalar={sum_sq_scalar}"
    );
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
