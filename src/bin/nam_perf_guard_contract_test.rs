// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

#[test]
fn effective_hardware_class_maps_avx512_server_without_feature_to_c8i_avx2() {
    assert_eq!(
        effective_hardware_class_for(HardwareClass::X86Avx512Server, false),
        "x86_avx2_c8i"
    );
    assert_eq!(
        effective_hardware_class_for(HardwareClass::X86Avx512Server, true),
        "x86_avx512_server"
    );
    assert_eq!(
        effective_hardware_class_for(HardwareClass::X86Zen3Laptop, false),
        "x86_zen3_laptop"
    );
}

#[test]
fn effective_limit_scales_floor_by_batch_factor() {
    // Unbatched micro-benchmark keeps full 0.05 us floor.
    assert!((effective_limit_us(0.02, 1.1, 0.05, 1) - 0.07).abs() < 1e-12);
    // Batched (64x) scales the per-measurement floor to per-iteration (0.05 / 64 us).
    let batched = effective_limit_us(0.02, 1.1, 0.05, 64);
    assert!((batched - 0.022).abs() < 1e-12);
    assert!(0.04 > batched);
}

#[test]
fn dirty_baseline_provenance_is_rejected() {
    let mut prov = ContractProvenance {
        git_commit: "abc".into(),
        git_dirty: false,
        effective_isa: "x86-64-v3".into(),
        cpu_model: "test".into(),
        rustc: "rustc 1.100.1".into(),
        host_triple: "x86_64-unknown-linux-gnu".into(),
        cargo_profile: "bench".into(),
        hardware_class: "x86_zen3_laptop".into(),
        frequency_governor: "performance".into(),
        engine_backend: Some("AVX2".into()),
        avx512_feature_active: Some(false),
        engine_commit: Some("0".repeat(40)),
        engine_dirty: Some(false),
    };
    assert_eq!(baseline_dirty_reason(&prov), None);
    prov.git_dirty = true;
    assert_eq!(baseline_dirty_reason(&prov), Some("baseline_git_dirty"));
    prov.git_dirty = false;
    prov.engine_dirty = Some(true);
    assert_eq!(baseline_dirty_reason(&prov), Some("baseline_engine_dirty"));
}
