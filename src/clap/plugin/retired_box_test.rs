// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;

#[test]
fn no_overwrite_within_slot_capacity() {
    let overflow = RetiredBoxOverflow::new();
    for _ in 0..256 {
        overflow.push(RetiredBox::Command(Box::new(ClapParamPayload::CabBypass(
            false,
        ))));
    }
    for i in 0..32 {
        overflow.push(RetiredBox::Slimmable(Box::new(SlimmableRebuild {
            request_id: 0,
            model_r: None,
            generation: i as u64,
            model: None,
            sri_l: None,
            sri_r: None,
        })));
    }

    assert_eq!(overflow.drain(), 256 + 32);
    assert_eq!(overflow.drain(), 0);
}

#[test]
fn overflow_rejects_excess_command_and_slimmable_without_overwrite() {
    let overflow = RetiredBoxOverflow::new();
    let cmd_pushes = 263usize;
    let mut rejected_cmds = 0usize;
    for _ in 0..cmd_pushes {
        if let Err(rejected) = overflow.try_push(RetiredBox::Command(Box::new(
            ClapParamPayload::CabBypass(true),
        ))) {
            rejected_cmds += 1;
            drop(rejected);
        }
    }
    assert_eq!(rejected_cmds, cmd_pushes - 256);
    assert_eq!(overflow.discarded_total(), rejected_cmds);

    let slim_pushes = 37usize;
    let mut rejected_slims = 0usize;
    for i in 0..slim_pushes {
        if let Err(rejected) =
            overflow.try_push(RetiredBox::Slimmable(Box::new(SlimmableRebuild {
                request_id: 0,
                model_r: None,
                generation: i as u64,
                model: None,
                sri_l: None,
                sri_r: None,
            })))
        {
            rejected_slims += 1;
            drop(rejected);
        }
    }

    let expected_rejected = (cmd_pushes - 256) + (slim_pushes - 32);
    assert_eq!(rejected_slims, slim_pushes - 32);
    assert_eq!(overflow.discarded_total(), expected_rejected);
    assert_eq!(overflow.drain(), 256 + 32);
    assert_eq!(overflow.drain(), 0);
    assert_eq!(overflow.discarded_total(), expected_rejected);
}

#[test]
fn t7_1_saturation_accounting_and_no_double_free() {
    use std::sync::Arc;

    let overflow = RetiredBoxOverflow::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let allocations = 266usize;
    let mut rejected_count = 0usize;

    for _ in 0..allocations {
        if let Err(rejected) = overflow.try_push(RetiredBox::Command(Box::new(
            ClapParamPayload::TestDrop(TestDropProbe::new(Arc::clone(&drops))),
        ))) {
            rejected_count += 1;
            drop(rejected);
        }
    }

    let discarded = overflow.discarded_total();
    assert_eq!(rejected_count, 10);
    assert_eq!(discarded, 10);
    assert_eq!(drops.load(Ordering::Relaxed), 10);

    let pending = 256usize;
    assert_eq!(allocations, drops.load(Ordering::Relaxed) + pending);

    let drained = overflow.drain();
    assert_eq!(drained, 256);
    assert_eq!(allocations, drops.load(Ordering::Relaxed));
}

#[test]
fn cab_mix_and_sri_envelope_overflow_accounting_and_drain() {
    let overflow = RetiredBoxOverflow::new();
    assert_eq!(overflow.cab_mix_free_slots(), 256);
    assert_eq!(overflow.sri_free_slots(), 256);

    let mut rejected_mix = 0usize;
    for _ in 0..260 {
        let buf = CabMixBuf::try_new_zeroed(16).expect("alloc mix buf");
        if let Err(rejected) = overflow.try_push(RetiredBox::CabMixBuf(buf)) {
            rejected_mix += 1;
            drop(rejected);
        }
    }
    assert_eq!(rejected_mix, 4);
    assert_eq!(overflow.cab_mix_free_slots(), 0);

    let mut rejected_sri = 0usize;
    for _ in 0..260 {
        if let Err(rejected) = overflow.try_push(RetiredBox::SriEnvelope(Box::new(None))) {
            rejected_sri += 1;
            drop(rejected);
        }
    }
    assert_eq!(rejected_sri, 4);
    assert_eq!(overflow.sri_free_slots(), 0);
    assert_eq!(overflow.discarded_total(), 8);

    assert_eq!(overflow.drain(), 256 + 256);
    assert_eq!(overflow.cab_mix_free_slots(), 256);
    assert_eq!(overflow.sri_free_slots(), 256);
    assert_eq!(overflow.drain(), 0);
}
