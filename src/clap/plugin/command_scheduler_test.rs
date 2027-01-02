// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use crate::clap::plugin::ClapParamPayload;
use crate::clap::plugin::RestoreTxn;
use crate::clap::plugin::StructuralKind;
use neural_amp_modeler_rs::common::params::RtProcessingParams;
use neural_amp_modeler_rs::common::spsc::SwapRing;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::thread;

fn make_test_scheduler() -> (CommandScheduler, Arc<AtomicU64>, Arc<AtomicU64>) {
    let sched = CommandScheduler::new();
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    (sched, next_seq, last_ack)
}

fn rt_gain(input_gain_db: f32) -> RtProcessingParams {
    RtProcessingParams::default().with_input_gain_db(input_gain_db)
}

/// Builds a complete atomic restore transaction. `mult_adj` differentiates the
/// model component between restores so snapshots can be told apart.
fn make_restore_txn(generation: u64, gain: f32, mult_adj: f32) -> RestoreTxn {
    RestoreTxn {
        generation,
        model: Some(crate::clap::plugin::LoadModelPayload {
            generation,
            model_l: None,
            model_r: None,
            new_resampler: Box::new(NamResampler::new(48000, 48000).unwrap()),
            new_stream: crate::clap::plugin::build_stream_adapter(48000, 48000, 64).unwrap(),
            model_rate: 48000,
            input_mult_adj: mult_adj,
            output_mult_adj: mult_adj,
            cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
            prewarm_cost_ns: None,
            sri_swap: None,
        }),
        ir: Some(None),
        params: rt_gain(gain),
        calibration: Default::default(),
        gate_mode: Default::default(),
        cab_bypass: false,
        conditioning: None,
    }
}

#[test]
fn coalesce_single_param_and_flush() {
    let (_sched, next_seq, last_ack) = make_test_scheduler();
    let (tx, _rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    let params = RtProcessingParams::default()
        .with_input_gain_db(5.0)
        .with_bypass(false);

    let is_new = producer.push_params(params);
    assert!(is_new, "first push should start a new batch");

    let seq = producer.force_flush().unwrap();
    assert!(seq > 0, "flush should get a sequence number");
}

#[test]
fn coalesce_merges_consecutive_param_updates() {
    let (_sched, next_seq, last_ack) = make_test_scheduler();
    let (tx, mut rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    for gain in 0..100 {
        let p = rt_gain(gain as f32);
        let is_new = producer.push_params(p);
        // First is new, rest are coalesced
        if gain == 0 {
            assert!(is_new);
        } else {
            assert!(!is_new);
        }
    }

    let seq = producer.force_flush().unwrap();
    assert!(seq > 0, "flush should get a sequence number");

    let mut found = false;
    while let Ok(payload) = rx.pop() {
        if let ClapParamPayload::Params(p) = *payload {
            assert_eq!(p.input_gain_db, 99.0, "should keep only the latest value");
            found = true;
        }
    }
    assert!(found, "should have received the coalesced params");
}

#[test]
fn coalesce_preserves_multi_param_merging() {
    let (_sched, next_seq, last_ack) = make_test_scheduler();
    let (tx, mut rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    let p1 = RtProcessingParams::default()
        .with_input_gain_db(3.0)
        .with_bypass(true);
    assert!(producer.push_params(p1));

    let p2 = RtProcessingParams::default()
        .with_input_gain_db(3.0)
        .with_bypass(true)
        .with_output_gain_db(-6.0)
        .with_gate_threshold_db(-50.0);
    assert!(!producer.push_params(p2));

    producer.force_flush().unwrap();

    let mut final_params: Option<RtProcessingParams> = None;
    while let Ok(payload) = rx.pop() {
        if let ClapParamPayload::Params(p) = *payload {
            final_params = Some(p);
        }
    }
    let fp = final_params.expect("should receive coalesced params");
    assert_eq!(fp.input_gain_db, 3.0);
    assert_eq!(fp.output_gain_db, -6.0);
    assert_eq!(fp.gate_threshold_db, -50.0);
    assert!(fp.bypass);
}

#[test]
fn non_coalescable_flushes_pending_params_first() {
    let (_sched, next_seq, last_ack) = make_test_scheduler();
    let (tx, mut rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    let p = rt_gain(12.0);
    assert!(producer.push_params(p));

    let seq = producer
        .push_command(ClapParamPayload::LoadCabIr { pair: None })
        .unwrap();
    assert!(seq > 0, "command should get a sequence number");

    let expected_order = vec!["Params", "LoadCabIr"];
    let mut actual_order = Vec::new();
    while let Ok(payload) = rx.pop() {
        actual_order.push(match *payload {
            ClapParamPayload::Params(_) => "Params",
            ClapParamPayload::LoadCabIr { .. } => "LoadCabIr",
            _ => "Other",
        });
    }
    assert_eq!(
        actual_order, expected_order,
        "params must be flushed before the non-coalescable command"
    );
}

#[test]
fn ack_tracking_basic() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    let mut p = rt_gain(1.0);
    producer.push_params(p);
    let seq1 = producer.force_flush().unwrap();

    p.input_gain_db = 2.0;
    producer.push_params(p);
    let seq2 = producer.force_flush().unwrap();

    assert!(seq1 > 0);
    assert!(seq2 > seq1);
    assert!(!producer.is_acked(seq2));

    let mut consumer = CommandConsumer::new(rx, &last_ack);
    consumer.drain_and_process(256, |_| {});
    consumer.ack_up_to(seq2);

    assert!(producer.is_acked(seq2));
}

#[test]
fn stress_10k_param_burst_no_loss_no_deadlock() {
    let sched = CommandScheduler::new();
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));

    let channels = sched.extract_producer_consumer().unwrap();
    let cmd_tx = channels.cmd_tx;
    let cmd_rx = channels.cmd_rx;

    let next_seq_clone = Arc::clone(&next_seq);
    let last_ack_clone = Arc::clone(&last_ack);

    let producer_handle = thread::spawn(move || {
        let mut producer = CommandProducer::new(cmd_tx, &next_seq_clone, &last_ack_clone);

        for i in 0..10_000u32 {
            let val = i as f32 * 0.01;
            let p = RtProcessingParams::default()
                .with_input_gain_db(val)
                .with_output_gain_db(-val)
                .with_gate_threshold_db(-70.0 + val * 0.1)
                .with_bypass(i % 100 == 0);

            producer.push_params(p);
        }
        let last_seq = producer.force_flush().unwrap();

        // Production ack-wait is the bounded variant — a stalled
        // audio engine must never hang the producer thread forever.
        assert!(
            producer.wait_for_ack_timeout(last_seq, std::time::Duration::from_secs(2)),
            "ack must arrive within the 2 s safety timeout"
        );
        last_seq
    });

    let consumer_handle = thread::spawn(move || {
        let mut consumer = CommandConsumer::new(cmd_rx, &last_ack);
        let mut total_drained = 0usize;

        loop {
            let drained = consumer.drain_and_process(64, |_| {});
            total_drained += drained;

            if drained > 0 {
                consumer.ack_processed();
            }

            let current = next_seq.load(Ordering::Relaxed);
            if current > 0 && last_ack.load(Ordering::Acquire) >= current {
                break;
            }

            std::thread::yield_now();
        }

        total_drained
    });

    let last_seq = producer_handle.join().unwrap();
    let total = consumer_handle.join().unwrap();

    assert!(last_seq > 0, "producer should have sent at least one batch");
    assert!(
        total > 0,
        "consumer should have drained at least one message"
    );
    assert!(
        total <= 256,
        "with coalescing, 10k pushes should produce few messages, got {total}"
    );
}

#[test]
fn interleaved_commands_preserve_ordering() {
    let sched = CommandScheduler::new();
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));

    let channels = sched.extract_producer_consumer().unwrap();
    let cmd_tx = channels.cmd_tx;
    let mut consumer_rx = channels.cmd_rx;

    let mut producer = CommandProducer::new(cmd_tx, &next_seq, &last_ack);

    let mut p = rt_gain(3.0);
    producer.push_params(p);

    let _ = producer
        .push_command(ClapParamPayload::LoadCabIr { pair: None })
        .unwrap();

    p.output_gain_db = -6.0;
    producer.push_params(p);

    let _ = producer.force_flush();

    let mut order = Vec::new();
    while let Ok(payload) = consumer_rx.pop() {
        order.push(match *payload {
            ClapParamPayload::Params(_) => "P",
            ClapParamPayload::LoadCabIr { .. } => "C",
            _ => "?",
        });
    }

    assert_eq!(
        order,
        vec!["P", "C", "P"],
        "ordering: params before command, then params after"
    );
}

#[test]
fn spin_wait_for_ack_does_not_deadlock() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    let p = rt_gain(7.0);
    producer.push_params(p);
    let seq = producer.force_flush().unwrap();

    let next_seq2 = Arc::clone(&next_seq);
    let last_ack2 = Arc::clone(&last_ack);

    thread::spawn(move || {
        let mut consumer = CommandConsumer::new(rx, &last_ack2);
        std::thread::sleep(std::time::Duration::from_millis(10));
        consumer.drain_and_process(256, |_| {});
        consumer.ack_up_to(next_seq2.load(Ordering::Relaxed));
    });

    producer.wait_for_ack_timeout(seq, std::time::Duration::from_secs(2));
    assert!(producer.is_acked(seq));
}

/// Verifies that the production ack-wait times out instead of
/// spin-waiting forever when the audio thread never acknowledges.
///
/// The atomic is left untouched at 0 while the producer waits for a
/// never-issued sequence: the method must return `false` shortly after the
/// deadline, bounding the busy-wait and never freezing the caller.
#[test]
fn wait_for_ack_timeout_times_out_when_ack_never_arrives() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, _rx) = rtrb::RingBuffer::new(256);
    let producer = CommandProducer::new(tx, &next_seq, &last_ack);

    // A sequence that can never be acknowledged: nothing was ever pushed and
    // no consumer thread exists to advance `last_ack`.
    let timeout = std::time::Duration::from_millis(50);
    let start = std::time::Instant::now();
    let acked = producer.wait_for_ack_timeout(42, timeout);
    let elapsed = start.elapsed();

    assert!(
        !acked,
        "a never-acknowledged sequence must time out as false"
    );
    assert!(
        elapsed >= timeout,
        "the wait must not return before the deadline (elapsed={elapsed:?})"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "the wait must stop at the deadline, not keep spinning (elapsed={elapsed:?})"
    );
    assert!(!producer.is_acked(42));
}

/// Success path: the bounded wait returns `true` as soon as
/// the audio-thread consumer acknowledges the requested sequence.
#[test]
fn wait_for_ack_timeout_returns_true_when_ack_arrives() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, rx) = rtrb::RingBuffer::new(256);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    let p = rt_gain(1.0);
    producer.push_params(p);
    let seq = producer.force_flush().unwrap();

    let mut consumer = CommandConsumer::new(rx, &last_ack);
    consumer.drain_and_process(256, |_| {});
    consumer.ack_up_to(seq);

    assert!(
        producer.wait_for_ack_timeout(seq, std::time::Duration::from_secs(2)),
        "an already-acknowledged sequence must return true immediately"
    );
}

#[test]
fn producer_without_consumer_returns_full_on_overflow() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, _rx) = rtrb::RingBuffer::new(4);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    for i in 0..8 {
        let p = rt_gain(i as f32);
        producer.push_params(p);
        let r = producer.force_flush();
        if i < 3 {
            assert!(r.is_ok(), "early pushes should succeed");
        }
    }

    let mut full_count = 0;
    for _ in 0..64 {
        let p = rt_gain(99.0);
        producer.push_params(p);
        if producer.force_flush().is_err() {
            full_count += 1;
            break;
        }
    }
    assert!(
        full_count > 0,
        "SPSC should have returned Full after saturation"
    );
}

#[test]
fn try_push_command_returns_payload_on_full() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, _rx) = rtrb::RingBuffer::new(4);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    // Saturate the ring with 4 non-coalescable commands.
    for _ in 0..4 {
        producer
            .push_command(ClapParamPayload::LoadCabIr { pair: None })
            .expect("first 4 pushes should succeed");
    }

    // The 5th push must fail and return the command back (fail-closed),
    // instead of dropping it.
    let err = producer
        .try_push_command(ClapParamPayload::LoadCabIr { pair: None })
        .expect_err("5th push must saturate the ring");
    assert!(
        matches!(*err, (PushError::Full, ClapParamPayload::LoadCabIr { .. })),
        "try_push_command must return (Full, payload) so the caller can retain it"
    );

    // No sequence gap: only the 4 successful pushes may have consumed
    // sequence numbers, keeping the FIFO item↔sequence mapping gapless.
    assert_eq!(
        next_seq.load(Ordering::Relaxed),
        4,
        "sequence counter must equal the number of successfully pushed items"
    );
}

#[test]
fn force_flush_full_retains_snapshot() {
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, mut rx) = rtrb::RingBuffer::new(1);
    let mut producer = CommandProducer::new(tx, &next_seq, &last_ack);

    // First snapshot fills the capacity-1 ring.
    let p1 = rt_gain(1.0);
    assert!(producer.push_params(p1));
    assert!(producer.force_flush().is_ok());

    // Second snapshot hits Full — and MUST be retained, not dropped.
    let p2 = rt_gain(42.0);
    assert!(producer.push_params(p2));
    assert!(
        producer.force_flush().is_err(),
        "capacity-1 ring must report Full on second flush"
    );

    // Drain the ring, then retry — the retained 42.0 must arrive.
    let mut popped = rx.pop().expect("first snapshot must be present");
    assert!(matches!(*popped, ClapParamPayload::Params(_)));

    let seq = producer
        .force_flush()
        .expect("retained snapshot must flush after the ring drains");
    assert!(seq > 0, "retained flush must consume a sequence number");

    popped = rx.pop().expect("retained snapshot must be delivered");
    match *popped {
        ClapParamPayload::Params(p) => {
            assert_eq!(
                p.input_gain_db, 42.0,
                "latest parameter value must survive Full via retention"
            );
        }
        other => {
            let _ = other;
            panic!("expected Params payload, got a non-Params command");
        }
    }
}

#[test]
fn restore_txn_atomic_delivery_capacity_1() {
    let sched = CommandScheduler::with_capacity(1);
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let channels = sched.extract_producer_consumer().unwrap();
    let mut producer = CommandProducer::new(channels.cmd_tx, &next_seq, &last_ack);
    let mut consumer = CommandConsumer::new(channels.cmd_rx, &last_ack);

    // Two restores A→B. A fills the capacity-1 ring; B saturates (fail-closed:
    // the whole package is returned to the caller for retention).
    let txn_a = make_restore_txn(1, 1.0, 1.0);
    let txn_b = make_restore_txn(2, 2.0, 2.0);

    let seq_a = match producer.try_push_command(ClapParamPayload::RestoreTxn(txn_a)) {
        Ok(seq) => seq,
        Err(_) => panic!("A must fill the empty ring"),
    };
    let retained_b = match producer.try_push_command(ClapParamPayload::RestoreTxn(txn_b)) {
        Err(err) => match *err {
            (PushError::Full, ClapParamPayload::RestoreTxn(t)) => t,
            _ => panic!("unexpected error pushing B"),
        },
        Ok(_) => panic!("expected Full but B fit the ring"),
    };

    // Block 1: the audio thread applies exactly ONE complete package (A).
    let mut applied: Vec<(u64, f32, f32)> = Vec::new();
    let drained = consumer.drain_and_process(1, |p| {
        if let ClapParamPayload::RestoreTxn(t) = p {
            applied.push((
                t.generation,
                t.params.input_gain_db,
                t.model.as_ref().map(|m| m.input_mult_adj).unwrap_or(0.0),
            ));
        }
    });
    assert_eq!(drained, 1, "exactly one command per block");
    consumer.ack_processed();
    assert!(producer.is_acked(seq_a), "A must be acked after its block");

    // Ring now has room: B (retained) is delivered whole.
    let seq_b = match producer.try_push_command(ClapParamPayload::RestoreTxn(retained_b)) {
        Ok(seq) => seq,
        Err(_) => panic!("retained B must push after A drains"),
    };
    assert!(seq_b > seq_a, "B sequence must be strictly after A");

    // Block 2: the audio thread applies exactly ONE complete package (B).
    let drained = consumer.drain_and_process(1, |p| {
        if let ClapParamPayload::RestoreTxn(t) = p {
            applied.push((
                t.generation,
                t.params.input_gain_db,
                t.model.as_ref().map(|m| m.input_mult_adj).unwrap_or(0.0),
            ));
        }
    });
    assert_eq!(drained, 1, "exactly one command per block");
    consumer.ack_processed();
    assert!(producer.is_acked(seq_b), "B must be acked after its block");

    // Every per-block snapshot is 100% A then 100% B — never a hybrid: model,
    // params and generation all come from the same transaction.
    assert_eq!(applied, vec![(1, 1.0, 1.0), (2, 2.0, 2.0)]);
}

#[test]
fn restore_txn_atomic_delivery_capacity_2() {
    let sched = CommandScheduler::with_capacity(2);
    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let channels = sched.extract_producer_consumer().unwrap();
    let mut producer = CommandProducer::new(channels.cmd_tx, &next_seq, &last_ack);
    let mut consumer = CommandConsumer::new(channels.cmd_rx, &last_ack);

    // Two restores A→B fit the capacity-2 ring; a third C saturates and is
    // retained whole (fail-closed).
    let txn_a = make_restore_txn(1, 1.0, 1.0);
    let txn_b = make_restore_txn(2, 2.0, 2.0);
    let txn_c = make_restore_txn(3, 3.0, 3.0);

    let seq_a = match producer.try_push_command(ClapParamPayload::RestoreTxn(txn_a)) {
        Ok(seq) => seq,
        Err(_) => panic!("A must fill the empty ring"),
    };
    let seq_b = match producer.try_push_command(ClapParamPayload::RestoreTxn(txn_b)) {
        Ok(seq) => seq,
        Err(_) => panic!("B must fit the capacity-2 ring"),
    };
    assert!(seq_b > seq_a);

    let retained_c = match producer.try_push_command(ClapParamPayload::RestoreTxn(txn_c)) {
        Err(err) => match *err {
            (PushError::Full, ClapParamPayload::RestoreTxn(t)) => t,
            _ => panic!("unexpected error pushing C"),
        },
        Ok(_) => panic!("expected Full but C fit the ring"),
    };

    // Each block applies exactly one complete package, in FIFO order.
    let mut snapshots: Vec<(u64, f32, f32)> = Vec::new();
    for _ in 0..2 {
        consumer.drain_and_process(1, |p| {
            if let ClapParamPayload::RestoreTxn(t) = p {
                snapshots.push((
                    t.generation,
                    t.params.input_gain_db,
                    t.model.as_ref().map(|m| m.input_mult_adj).unwrap_or(0.0),
                ));
            }
        });
        consumer.ack_processed();
    }
    assert_eq!(snapshots, vec![(1, 1.0, 1.0), (2, 2.0, 2.0)]);

    // Retained C is delivered whole on the next block — still a complete package.
    let seq_c = match producer.try_push_command(ClapParamPayload::RestoreTxn(retained_c)) {
        Ok(seq) => seq,
        Err(_) => panic!("retained C must push after the ring drains"),
    };
    consumer.drain_and_process(1, |p| {
        if let ClapParamPayload::RestoreTxn(t) = p {
            snapshots.push((
                t.generation,
                t.params.input_gain_db,
                t.model.as_ref().map(|m| m.input_mult_adj).unwrap_or(0.0),
            ));
        }
    });
    consumer.ack_processed();
    assert!(producer.is_acked(seq_c));
    assert_eq!(snapshots, vec![(1, 1.0, 1.0), (2, 2.0, 2.0), (3, 3.0, 3.0)]);
}

// ═══════════════════════════════════════════════════════════════════════════
// Command Budgeting primitives
// ═══════════════════════════════════════════════════════════════════════════

#[test]
#[cfg_attr(miri, ignore = "MirroredBuffer allocation is not supported under Miri")]
fn structural_classification_light_vs_heavy() {
    // Light: atomic parameter updates drain freely (no budget).
    let light = ClapParamPayload::Params(RtProcessingParams::default());
    assert!(!light.is_structural(), "Params is light, not structural");
    assert_eq!(
        light.structural_kind(),
        None,
        "Params has no structural kind"
    );

    // Heavy: every swap/restore payload is structural and budgeted.
    let heavy = [
        ClapParamPayload::LoadModel {
            generation: 0,
            model_l: None,
            model_r: None,
            new_resampler: Box::new(NamResampler::new(48000, 48000).unwrap()),
            new_stream: crate::clap::plugin::build_stream_adapter(48000, 48000, 64).unwrap(),
            model_rate: 48000,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            cal_meta: crate::clap::extensions::calibration::ModelCalibrationMeta::empty(),
            prewarm_cost_ns: None,
            sri_swap: None,
        },
        ClapParamPayload::LoadCabIr { pair: None },
        ClapParamPayload::RebuildCabNam {
            generation: 1,
            slot: crate::clap::extensions::cabinet::build_cab_nam_slot_for_host(
                crate::clap::extensions::cabinet::CabAssetKind::NamModel,
                br#"{"version":"0.6.0","architecture":"Linear","sample_rate":48000,"config":{"receptive_field":1,"bias":true},"weights":[1.0,0.0]}"#,
                std::path::Path::new("cab.nam"),
                48_000,
                256,
            )
            .unwrap()
            .0,
        },
        ClapParamPayload::SetOversample {
            os_l: Box::new(
                neural_amp_modeler_rs::dsp::oversample::OversampleEngine::new(
                    neural_amp_modeler_rs::dsp::oversample::OversampleFactor::X2,
                    256,
                )
                .unwrap(),
            ),
            os_r: Box::new(
                neural_amp_modeler_rs::dsp::oversample::OversampleEngine::new(
                    neural_amp_modeler_rs::dsp::oversample::OversampleFactor::X2,
                    256,
                )
                .unwrap(),
            ),
            sri: None,
        },
        ClapParamPayload::RestoreTxn(RestoreTxn {
            generation: 1,
            model: None,
            ir: None,
            params: RtProcessingParams::default(),
            calibration: Default::default(),
            gate_mode: Default::default(),
            cab_bypass: false,
            conditioning: None,
        }),
    ];
    for payload in &heavy {
        assert!(payload.is_structural(), "payload must be structural");
        assert!(
            payload.structural_kind().is_some(),
            "structural payload must carry a kind"
        );
    }

    // Restore is atomic and ack-gated — never coalescible.
    assert!(
        !StructuralKind::Restore.is_coalescible(),
        "RestoreTxn must always be applied atomically (never superseded)"
    );
    for kind in [
        StructuralKind::Model,
        StructuralKind::CabIr,
        StructuralKind::CabNamRebuild,
        StructuralKind::Oversample,
    ] {
        assert!(kind.is_coalescible(), "{kind:?} must be coalescible");
    }
}

#[test]
fn consumer_rollback_and_advance_pending_keep_ack_gapless() {
    let last_ack = Arc::new(AtomicU64::new(0));
    let (mut tx, rx) = rtrb::RingBuffer::new(16);
    let mut consumer = CommandConsumer::new(rx, &last_ack);

    for i in 0..3u32 {
        tx.push(Box::new(ClapParamPayload::Params(rt_gain(i as f32))))
            .unwrap();
    }

    // Pop two applied commands, then pop a third that will be DEFERRED
    // (structural budget). The deferral must not advance the ack.
    let _ = consumer.pop().unwrap();
    let _ = consumer.pop().unwrap();
    let _ = consumer.pop().unwrap();
    consumer.rollback_last_pop();
    consumer.ack_processed();
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        2,
        "ack must cover only applied commands, never the deferred one"
    );

    // The deferred command reoccupies its sequence slot when applied at the
    // start of the next callback (advance_pending), keeping the mapping gapless.
    consumer.advance_pending();
    consumer.ack_processed();
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        3,
        "advance_pending must restore the deferred command's sequence slot"
    );
}

#[test]
fn consumer_peek_does_not_consume() {
    let last_ack = Arc::new(AtomicU64::new(0));
    let (mut tx, rx) = rtrb::RingBuffer::new(16);
    let mut consumer = CommandConsumer::new(rx, &last_ack);

    tx.push(Box::new(ClapParamPayload::LoadCabIr { pair: None }))
        .unwrap();

    // Peek returns the head without consuming it.
    let peeked = consumer.peek().expect("ring head must be visible");
    assert!(matches!(peeked, ClapParamPayload::LoadCabIr { .. }));
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        0,
        "peek must not advance ack"
    );

    // The same command is still popped afterwards.
    let popped = consumer.pop().expect("peek must not consume");
    assert!(matches!(popped, ClapParamPayload::LoadCabIr { .. }));

    // Empty ring: peek returns None, pop returns None.
    assert!(consumer.peek().is_none());
    assert!(consumer.pop().is_none());
}

/// The engine `SwapRing` surface must behave exactly like the inherent
/// sequence bookkeeping: the same ring, the same ack, one source of truth.
#[test]
fn swap_ring_hooks_mirror_sequence_bookkeeping() {
    let last_ack = Arc::new(AtomicU64::new(0));
    let (mut tx, rx) = rtrb::RingBuffer::new(8);
    let mut consumer = CommandConsumer::new(rx, &last_ack);

    assert!(SwapRing::is_empty(&consumer), "fresh ring must be empty");
    assert_eq!(SwapRing::occupied(&consumer), 0);

    tx.push(Box::new(ClapParamPayload::LoadCabIr { pair: None }))
        .unwrap();
    assert!(!SwapRing::is_empty(&consumer));
    assert_eq!(SwapRing::occupied(&consumer), 1);

    // Peek through the trait sees the ring head without consuming it.
    let peeked = SwapRing::peek(&consumer).expect("ring head must be visible");
    assert!(matches!(peeked, ClapParamPayload::LoadCabIr { .. }));
    assert_eq!(SwapRing::occupied(&consumer), 1, "peek must not consume");

    // Pop through the trait advances the same sequence counter.
    assert!(SwapRing::pop(&mut consumer).is_some());
    consumer.ack_processed();
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        1,
        "SwapRing::pop must advance the ack sequence"
    );
    assert!(SwapRing::is_empty(&consumer));
}

/// Deactivation returns the channel end to cold storage and reactivation
/// rebuilds the consumer from it: sequence tracking must reseed from the ack
/// atomic so a command parked after the cycle never regresses the ack, and
/// its resolution keeps the mapping monotonic and gapless.
#[test]
fn consumer_sequence_survives_deactivate_reactivate() {
    let last_ack = Arc::new(AtomicU64::new(0));
    let (mut tx, rx) = rtrb::RingBuffer::new(16);

    // Active cycle 1: two commands applied and acked.
    let mut consumer = CommandConsumer::new(rx, &last_ack);
    tx.push(Box::new(ClapParamPayload::Params(rt_gain(1.0))))
        .unwrap();
    tx.push(Box::new(ClapParamPayload::Params(rt_gain(2.0))))
        .unwrap();
    assert!(SwapRing::pop(&mut consumer).is_some());
    assert!(SwapRing::pop(&mut consumer).is_some());
    consumer.ack_processed();
    assert_eq!(last_ack.load(Ordering::Relaxed), 2);

    // deactivate(): the consumer end returns to cold storage...
    let rx = consumer.into_inner();
    // ...and reactivation rebuilds it, reseeding the sequence tracking.
    let mut consumer = CommandConsumer::new(rx, &last_ack);
    assert_eq!(last_ack.load(Ordering::Relaxed), 2);

    // A command parked in the new cycle must not regress the ack below the
    // reactivation seed.
    tx.push(Box::new(ClapParamPayload::LoadCabIr { pair: None }))
        .unwrap();
    assert!(SwapRing::pop(&mut consumer).is_some());
    SwapRing::rollback_last_pop(&mut consumer);
    consumer.ack_processed();
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        2,
        "the parked command must not be acked"
    );

    // Resolution consumes the slot exactly once.
    SwapRing::advance_resolved(&mut consumer);
    consumer.ack_processed();
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        3,
        "ack must stay monotonic and gapless across the deactivate/activate cycle"
    );
}

/// End-to-end validation through the engine structural-swap scheduler: an
/// `RtSwapDrain` owns the command consumer via its `SwapRing` impl, and the
/// ack stays perfectly monotonic and gapless when a structural command is
/// parked by the budget (rollback hook) and resolved on the next callback
/// (advance hook).
///
/// The counting handler publishes the ack as `seed + consumed`: every
/// install/discard of the drain consumes exactly one sequence slot — popped
/// payloads, or parked ones resolved without a pop — so this mirrors the
/// end-of-drain ack flush without reaching into the consumer.
#[test]
fn test_sequence_ack_gapless_under_deferral() {
    use neural_amp_modeler_rs::common::spsc::{
        GcItem, GcOverflowBuffer, GcSink, RT_STATUS_STRUCTURAL_DEFERRED, RtStatusFlags,
        RtSwapDrain, RtSwapHandler, SwapBudget, SwapTunables,
    };
    use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};

    struct AckCountingHandler {
        seed: u64,
        consumed: u64,
        last_ack: Arc<AtomicU64>,
    }

    impl RtSwapHandler for AckCountingHandler {
        type Payload = ClapParamPayload;

        fn is_structural(&self, payload: &Self::Payload) -> bool {
            payload.is_structural()
        }

        fn coalesce_key(&self, payload: &Self::Payload) -> Option<u64> {
            payload
                .structural_kind()
                .filter(|kind| kind.is_coalescible())
                .map(|kind| kind as u64)
        }

        fn install(&mut self, _payload: Box<Self::Payload>, _gc: &mut GcSink<'_>) {
            self.consumed += 1;
        }

        fn discard(&mut self, _payload: Box<Self::Payload>, _gc: &mut GcSink<'_>) {
            self.consumed += 1;
        }

        fn after_drain(&mut self, _gc: &mut GcSink<'_>) {
            self.last_ack
                .store(self.seed + self.consumed, Ordering::Release);
        }
    }

    let last_ack = Arc::new(AtomicU64::new(0));
    let (mut tx, rx) = rtrb::RingBuffer::new(16);
    let consumer = CommandConsumer::new(rx, &last_ack);
    let tunables = SwapTunables {
        pops_per_callback: 64,
        swaps_per_callback: 1,
        backlog_flag: false,
    };
    let mut drain = RtSwapDrain::new(consumer, tunables);

    let mut parking_lot: [Option<GcItem>; 16] = std::array::from_fn(|_| None);
    let overflow = GcOverflowBuffer::new(64);
    let rt_status = RtStatusFlags::new();
    let (mut gc_tx, _gc_rx) = rtrb::RingBuffer::new(64);

    // Two different-key structural commands under a one-swap budget: the
    // first flush-installs, the second parks (engine Phase 2).
    tx.push(Box::new(ClapParamPayload::LoadCabIr { pair: None }))
        .unwrap();
    tx.push(Box::new(ClapParamPayload::SetOversample {
        os_l: Box::new(OversampleEngine::new(OversampleFactor::X2, 256).unwrap()),
        os_r: Box::new(OversampleEngine::new(OversampleFactor::X2, 256).unwrap()),
        sri: None,
    }))
    .unwrap();

    // Callback 1 — the budget is exhausted by the flush-install, so the
    // oversample swap parks; its sequence slot must be rolled back so the
    // ack covers only the applied IR command.
    let mut handler = AckCountingHandler {
        seed: last_ack.load(Ordering::Acquire),
        consumed: 0,
        last_ack: Arc::clone(&last_ack),
    };
    {
        let mut budget = SwapBudget::new(tunables.swaps_per_callback);
        let mut gc = GcSink {
            producer: &mut gc_tx,
            parking_lot: &mut parking_lot,
            overflow: &overflow,
            rt_status: &rt_status,
            parking_lot_dirty: None,
        };
        drain.drain(&mut handler, &mut budget, &mut gc);
    }
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        1,
        "ack must cover exactly the applied command, never the parked one"
    );
    assert!(drain.has_deferred(), "the oversample swap must be parked");
    assert!(
        rt_status.check_and_clear_flag(RT_STATUS_STRUCTURAL_DEFERRED),
        "parking must raise the structural-deferred flag"
    );

    // Callback 2 — the parked command resolves without a ring pop: its slot
    // is consumed exactly once (advance hook), keeping the mapping gapless
    // with the first command.
    let mut handler = AckCountingHandler {
        seed: last_ack.load(Ordering::Acquire),
        consumed: 0,
        last_ack: Arc::clone(&last_ack),
    };
    {
        let mut budget = SwapBudget::new(tunables.swaps_per_callback);
        let mut gc = GcSink {
            producer: &mut gc_tx,
            parking_lot: &mut parking_lot,
            overflow: &overflow,
            rt_status: &rt_status,
            parking_lot_dirty: None,
        };
        drain.drain(&mut handler, &mut budget, &mut gc);
    }
    assert_eq!(
        last_ack.load(Ordering::Relaxed),
        2,
        "ack must stay monotonic and gapless across the deferral"
    );
    assert!(!drain.has_deferred(), "the parked command must be resolved");
    assert!(drain.is_empty(), "the ring must be fully drained");
}

#[test]
fn test_concurrent_ack_writers_are_monotonic_and_lossless() {
    const WRITERS: usize = 8;
    const PER_WRITER: u64 = 10_000;
    let total = WRITERS as u64 * PER_WRITER;
    let last_ack = Arc::new(AtomicU64::new(0));
    let next_seq = Arc::new(AtomicU64::new(0));
    let start = Arc::new(std::sync::Barrier::new(WRITERS + 1));
    let done = Arc::new(std::sync::Barrier::new(WRITERS + 1));

    let stale_ack = {
        let ack = Arc::clone(&last_ack);
        let start = Arc::clone(&start);
        let done = Arc::clone(&done);
        thread::spawn(move || {
            let stale_seq = ack.load(Ordering::Acquire);
            start.wait();
            done.wait();
            ack_processed(&ack, stale_seq);
        })
    };

    let mut handles = Vec::new();
    for _ in 0..WRITERS {
        let ack = Arc::clone(&last_ack);
        let next_seq = Arc::clone(&next_seq);
        let start = Arc::clone(&start);
        let done = Arc::clone(&done);
        handles.push(thread::spawn(move || {
            start.wait();
            for _ in 0..PER_WRITER {
                let seq = next_seq.fetch_add(1, Ordering::Relaxed) + 1;
                ack_processed(&ack, seq);
            }
            done.wait();
        }));
    }
    for handle in handles {
        handle.join().expect("ack writer thread panicked");
    }
    stale_ack.join().expect("stale ack writer thread panicked");

    assert_eq!(
        last_ack.load(Ordering::Acquire),
        total,
        "every resolved sequence must be acknowledged exactly once"
    );

    ack_processed(&last_ack, 1);
    assert_eq!(
        last_ack.load(Ordering::Acquire),
        total,
        "an older absolute ack must never lower the monotonic watermark"
    );
}

#[test]
fn t7_3_command_producer_with_backpressure_rejects_gc_saturation_and_recovers() {
    use crate::clap::plugin::retired_box::RetiredBoxOverflow;
    use neural_amp_modeler_rs::common::spsc::{
        CabSimSwapPayload, GcItem, GcOverflowBuffer, RtStatusFlags, drain_gc_channels, gc_cascade,
    };

    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, mut rx) = rtrb::RingBuffer::new(32);
    let gc_overflow = GcOverflowBuffer::new(4);
    let box_overflow = RetiredBoxOverflow::new();
    let cmd_in_flight_gc = std::sync::atomic::AtomicUsize::new(0);
    let slimmable_in_flight = std::sync::atomic::AtomicUsize::new(0);
    let rt_status = RtStatusFlags::new();

    let mut producer = CommandProducer::with_backpressure(
        tx,
        &next_seq,
        &last_ack,
        &gc_overflow,
        &box_overflow,
        &cmd_in_flight_gc,
        &slimmable_in_flight,
    );

    let (mut gc_tx, mut gc_rx) = rtrb::RingBuffer::<GcItem>::new(2);
    let mut parking_lot: [Option<GcItem>; 16] = Default::default();

    // Fill GC cascade to 3 free overflow slots left (2 SPSC + 16 lot + 1 overflow = 19 items).
    for generation in 0..19u64 {
        gc_cascade(
            Some(GcItem::CabSimSwap(Box::new(CabSimSwapPayload::new(
                generation, None,
            )))),
            &mut gc_tx,
            &mut parking_lot,
            &gc_overflow,
            &rt_status,
        );
    }
    assert_eq!(gc_overflow.free_slots(), 3);

    // One LoadCabIr (cost 3) fits in the remaining 3 overflow slots.
    let seq_ok = producer
        .push_command(ClapParamPayload::LoadCabIr { pair: None })
        .expect("LoadCabIr within remaining GC capacity must succeed");
    assert!(rx.pop().is_ok());
    ack_processed(&last_ack, seq_ok);

    // Simulate RT retiring those 3 CabSim items into the overflow buffer (0 free slots left).
    for generation in 19..22u64 {
        gc_cascade(
            Some(GcItem::CabSimSwap(Box::new(CabSimSwapPayload::new(
                generation, None,
            )))),
            &mut gc_tx,
            &mut parking_lot,
            &gc_overflow,
            &rt_status,
        );
    }
    assert_eq!(gc_overflow.free_slots(), 0);
    assert_eq!(gc_overflow.overwritten_total(), 0);

    // Next structural swap (LoadCabIr) MUST be rejected off-RT with PushError::GcSaturated
    // without touching the command ring or overwriting any GC slot.
    let err = match producer.try_push_command(ClapParamPayload::LoadCabIr { pair: None }) {
        Ok(_) => panic!("structural swap when GC is saturated must reject"),
        Err(err) => err,
    };
    assert!(
        matches!(
            *err,
            (PushError::GcSaturated, ClapParamPayload::LoadCabIr { .. })
        ),
        "expected PushError::GcSaturated with returned payload"
    );
    assert!(
        rx.is_empty(),
        "rejected command must not enter command ring"
    );

    // Light scalar updates remain unblocked by model/cab GC saturation.
    producer
        .push_command(ClapParamPayload::CabBypass(true))
        .expect("scalar command must not be blocked by GC overflow saturation");
    assert!(rx.pop().is_ok());
    ack_processed(&last_ack, seq_ok + 1);

    // Drain GC off-RT; then the structural swap succeeds cleanly.
    let drained = drain_gc_channels(&mut gc_rx, &gc_overflow, &mut parking_lot, &rt_status);
    assert_eq!(drained, 22);
    assert_eq!(gc_overflow.free_slots(), 4);

    let seq_retry = producer
        .push_command(ClapParamPayload::LoadCabIr { pair: None })
        .expect("structural swap must succeed after GC drain");
    assert!(seq_retry > seq_ok);
}

#[test]
fn t1_2_oversample_and_slimmable_reserve_worst_case_gc_and_box_slots() {
    use crate::clap::plugin::retired_box::{RetiredBox, RetiredBoxOverflow};
    use neural_amp_modeler_rs::common::spsc::{
        CabSimSwapPayload, GcItem, GcOverflowBuffer, RtStatusFlags, drain_gc_channels, gc_cascade,
    };
    use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};

    let make_os = |with_sri: bool| ClapParamPayload::SetOversample {
        os_l: Box::new(OversampleEngine::new(OversampleFactor::X2, 256).unwrap()),
        os_r: Box::new(OversampleEngine::new(OversampleFactor::X2, 256).unwrap()),
        sri: with_sri.then(|| Box::new(None)),
    };

    let next_seq = Arc::new(AtomicU64::new(0));
    let last_ack = Arc::new(AtomicU64::new(0));
    let (tx, mut rx) = rtrb::RingBuffer::new(32);
    let gc_overflow = GcOverflowBuffer::new(8);
    let box_overflow = RetiredBoxOverflow::new();
    let cmd_in_flight_gc = std::sync::atomic::AtomicUsize::new(0);
    let slimmable_in_flight = std::sync::atomic::AtomicUsize::new(0);
    let rt_status = RtStatusFlags::new();

    let mut producer = CommandProducer::with_backpressure(
        tx,
        &next_seq,
        &last_ack,
        &gc_overflow,
        &box_overflow,
        &cmd_in_flight_gc,
        &slimmable_in_flight,
    );

    let (mut gc_tx, mut gc_rx) = rtrb::RingBuffer::<GcItem>::new(2);
    let mut parking_lot: [Option<GcItem>; 16] = Default::default();

    // Fill GC leaving exactly 3 free overflow slots (2 SPSC + 16 lot + 5 overflow = 23 items).
    for generation in 0..23u64 {
        gc_cascade(
            Some(GcItem::CabSimSwap(Box::new(CabSimSwapPayload::new(
                generation, None,
            )))),
            &mut gc_tx,
            &mut parking_lot,
            &gc_overflow,
            &rt_status,
        );
    }
    assert_eq!(gc_overflow.free_slots(), 3);

    // SetOversample requires 4 GC slots (os_l, os_r, sri_l, sri_r), so 3 free must reject.
    let err = producer
        .try_push_command(make_os(false))
        .expect_err("SetOversample must require 4 GC slots");
    assert_eq!(err.0, PushError::GcSaturated);

    // Drain everything, then refill leaving 6 free slots and 1 in-flight slimmable (cost 4).
    let _ = drain_gc_channels(&mut gc_rx, &gc_overflow, &mut parking_lot, &rt_status);
    for generation in 0..20u64 {
        gc_cascade(
            Some(GcItem::CabSimSwap(Box::new(CabSimSwapPayload::new(
                generation, None,
            )))),
            &mut gc_tx,
            &mut parking_lot,
            &gc_overflow,
            &rt_status,
        );
    }
    assert_eq!(gc_overflow.free_slots(), 6);
    slimmable_in_flight.store(1, Ordering::Release);

    // LoadCabIr needs 3 + 1*4 = 7 > 6 -> must reject.
    let err = producer
        .try_push_command(ClapParamPayload::LoadCabIr { pair: None })
        .expect_err("slimmable_in_flight must reserve 4 GC slots each");
    assert_eq!(err.0, PushError::GcSaturated);

    // Clearing slimmable_in_flight frees the 4-slot reservation.
    slimmable_in_flight.store(0, Ordering::Release);
    let seq = producer
        .push_command(ClapParamPayload::LoadCabIr { pair: None })
        .expect("LoadCabIr must succeed once slimmable reservation clears");
    assert!(rx.pop().is_ok());
    ack_processed(&last_ack, seq);

    // Fill all 256 cab_mix overflow slots: LoadCabIr must reject, scalar CabBypass still passes.
    for _ in 0..256 {
        let buf = crate::clap::extensions::cabinet::CabMixBuf::try_new_zeroed(8).unwrap();
        box_overflow.push(RetiredBox::CabMixBuf(buf));
    }
    assert_eq!(box_overflow.cab_mix_free_slots(), 0);
    let err = producer
        .try_push_command(ClapParamPayload::LoadCabIr { pair: None })
        .expect_err("LoadCabIr must reject when cab_mix overflow is full");
    assert_eq!(err.0, PushError::GcSaturated);
    producer
        .push_command(ClapParamPayload::CabBypass(true))
        .expect("scalar command must bypass cab_mix overflow");
    assert!(rx.pop().is_ok());

    // Fill all 256 sri_envelopes overflow slots: SetOversample with SRI must reject, without SRI passes.
    for _ in 0..256 {
        box_overflow.push(RetiredBox::SriEnvelope(Box::new(None)));
    }
    assert_eq!(box_overflow.sri_free_slots(), 0);
    let err = producer
        .try_push_command(make_os(true))
        .expect_err("SetOversample with SRI must reject when sri_envelopes overflow is full");
    assert_eq!(err.0, PushError::GcSaturated);
    let seq_no_sri = producer
        .push_command(make_os(false))
        .expect("SetOversample without SRI must succeed when sri_envelopes is full");
    assert!(rx.pop().is_ok());
    ack_processed(&last_ack, seq_no_sri);

    assert_eq!(box_overflow.drain(), 512);
    let _ = drain_gc_channels(&mut gc_rx, &gc_overflow, &mut parking_lot, &rt_status);
}
