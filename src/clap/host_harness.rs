// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.

//! CLAP Host Test Harness
//!
//! Simulates a complete DAW host for contract validation:
//!   - Thread-check callbacks (`is_main_thread` / `is_audio_thread`)
//!   - Restart requests with full deactivate → activate cycle
//!   - Latency / tail / preset-load notification tracking
//!   - Bounded event queue saturation detection
//!
//! # Acceptance criteria
//!
//! The harness must **automatically detect any CLAP protocol violation**
//! and fail the test suite, replacing false-confidence unit tests with
//! oracles capable of reproducing real DAW failures.

#![allow(missing_docs)]

use crate::clap::NamClapPlugin;
use clack_extensions::latency::HostLatency;
use clack_extensions::latency::HostLatencyImpl;
use clack_extensions::log::HostLog;
use clack_extensions::log::HostLogImpl;
use clack_extensions::log::LogSeverity;
use clack_extensions::params::HostParams;
use clack_extensions::params::HostParamsImplMainThread;
use clack_extensions::params::HostParamsImplShared;
use clack_extensions::params::ParamClearFlags;
use clack_extensions::params::ParamRescanFlags;
use clack_extensions::preset_discovery::HostPresetLoad;
use clack_extensions::preset_discovery::HostPresetLoadImpl;
use clack_extensions::preset_discovery::preset_data::Location;
use clack_extensions::tail::HostTail;
use clack_extensions::tail::HostTailImpl;
use clack_extensions::thread_check::HostThreadCheck;
use clack_extensions::thread_check::HostThreadCheckImpl;
use clack_extensions::timer::HostTimer;
use clack_extensions::timer::HostTimerImpl;
use clack_extensions::timer::PluginTimer;
use clack_extensions::timer::TimerId;
use clack_host::prelude::*;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;

// ═══════════════════════════════════════════════════════════════════════════
// Inner state — shared via Arc between host handlers and test assertions
// ═══════════════════════════════════════════════════════════════════════════

/// Backend state shared between all host handler instances and the test code.
/// All fields are behind `Arc` so cloning a `CompleteHostState` keeps
/// everything pointing to the same event log and flags.
#[derive(Clone, Default)]
pub struct CompleteHostState {
    pub events: Arc<Mutex<Vec<HostEvent>>>,
    pub restart_requested: Arc<AtomicBool>,
    pub process_requested: Arc<AtomicBool>,
    pub callback_requested: Arc<AtomicBool>,
    pub main_thread_id: Arc<Mutex<Option<std::thread::ThreadId>>>,
    pub audio_thread_id: Arc<Mutex<Option<std::thread::ThreadId>>>,
    pub latency_changed_count: Arc<AtomicU32>,
    pub tail_changed_count: Arc<AtomicU32>,
    pub preset_loaded_count: Arc<AtomicU32>,
    pub preset_error_count: Arc<AtomicU32>,
    pub registered_timers: Arc<Mutex<Vec<(TimerId, u32)>>>,
    pub unregistered_timers: Arc<Mutex<Vec<TimerId>>>,
    pub timer_register_error: Arc<AtomicBool>,
    pub timer_unregister_error: Arc<AtomicBool>,
    pub enable_timer_support: Arc<AtomicBool>,
    pub next_timer_id: Arc<AtomicU32>,
}

impl CompleteHostState {
    pub fn new() -> Self {
        Self {
            // Pre-allocate event log storage so CLAP `[audio-thread]` host
            // notifications (e.g. `HostTail::changed()` from `check_tail_changed`)
            // do not trigger a `Vec` reallocation inside `heap-audit` windows.
            events: Arc::new(Mutex::new(Vec::with_capacity(256))),
            restart_requested: Arc::new(AtomicBool::new(false)),
            process_requested: Arc::new(AtomicBool::new(false)),
            callback_requested: Arc::new(AtomicBool::new(false)),
            main_thread_id: Arc::new(Mutex::new(None)),
            audio_thread_id: Arc::new(Mutex::new(None)),
            latency_changed_count: Arc::new(AtomicU32::new(0)),
            tail_changed_count: Arc::new(AtomicU32::new(0)),
            preset_loaded_count: Arc::new(AtomicU32::new(0)),
            preset_error_count: Arc::new(AtomicU32::new(0)),
            registered_timers: Arc::new(Mutex::new(Vec::new())),
            unregistered_timers: Arc::new(Mutex::new(Vec::new())),
            timer_register_error: Arc::new(AtomicBool::new(false)),
            timer_unregister_error: Arc::new(AtomicBool::new(false)),
            enable_timer_support: Arc::new(AtomicBool::new(true)),
            next_timer_id: Arc::new(AtomicU32::new(1)),
        }
    }

    pub fn record(&self, event: HostEvent) {
        self.events.lock().unwrap().push(event);
    }

    pub fn snapshot(&self) -> Vec<HostEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn set_main_thread(&self) {
        *self.main_thread_id.lock().unwrap() = Some(std::thread::current().id());
    }

    pub fn set_audio_thread(&self) {
        *self.audio_thread_id.lock().unwrap() = Some(std::thread::current().id());
    }

    pub fn assert_event_occurred(&self, label: &str, predicate: impl Fn(&HostEvent) -> bool) {
        let events = self.snapshot();
        if !events.iter().any(&predicate) {
            panic!("Expected event '{label}' not found.\nRecorded events: {events:#?}");
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Host event types
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    RestartRequested,
    ProcessRequested,
    CallbackRequested,
    LatencyChanged,
    TailChanged,
    PresetLoaded {
        location: String,
        load_key: Option<String>,
    },
    PresetLoadError {
        location: String,
        load_key: Option<String>,
        os_error: i32,
        message: String,
    },
    ParamsFlushRequested,
    ParamsRescan {
        flags: ParamRescanFlags,
    },
    ParamsClear {
        param_id: u32,
    },
    PluginLog {
        severity: LogSeverity,
        message: String,
    },
    TimerRegistered {
        timer_id: u32,
        period_ms: u32,
    },
    TimerUnregistered {
        timer_id: u32,
    },
}

// ═══════════════════════════════════════════════════════════════════════════
// CompleteHostShared
// ═══════════════════════════════════════════════════════════════════════════

pub struct CompleteHostShared {
    state: CompleteHostState,
}

impl CompleteHostShared {
    pub fn new(state: &CompleteHostState) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl<'a> SharedHandler<'a> for CompleteHostShared {
    fn request_restart(&self) {
        self.state.restart_requested.store(true, Ordering::SeqCst);
        self.state.record(HostEvent::RestartRequested);
    }
    fn request_process(&self) {
        self.state.process_requested.store(true, Ordering::SeqCst);
        self.state.record(HostEvent::ProcessRequested);
    }
    fn request_callback(&self) {
        self.state.callback_requested.store(true, Ordering::SeqCst);
        self.state.record(HostEvent::CallbackRequested);
    }
}

impl HostThreadCheckImpl for CompleteHostShared {
    fn is_main_thread(&self) -> bool {
        let current = std::thread::current().id();
        self.state
            .main_thread_id
            .lock()
            .unwrap()
            .is_none_or(|id| id == current)
    }
    fn is_audio_thread(&self) -> bool {
        let current = std::thread::current().id();
        self.state
            .audio_thread_id
            .lock()
            .unwrap()
            .is_none_or(|id| id == current)
    }
}

impl HostLogImpl for CompleteHostShared {
    fn log(&self, severity: LogSeverity, message: &str) {
        self.state.record(HostEvent::PluginLog {
            severity,
            message: message.to_string(),
        });
    }
}

impl HostParamsImplShared for CompleteHostShared {
    fn request_flush(&self) {
        self.state.record(HostEvent::ParamsFlushRequested);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// CompleteHostMainThread
// ═══════════════════════════════════════════════════════════════════════════

pub struct CompleteHostMainThread {
    state: CompleteHostState,
}

impl CompleteHostMainThread {
    pub fn new(state: &CompleteHostState) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl<'a> MainThreadHandler<'a> for CompleteHostMainThread {}

impl HostLatencyImpl for CompleteHostMainThread {
    fn changed(&self) {
        self.state
            .latency_changed_count
            .fetch_add(1, Ordering::SeqCst);
        self.state.record(HostEvent::LatencyChanged);
    }
}

impl HostPresetLoadImpl for CompleteHostMainThread {
    fn on_error(
        &self,
        location: Location,
        load_key: Option<&std::ffi::CStr>,
        os_error: i32,
        message: Option<&std::ffi::CStr>,
    ) {
        self.state.preset_error_count.fetch_add(1, Ordering::SeqCst);
        let loc_str = match location {
            Location::File { path } => path.to_string_lossy().into_owned(),
            Location::Plugin { .. } => String::new(),
        };
        self.state.record(HostEvent::PresetLoadError {
            location: loc_str,
            load_key: load_key.map(|k| k.to_string_lossy().into_owned()),
            os_error,
            message: message
                .map(|m| m.to_string_lossy().into_owned())
                .unwrap_or_default(),
        });
    }
    fn loaded(&self, location: Location, load_key: Option<&std::ffi::CStr>) {
        self.state
            .preset_loaded_count
            .fetch_add(1, Ordering::SeqCst);
        let loc_str = match location {
            Location::File { path } => path.to_string_lossy().into_owned(),
            Location::Plugin { .. } => String::new(),
        };
        self.state.record(HostEvent::PresetLoaded {
            location: loc_str,
            load_key: load_key.map(|k| k.to_string_lossy().into_owned()),
        });
    }
}

impl HostParamsImplMainThread for CompleteHostMainThread {
    fn rescan(&self, flags: ParamRescanFlags) {
        self.state.record(HostEvent::ParamsRescan { flags });
    }
    fn clear(&self, param_id: clack_common::utils::ClapId, _flags: ParamClearFlags) {
        self.state.record(HostEvent::ParamsClear {
            param_id: param_id.get(),
        });
    }
}

impl HostTimerImpl for CompleteHostMainThread {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        if self.state.timer_register_error.load(Ordering::SeqCst) {
            return Err(HostError::Message(
                "Simulated host timer registration error",
            ));
        }
        let id = TimerId(self.state.next_timer_id.fetch_add(1, Ordering::SeqCst));
        self.state
            .registered_timers
            .lock()
            .unwrap()
            .push((id, period_ms));
        self.state.record(HostEvent::TimerRegistered {
            timer_id: id.0,
            period_ms,
        });
        Ok(id)
    }

    fn unregister_timer(&self, timer_id: TimerId) -> Result<(), HostError> {
        if self.state.timer_unregister_error.load(Ordering::SeqCst) {
            return Err(HostError::Message(
                "Simulated host timer unregistration error",
            ));
        }
        self.state
            .unregistered_timers
            .lock()
            .unwrap()
            .push(timer_id);
        self.state.record(HostEvent::TimerUnregistered {
            timer_id: timer_id.0,
        });
        Ok(())
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// CompleteHostAudioProcessor
// ═══════════════════════════════════════════════════════════════════════════

pub struct CompleteHostAudioProcessor {
    state: CompleteHostState,
}

impl CompleteHostAudioProcessor {
    pub fn new(state: &CompleteHostState) -> Self {
        Self {
            state: state.clone(),
        }
    }
}

impl<'a> AudioProcessorHandler<'a> for CompleteHostAudioProcessor {}

#[cfg(feature = "heap-audit")]
struct PauseTrackingGuard(bool);

#[cfg(feature = "heap-audit")]
impl PauseTrackingGuard {
    fn new() -> Self {
        let prev = neural_amp_modeler_rs::common::alloc_audit::is_tracking_active();
        neural_amp_modeler_rs::common::alloc_audit::set_tracking_active(false);
        Self(prev)
    }
}

#[cfg(feature = "heap-audit")]
impl Drop for PauseTrackingGuard {
    fn drop(&mut self) {
        neural_amp_modeler_rs::common::alloc_audit::set_tracking_active(self.0);
    }
}

impl HostTailImpl for CompleteHostAudioProcessor {
    fn changed(&mut self) {
        self.state.tail_changed_count.fetch_add(1, Ordering::SeqCst);
        // `clap_host_tail::changed()` is legal on `[audio-thread]`; isolate
        // the test harness's own `Vec<HostEvent>` bookkeeping from the plugin
        // allocation audit (concurrent unscoped `NamLogger` records can fill
        // any fixed pre-allocation and force a `Vec` growth here).
        #[cfg(feature = "heap-audit")]
        let _pause = PauseTrackingGuard::new();
        self.state.record(HostEvent::TailChanged);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// CompleteHost
// ═══════════════════════════════════════════════════════════════════════════

pub struct CompleteHost;

impl HostHandlers for CompleteHost {
    type Shared<'a> = CompleteHostShared;
    type MainThread<'a> = CompleteHostMainThread;
    type AudioProcessor<'a> = CompleteHostAudioProcessor;

    fn declare_extensions(builder: &mut HostExtensions<Self>, shared: &Self::Shared<'_>) {
        builder.register::<HostThreadCheck>();
        builder.register::<HostLog>();
        builder.register::<HostLatency>();
        builder.register::<HostTail>();
        builder.register::<HostParams>();
        builder.register::<HostPresetLoad>();
        if shared.state.enable_timer_support.load(Ordering::SeqCst) {
            builder.register::<HostTimer>();
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Bootstrap helpers
// ═══════════════════════════════════════════════════════════════════════════

pub fn make_test_plugin_with_custom_state(
    state: CompleteHostState,
) -> (
    PluginEntry,
    HostInfo,
    PluginInstance<CompleteHost>,
    CompleteHostState,
) {
    let entry =
        PluginEntry::load_from_clack::<clack_plugin::entry::SinglePluginEntry<NamClapPlugin>>(
            c"/test",
        )
        .expect("Failed to load PluginEntry");

    let host_info = HostInfo::new(
        "NamHarness",
        "CI Suite",
        "https://github.com/fabiohl/NAM-Plug",
        "0.1.0",
    )
    .unwrap();

    state.set_main_thread();

    let state_shared = state.clone();
    let state_mt = state.clone();

    let instance = PluginInstance::<CompleteHost>::new(
        move |_| CompleteHostShared::new(&state_shared),
        move |_: &CompleteHostShared| CompleteHostMainThread::new(&state_mt),
        &entry,
        c"br.eti.fabiolima.nam-plug",
        &host_info,
    )
    .expect("Failed to instantiate plugin with harness");

    (entry, host_info, instance, state)
}

pub fn make_test_plugin_with_harness() -> (
    PluginEntry,
    HostInfo,
    PluginInstance<CompleteHost>,
    CompleteHostState,
) {
    make_test_plugin_with_custom_state(CompleteHostState::new())
}

pub fn fire_timer(instance: &mut PluginInstance<CompleteHost>, timer_id: TimerId) {
    let handle = instance.plugin_handle();
    if let Some(timer) = handle.get_extension::<PluginTimer>() {
        timer.on_timer(&handle, timer_id);
    }
}

pub fn fire_registered_timer(
    instance: &mut PluginInstance<CompleteHost>,
    state: &CompleteHostState,
) {
    let timer_id = state
        .registered_timers
        .lock()
        .unwrap()
        .first()
        .copied()
        .map(|(id, _)| id);
    if let Some(id) = timer_id {
        fire_timer(instance, id);
    }
}

pub fn make_harness_audio_processor(state: &CompleteHostState) -> CompleteHostAudioProcessor {
    state.set_audio_thread();
    CompleteHostAudioProcessor::new(state)
}

pub fn process_block_harness_fallible(
    started: &mut StartedPluginAudioProcessor<CompleteHost>,
    in_l: &mut [f32],
    in_r: &mut [f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    events: Option<&InputEvents<'_>>,
) -> Result<(ProcessStatus, EventBuffer), PluginInstanceError> {
    let mut input_ports = AudioPorts::with_capacity(2, 1);
    let mut output_ports = AudioPorts::with_capacity(2, 1);

    let mut in_ch = [in_l, in_r];
    let input_audio = input_ports.with_input_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_input_only(in_ch.iter_mut().map(InputChannel::constant)),
    }]);
    let out_ch = [out_l, out_r];
    let mut output_audio = output_ports.with_output_buffers([AudioPortBuffer {
        latency: 0,
        channels: AudioPortBufferType::f32_output_only(out_ch.into_iter()),
    }]);
    let mut output_events_buffer = EventBuffer::new();
    let mut out_ev = OutputEvents::from_buffer(&mut output_events_buffer);

    let status = started.process(
        &input_audio,
        &mut output_audio,
        events.unwrap_or(&InputEvents::empty()),
        &mut out_ev,
        None,
        None,
    )?;

    Ok((status, output_events_buffer))
}

pub fn process_block_harness(
    started: &mut StartedPluginAudioProcessor<CompleteHost>,
    in_l: &mut [f32],
    in_r: &mut [f32],
    out_l: &mut [f32],
    out_r: &mut [f32],
    events: Option<&InputEvents<'_>>,
) -> EventBuffer {
    process_block_harness_fallible(started, in_l, in_r, out_l, out_r, events)
        .expect("process() failed")
        .1
}

pub fn perform_restart(
    instance: &mut PluginInstance<CompleteHost>,
    started: StartedPluginAudioProcessor<CompleteHost>,
    state: &CompleteHostState,
    audio_config: PluginAudioConfiguration,
) -> StartedPluginAudioProcessor<CompleteHost> {
    let stopped = started.stop_processing();
    instance.deactivate(stopped);

    state.restart_requested.store(false, Ordering::SeqCst);

    let state_ap = state.clone();
    let stopped = instance
        .activate(
            move |_, _| make_harness_audio_processor(&state_ap),
            audio_config,
        )
        .expect("Failed to re-activate during restart");
    stopped
        .start_processing()
        .expect("Failed to start processing after restart")
}

pub fn extract_plugin_shared(
    instance: &mut PluginInstance<CompleteHost>,
) -> *const crate::clap::plugin::NamClapShared {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` belongs to the live `instance`; `handle` runs the
    // closure synchronously while the instance is borrowed, and the returned
    // shared pointer is only dereferenced by the caller while it stays alive.
    unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<NamClapPlugin>::handle(
            raw_ptr,
            |wrapper| Ok(wrapper.shared() as *const crate::clap::plugin::NamClapShared),
        )
    }
    .expect("Failed to get plugin wrapper")
}

/// Extracts a raw `*const` to the plugin's main thread (`NamClapMainThread`).
///
/// The caller should dereference this with `unsafe { &*ptr }` and ensure
/// the `PluginInstance` outlives the dereferenced reference. Used by tests that
/// drive `load_model()`/`load_cabsim()` and inspect the staged-swap slot.
///
/// `*const` (not `*mut`): clack 0.2.0 exposes the main thread through `&self`
/// ("Embrace Reentrancy"), so tests reach it through a shared reference —
/// exactly like the host does. Interior mutability (`Cell`/`RefCell`) keeps
/// the staged slots reachable without `&mut`.
pub fn extract_plugin_main_thread(
    instance: &mut PluginInstance<CompleteHost>,
) -> *const crate::clap::plugin::NamClapMainThread<'static> {
    let raw_ptr = instance.plugin_handle().as_raw_ptr();
    // SAFETY: `raw_ptr` belongs to the live `instance`; `handle` runs the
    // closure synchronously while the instance is borrowed, so the main-thread
    // reference it yields cannot outlive the plugin instance.
    unsafe {
        clack_plugin::extensions::wrapper::PluginWrapper::<NamClapPlugin>::handle(
            raw_ptr,
            |wrapper| {
                Ok(wrapper.main_thread() as *const crate::clap::plugin::NamClapMainThread<'static>)
            },
        )
    }
    .expect("Failed to get plugin wrapper")
}

// ═══════════════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
#[path = "host_harness_test.rs"]
mod tests;
