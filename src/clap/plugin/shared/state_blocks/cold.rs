// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::super::gui_events::UI_NO_INTERACTION;
use super::super::payloads::RecoveredCommands;
use super::state::ColdShared;
use super::{CONFIG_ID_MONO, RENDER_MODE_REALTIME};
use crate::clap::gui::dialog_state::{DialogSharedState, IrDialogSharedState};
use crate::clap::plugin::command_scheduler::CMD_QUEUE_CAPACITY;
use crate::clap::plugin::retired_box::{RETIRED_BOX_QUEUE_CAPACITY, RetiredBoxOverflow};
use neural_amp_modeler_rs::common::spsc::{GcOverflowBuffer, RtStatusFlags};
use rtrb::RingBuffer;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

impl ColdShared {
    /// Creates a new `ColdShared` instance with default production/test fields and pre-allocated SPSC channels.
    pub fn new(instance_id: u64) -> Self {
        let (param_tx, param_rx) = RingBuffer::new(CMD_QUEUE_CAPACITY);
        let (gc_tx, gc_rx) = RingBuffer::new(32);
        let (box_gc_tx, box_gc_rx) = RingBuffer::new(RETIRED_BOX_QUEUE_CAPACITY);
        let (slimmable_tx, slimmable_rx) = RingBuffer::new(4);
        let alive_fence = Arc::new(AtomicBool::new(true));

        Self {
            instance_id,
            param_tx: Mutex::new(Some(param_tx)),
            param_rx: Mutex::new(Some(param_rx)),
            gc_tx: Mutex::new(Some(gc_tx)),
            gc_rx: Mutex::new(Some(gc_rx)),
            gc_overflow: Arc::new(GcOverflowBuffer::new(
                neural_amp_modeler_rs::common::spsc::SPSC_CAPACITY,
            )),
            box_gc_tx: Mutex::new(Some(box_gc_tx)),
            box_gc_rx: Mutex::new(Some(box_gc_rx)),
            box_overflow: RetiredBoxOverflow::new(),
            rt_status: Arc::new(RtStatusFlags::new()),
            ui_alert_bits: AtomicU32::new(0),
            model_sample_rate: AtomicU32::new(48000),
            model_is_dual_mono: AtomicBool::new(false),
            model_is_coupled: AtomicBool::new(false),
            os_rebuild_generation: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
            buffer_size: AtomicU32::new(0),
            current_stream_latency: AtomicU32::new(0),
            current_os_latency: AtomicU32::new(0),
            applied_oversample_factor: AtomicU32::new(0),
            current_cabsim_latency: AtomicU32::new(0),
            track_accent_color: AtomicU32::new(0),
            param_indication: std::array::from_fn(|_| AtomicU8::new(0)),
            param_indication_color: std::array::from_fn(|_| AtomicU32::new(0)),
            param_indication_mapping_color: std::array::from_fn(|_| AtomicU32::new(0)),
            model_load_counter: AtomicU32::new(0),
            model_generation: AtomicU64::new(0),
            ui_last_interaction_ms: AtomicU64::new(UI_NO_INTERACTION),
            ui_model_name: Mutex::new(String::new()),
            ui_model_metadata: Mutex::new(None),
            pending_model_requests: Mutex::new(std::collections::VecDeque::new()),
            ui_dialog_open: AtomicBool::new(false),
            ui_loading: AtomicBool::new(false),
            ui_load_error: AtomicBool::new(false),
            ui_load_error_msg: Mutex::new(String::new()),
            ui_model_info: Mutex::new(None),
            ui_model_memory_bytes: AtomicUsize::new(0),
            ui_clear_model: AtomicBool::new(false),
            alive_fence: Arc::clone(&alive_fence),
            gui_user_closed: AtomicBool::new(false),
            render_mode: AtomicU32::new(RENDER_MODE_REALTIME),
            gui_scale_factor: AtomicU32::new(0),
            ir_path: Mutex::new(None),
            ir_hash: Mutex::new(None),
            ui_pending_ir: Mutex::new(None),
            ui_ir_loading: AtomicBool::new(false),
            ui_ir_load_error: AtomicBool::new(false),
            ui_ir_load_error_msg: Mutex::new(String::new()),
            ui_clear_ir: AtomicBool::new(false),
            ir_raw_samples: Mutex::new(None),
            ir_raw_sample_rate: AtomicU32::new(0),
            ir_level_policy: std::sync::atomic::AtomicU8::new(if cfg!(test) {
                crate::clap::extensions::ir_level_policy::IrLevelPolicy::PeakNormalized.to_u8()
            } else {
                crate::clap::extensions::ir_level_policy::IrLevelPolicy::LoudnessNormalized.to_u8()
            }),
            cab_kind: AtomicU8::new(0),
            cab_nam_raw_bytes: Mutex::new(None),
            cab_ui_meta: Mutex::new(None),
            in_flight_cab_bypass: Mutex::new(None),
            ui_ir_policy_rebuild_pending: AtomicBool::new(false),
            slimmable_tx: Mutex::new(Some(slimmable_tx)),
            slimmable_rx: Mutex::new(Some(slimmable_rx)),
            requested_slimmable_generation: AtomicU64::new(0),
            requested_slimmable_dual: AtomicBool::new(false),
            slimmable_request_seq: AtomicU64::new(0),
            slimmable_request_counter: AtomicU64::new(0),
            slimmable_request_id: AtomicU64::new(0),
            latest_slimmable_request_id: AtomicU64::new(0),
            slimmable_stale_discarded_total: AtomicU32::new(0),
            cab_nam_rebuild_req: AtomicU64::new(0),
            cab_nam_stale_discarded_total: AtomicU64::new(0),
            full_wavenet_model: Mutex::new(None),
            model_data: Mutex::new(None),
            cmd_next_seq: AtomicU64::new(0),
            cmd_last_ack: AtomicU64::new(0),
            cmd_in_flight_gc: AtomicUsize::new(0),
            slimmable_in_flight: AtomicUsize::new(0),
            recovered_commands: Mutex::new(RecoveredCommands::new()),
            last_applied_generation: AtomicU64::new(0),
            latest_restore_generation: AtomicU64::new(0),
            pending_restart_os_factor: AtomicU32::new(0),
            restart_wanted: AtomicBool::new(false),
            last_reported_tail_samples: AtomicU32::new(0),
            in_flight_params: Mutex::new(None),
            in_flight_calibration: Mutex::new(None),
            in_flight_gate_mode: Mutex::new(None),
            pending_model: Mutex::new(None),
            deactivated_dsp: Mutex::new(None),
            dialog_state: Some(Arc::new(DialogSharedState::new())),
            ir_dialog_state: Some(Arc::new(IrDialogSharedState::new())),
            dialog_handle_sink: Mutex::new(None),
            ir_dialog_handle_sink: Mutex::new(None),
            host_log_sink: Mutex::new(None),
            host_log_quiescence: Arc::new(crate::clap::plugin::quiescence::HostLogQuiescence::new()),
            host_call_quiescence: Arc::new(
                crate::clap::plugin::quiescence::HostCallQuiescence::new(Arc::clone(&alive_fence)),
            ),
            is_processing: AtomicBool::new(false),
            loader_worker_wakeups: AtomicU64::new(0),
            selected_port_config: AtomicU32::new(CONFIG_ID_MONO),
            port_input_active: AtomicBool::new(true),
            port_output_active: AtomicBool::new(true),
            #[cfg(any(test, feature = "testing"))]
            test_panic_injection: AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            test_reset_panic_injection: AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            test_flush_panic_injection: AtomicBool::new(false),
        }
    }

    /// Allocates the next monotonic model generation (1-based) and returns it.
    ///
    /// `0` is reserved for "no model installed yet".
    #[inline]
    pub(crate) fn allocate_model_generation(&self) -> u64 {
        self.model_generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// Returns `true` when the audio thread is waiting for an off-RT neural
    /// cabinet rebuild.
    #[inline]
    pub fn is_cab_nam_rebuild_pending(&self) -> bool {
        (self.cab_nam_rebuild_req.load(Ordering::Acquire) & 1) != 0
    }

    /// Returns the pending neural cabinet rebuild generation, if any.
    #[inline]
    pub fn pending_cab_nam_generation(&self) -> Option<u64> {
        let word = self.cab_nam_rebuild_req.load(Ordering::Acquire);
        if (word & 1) != 0 {
            Some(word >> 1)
        } else {
            None
        }
    }

    /// Clears the pending bit only if `cab_nam_rebuild_req` still matches
    /// `(generation << 1) | 1`, preserving any newer RT request cleanly.
    #[inline]
    pub(crate) fn clear_cab_nam_rebuild_if_gen(&self, generation: u64) {
        let expected = (generation << 1) | 1;
        let _ = self.cab_nam_rebuild_req.compare_exchange(
            expected,
            generation << 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Decrements `slimmable_in_flight` without underflowing if a test pushed
    /// directly onto `slimmable_tx` bypassing the main-thread backpressure gate.
    #[inline]
    pub(crate) fn decrement_slimmable_in_flight(&self) {
        let mut cur = self.slimmable_in_flight.load(Ordering::Acquire);
        while let Some(next) = cur.checked_sub(1) {
            match self.slimmable_in_flight.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => cur = observed,
            }
        }
    }
}
