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
