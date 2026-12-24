// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

use super::*;
use crate::clap::extensions::params::narrow_param_f64;

impl<'a> NamClapProcessor<'a> {
    /// Parses the host input events of one callback into the scheduled-event
    /// list, shared verbatim by the wet pipeline (`process_dsp_audio`) and
    /// the two-phase reset containment leg
    /// ([`Self::process_dry_contained_block`]) so both legs apply the exact
    /// same event set — zero event loss in either path.
    #[inline(always)]
    pub(super) fn schedule_input_events(&mut self, input_events: &InputEvents) {
        let mut sorted = true;
        let mut last_time = 0usize;
        {
            let events = &mut self.scheduled_events;
            events.clear();

            for event in input_events {
                let time = event.header().time();
                let recognized = if let Some(param_event) = event.as_event::<ParamValueEvent>() {
                    let Some(clap_id) = param_event.param_id() else {
                        core::hint::cold_path();
                        continue;
                    };
                    Some(ScheduledEvent {
                        time: 0,
                        param_id: clap_id.get(),
                        value: narrow_param_f64(param_event.value()),
                        is_mod: false,
                    })
                } else if let Some(mod_event) = event.as_event::<ParamModEvent>() {
                    let Some(clap_id) = mod_event.param_id() else {
                        core::hint::cold_path();
                        continue;
                    };
                    Some(ScheduledEvent {
                        time: 0,
                        param_id: clap_id.get(),
                        value: narrow_param_f64(mod_event.amount()),
                        is_mod: true,
                    })
                } else {
                    // Unknown/unsupported event type for this plugin: ignored
                    // without consuming scheduled-event capacity or raising
                    // the truncation signal.
                    core::hint::cold_path();
                    None
                };
                let Some(mut scheduled) = recognized else {
                    continue;
                };
                if events.len() >= MAX_SCHEDULED_EVENTS {
                    core::hint::cold_path();
                    // Explicit saturation of a recognized automation event:
                    // the flag is the observable signal (logged by
                    // emit_pending_logs off-RT). Never suppress it.
                    self.rt_status.set_flag(
                        neural_amp_modeler_rs::common::spsc::RT_STATUS_SPSC_DRAIN_TRUNCATED,
                    );
                    break;
                }
                let t = time as usize;
                sorted &= t >= last_time;
                last_time = t;
                scheduled.time = t;
                let _ = events.push_checked(scheduled);
            }
        }
        self.scheduled_events_sorted = sorted;
    }
}
