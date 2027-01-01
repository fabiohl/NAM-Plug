<!--
SPDX-License-Identifier: GPL-3.0-or-later
Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
-->

# NAM-Plug Architecture: CLAP Plugin

This document is the primary architecture reference and source of truth for **NAM-Plug**, a Neural Amp Modeler (NAM) audio plugin built on the CLAP (CLever Audio Plug-in) specification for Linux.

NAM-Plug wraps the low-latency DSP neural inference engine provided by the [`NeuralAmpModeler-rs`](https://github.com/fabiohl/NeuralAmpModeler-rs) library crate into a production-grade CLAP plugin. It manages plugin lifecycle, DAW parameter automation, lock-free real-time audio processing, state persistence, host extension compliance, and a hardware-accelerated declarative graphical user interface (Slint).

> **Scope Boundary:** For microarchitectural details on neural model execution (WaveNet, LSTM, ConvNet, Linear), SIMD kernels (AVX2 `x86-64-v3`), polyphase resamplers, half-band FIR filters, or model loading formats (`.nam`/`.namb`), see the core engine documentation in [`NeuralAmpModeler-rs`](https://github.com/fabiohl/NeuralAmpModeler-rs) (`docs/architecture.md`).

---

## 1. System Topology & Thread Model

NAM-Plug enforces strict thread segregation to guarantee Real-Time (RT) safety during audio processing while providing responsive UI rendering and host DAW coordination.

```text
┌─────────────────────────────────────────────────────────────────────────────┐
│                            DAW Host Environment                             │
└──────┬──────────────────────────────────┬───────────────────────────┬───────┘
       │ (C-ABI Extensions)               │ (process() Callback)      │ (Host Window)
       ▼                                  ▼                           ▼
┌─────────────────────────────┐  ┌─────────────────────────┐  ┌────────────────────────┐
│        Main Thread          │  │    Audio Thread (RT)    │  │       GUI Thread       │
│  - Plugin Lifecycle         │  │  - Hard RT Contract     │  │  - Slint Event Loop    │
│  - Parameter Scanning       │  │  - Zero Heap Alloc      │  │  - "nam-slint-gui"     │
│  - State Save / Load        │  │  - Zero Mutex Locks     │  │  - Slint v1.19 FemtoVG │
│  - nam-model-loader Offload │  │  - Zero Blocking I/O    │  │  - Wayland & X11       │
│  - GC Tier 1 Disposal       │  │  - DSP Signal Chain     │  │  - Async rfd FileDialog│
│                             │  │                         │  │  - 5-Zone UI Layout    │
└──────────────┬──────────────┘  └────────────▲────────────┘  └───────────┬────────────┘
               │                              │                           │
               │ SPSC Command Queues          │ Atomics & Peak Telemetry  │
               └──────────────────────────────┴───────────────────────────┘
```

### 1.1 Thread Roles & Hard Contracts

- **Main Thread (Host):**

  - **Lifecycle & State:** Handles plugin lifecycle (`init`, `activate`, `deactivate`, `destroy`), parameter scanning, and DAW project state serialization/restoration (`clap_plugin_state`).
  - **Worker Offloading:** Dispatches asynchronous `.nam`/`.namb` model loading to `"nam-model-loader"` and CabSim IR reading via `cabsim::loader`.
  - **Garbage Collection:** Drains the Tier 1 SPSC deallocation queue (`gc_tx`).
  - **Autonomous Housekeeping:** When `clap_plugin_timer_support` is available, registers a periodic 250 ms watchdog timer with the host. This timer executes `housekeeping()` (recovering poisoned RT processors via `request_restart()`, announcing dynamic PDC latency changes via `HostLatency::changed()`, updating alert bits lazily without `Instant::now()` on idle ticks, and draining GC queues) followed by `emit_pending_logs_after_housekeeping()` (avoiding a duplicate alert-bit pass per tick) independently of GUI events. Falls back to event-driven housekeeping on hosts without timer support.

- **Audio Thread (RT):**

  - Driven exclusively by the host `process()` callback (`PluginAudioProcessor::process` in `src/clap/processor/mod.rs`).

  > [!IMPORTANT]
  > **Hard Real-Time Contract:** Zero heap allocations, zero mutex locks, zero blocking I/O, zero panics. Operates directly on host audio buffers using host-driven single-callback processing.

- **GUI Thread:**

  - Dedicated `"nam-slint-gui"` event loop thread running `slint::run_event_loop_until_quit()` with Slint 1.19 (FemtoVG / winit backend).
  - Fully isolated from the audio thread, synchronizing peak telemetry, DSP load, and parameter changes via `SlintViewModel` at 60 Hz (relaxed to 30 Hz while the signal is silent and the UI idle; suspended while the window is hidden).

### 1.2 Host vs. Plugin Real-Time Boundary & `rt-hardening` Delegation

The underlying DSP engine (`NeuralAmpModeler-rs`) provides an optional `rt-hardening` feature with Linux system utilities for memory locking (`mlockall`), thread scheduling (`SCHED_FIFO`), CPU core affinity, and PM-QoS (`/dev/cpu_dma_latency`).

**Architectural Decision:** `NAM-Plug` **strictly disables** `rt-hardening`. Process-level real-time hardening is the exclusive responsibility of the DAW host:

1. **Address Space Isolation (`mlockall`):** As a dynamic shared library (`cdylib`), calling `mlockall(MCL_CURRENT | MCL_FUTURE)` from inside a plugin would lock all virtual pages belonging to the host and sibling plugins, risking immediate `ENOMEM` in production sessions with large sample libraries.
2. **Thread Scheduling & Affinity (`sched_setscheduler`, `pthread_setaffinity_np`):** Audio threads are created and scheduled by the DAW host. Forcing `SCHED_FIFO` or thread pinning from within a plugin disrupts host multicore load-balancing and violates the CLAP specification.
3. **Global System Resources (`PM-QoS`):** `/dev/cpu_dma_latency` is a system-wide resource; individual plugins must not contend for global DMA latency locks.

**Local RT Safety Invariants:** While delegating host-level thread policy to the DAW, `NAM-Plug` enforces strict real-time discipline internally:

- **Scoped FTZ / DAZ:** Every `process()` block, `reset()` and the one-shot setup in `start_processing()` run under an RAII guard (`FtzDazGuard` in `src/clap/processor/ftz.rs`) that asserts FTZ (bit 15) and DAZ (bit 6) in MXCSR on `x86_64`, or `FPCR.FZ` (bit 24) on `aarch64`, and restores the host's exact control register on scope exit, including unwind. On `aarch64`, when `FEAT_AFP` is implemented and `FPCR.AH=1`, `FZ` governs output flushing while `FIZ` governs input flushing; behavior depends on instruction/feature support. Activation runs its prewarm under the same guard. No FP control state is left modified after `activate`, `start_processing`, `reset`, `stop_processing` or `deactivate`.
- **Scoped activation precision:** The activation-precision slot is thread-local, so it is shared by every instance on the calling thread. Each DSP entry point (`activate` prewarm, `start_processing` setup, `reset`, and every `process()` block) installs its own instance mode through `ActivationTlsGuard` (`src/clap/processor/activation_tls.rs`) and restores the previous slot value on exit, so instances with different precisions can alternate on one thread without observing each other.
- **Host sample-rate ceiling:** The DSP runs at most at 384 kHz (`MAX_DSP_SAMPLE_RATE`). A host activated above that rate is accepted, its audio passes through dry and latency-compensated instead of being processed at a mismatched rate, and a diagnostic is logged at activation. Re-activating at a supported rate restores processing.
- **Strict Audio Callback Contract:** Zero heap allocations (enforced via `heap-audit`), zero mutex locks, zero blocking I/O, and zero panics.
- **Passive RT Telemetry:** Thread scheduling, CPU affinity, and processing health are passively reported through lock-free atomic bitmasks (`RtStatusFlags`).

---

## 2. Compilation Strategy & Feature Flags

`NAM-Plug` compiles into a dynamic shared library (`libnam_plug.so`, installed as `nam_plug.clap`) plus auxiliary binaries under `src/bin/`.

| Binary                   | Required Feature | Role                                                                                        |
|:------------------------ |:---------------- |:------------------------------------------------------------------------------------------- |
| `ui_preview`             | —                | Standalone GUI preview without a DAW host.                                                  |
| `plug_ab_opt`            | —                | A/B optimization ceremony comparator (`plug_ab_opt compare`), see §9.7.1.                   |
| `pgo_profiling_workload` | `testing`        | Representative DSP workload used to collect PGO profiles in `utils/build-release.sh`.       |
| `nam_perf_guard`         | `testing`        | Performance certification gate for the shipped `.clap` artifact (`nam_perf_guard certify`). |
| `ab_opt_bench`           | `testing`        | Per-variant benchmark driver consumed by the A/B ceremony.                                  |
| `plug_long_receipt`      | `testing`        | Typed receipt emitter/verifier and release certifier (`plug_long_receipt certify`).         |

| Feature Flag | Default | Description                                                                                                            |
|:------------ |:------- |:---------------------------------------------------------------------------------------------------------------------- |
| `testing`    | No      | Enables internal test harnesses, fixture resolution, and the testing-only binaries listed above.                       |
| `heap-audit` | No      | Activates the global allocation counting allocator (`CountingAllocator`) for RT-safety verification.                   |
| `gui-x11`    | No      | Enables display-server GUI lifecycle tests; exercised only by the dedicated Xvfb `gui` phase of `utils/tests-long.sh`. |

```bash
# Standard release build (produces target/release/libnam_plug.so)
cargo build --release

# Development build with testing harness
cargo build --features testing
```

### 2.1 Link-Time Symbol Hardening & ELF Interposition Defense

To prevent fatal runtime CPU spin loops in Linux release builds caused by dynamic linker (`ld.so`) symbol interposition:

- **The ELF Interposition Hazard:** When third-party dependencies define bare C-ABI fallback routines for standard math functions (`log10f`, `atan2f`, `acosf`, etc.) with global visibility, `ld.so` resolves dynamic `JUMP_SLOT` relocations back to the local plugin binary instead of system `libm.so.6`. This creates a self-referential `trampoline -> PLT -> GOT -> trampoline` infinite loop (100% CPU spin, zero syscalls).
- **Hardening Guard (`build.rs`):** the anonymous version script ([`.cargo/hide-libm-shadow.map`](../.cargo/hide-libm-shadow.map)) is applied via `-Wl,--version-script=...` and `-Wl,--undefined-version` to every executable target (`bins`, `tests`, `benches`, `examples`), demoting shadowed `libm` symbols to `local` binding so dynamic calls resolve strictly to the system's `libm.so.6`. The CLAP `cdylib` relies on rustc's own anonymous export list (`global: clap_entry + Slint vtables; local: *`), which already localizes every other symbol: GNU `ld.bfd` rejects combining that mandatory list with a second version script, whereas `rust-lld` tolerates it. Both linkers are verified with `nm -D` (`clap_entry` exported; no `libm` function defined as a global dynamic symbol).
- **Reference:** For the in-depth disassembly trace and relocation analysis, see [`NeuralAmpModeler-rs/docs/postmortem-libm-symbol-interposition.md`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/postmortem-libm-symbol-interposition.md).

---

## 3. Plugin Descriptor & Parameter Surface

### 3.1 Plugin Descriptor

Returned by `nam_descriptor()` (`src/clap/descriptor.rs`) during host scan without heap allocation:

| Field        | Value                                                              |
|:------------ |:------------------------------------------------------------------ |
| **ID**       | `br.eti.fabiolima.nam-plug`                                        |
| **Name**     | `NAM-Plug`                                                         |
| **Vendor**   | `Fabio Lima`                                                       |
| **URL**      | `https://github.com/fabiohl/NAM-Plug`                              |
| **Features** | `["audio-effect", "distortion", "gate", "mono"]` (CLAP 1.2.2 spec) |

Each neural model executes 1-in/1-out or 1-in/2-out inference; buffer extraction and VU metering adapt dynamically to mono or stereo host track configurations.

### 3.2 Parameter Surface Catalog

Exposed via `src/clap/extensions/params/` and synchronized via `src/clap/processor/params.rs` (using engine parameters from `RtProcessingParams`). Parameter IDs are `u32` constants (`PARAM_*`, 0–18; 19 parameters total):

| Parameter                | ID                             | Type    | Range / Options                                                                                                       | Description                                                                                                              |
|:------------------------ |:------------------------------ |:------- |:--------------------------------------------------------------------------------------------------------------------- |:------------------------------------------------------------------------------------------------------------------------ |
| **Input Gain**           | `input_gain_db` (0)            | dB      | `-24.0` to `+24.0` (default `0.0`)                                                                                    | Pre-inference gain, sample-accurate smoothed. Legacy out-of-range values are soft-clamped on load.                       |
| **Output Gain**          | `output_gain_db` (1)           | dB      | `-48.0` to `+24.0` (default `0.0`)                                                                                    | Post-inference gain, sample-accurate smoothed. Out-of-range values are clamped on load for every state version.          |
| **Gate Threshold**       | `gate_threshold_db` (2)        | dB      | `-90.0` to `0.0` (default `-70.0`)                                                                                    | Noise-gate opening threshold, preserved while `Gate Active` is off.                                                      |
| **Bypass**               | `bypass` (3)                   | Binary  | `0.0` (false / default) / `1.0` (true)                                                                                | Disables full plugin processing (64-sample click-free linear crossfade passthrough).                                     |
| **Active Model**         | `active_model` (4)             | String  | `0.0` to `1000.0` (Read-only, default `0.0`)                                                                          | Filename / identification of currently loaded model.                                                                     |
| **Adaptive Compute**     | `adaptive_compute` (5)         | Stepped | `0` (`Off`), `1` (`Conservative` / default), `2` (`Aggressive`)                                                       | CPU-based dynamic degradation FSM.                                                                                       |
| **Slim Override**        | `slim_override` (6)            | Stepped | `0` (`Auto` / default), `1` (`ForceFull`), `2` (`ForceLite`)                                                          | Slimmable A2 container submodel selection.                                                                               |
| **Oversampling**         | `oversample` (7)               | Stepped | `0` (`Off` / default), `1` (`2x`), `2` (`4x`)                                                                         | Activation oversampling factor.                                                                                          |
| **Activation Precision** | `activation_precision` (8)     | Stepped | `0` (`Fast`), `1` (`Standard` / universal default)                                                                    | Math mode (`Standard` exact / `Fast` Padé-minimax).                                                                      |
| **Calibrate Input**      | `calibrate_input` (9)          | Binary  | `0` (`Off` / default) / `1` (`On`)                                                                                    | Enables pre-nonlinearity input calibration from model `input_level` dBu (`Calibration` module).                          |
| **Input Cal Level**      | `input_calibration_level` (10) | dBu     | `-60.0` to `+60.0` dBu (default `12.0`)                                                                               | Reference 0 dBFS input level in dBu used for calibrated gain equations (`Calibration` module).                           |
| **Output Mode**          | `output_mode` (11)             | Stepped | `0` (`Raw`), `1` (`Normalized` / default), `2` (`Calibrated`)                                                         | Output level normalization mode (`loudness`, `output_level`, or unity) (`Calibration` module).                           |
| **Gate Mode**            | `gate_mode` (12)               | Stepped | `0` (`Silence`), `1` (`Musical` / default)                                                                            | Gate topology (`Silence` post-IR Schmitt gate vs `Musical` pre-IR expander).                                             |
| **Cabinet Bypass**       | `cab_bypass` (13)              | Binary  | `0.0` (false / default) / `1.0` (true)                                                                                | Independently bypasses the cabinet slot with constant PDC latency and 64-sample cosine crossfade (`Cabinet` module).     |
| **IR Level Policy**      | `ir_level_policy` (14)         | Stepped | `0` `LoudnessNormalized` (default), `1` `RmsNormalized`, `2` `Preserved`, `3` `PeakNormalized`, `4` `LegacyNamPlugin` | IR kernel level policy, shared with NAM-Audio-Pipe.                                                                      |
| **DC Blocker**           | `dc_blocker` (15)              | Binary  | `0.0` (Off) / `1.0` (On / v3 default)                                                                                 | Post-IR 5 Hz `f64` TDF-II DC blocker.                                                                                    |
| **Gate Active**          | `gate_active` (16)             | Binary  | `0.0` (Inactive / v3 default) / `1.0` (Active)                                                                        | Dedicated gate enable; threshold is preserved while inactive.                                                            |
| **Output Limit**         | `output_limit` (17)            | Stepped | `0` `Off` (default), `1` `Clamp`, `2` `SoftClip`                                                                      | Zero-latency playback protection (true-peak is standalone-only to avoid hidden PDC).                                     |
| **Gate Profile**         | `gate_profile` (18)            | Binary  | `0.0` (Off / default) / `1.0` (On, `-80 dB` profile)                                                                  | Selects the `-80 dB` Musical gate profile while preserving base `Gate Threshold` and `Gate Active` (`StateEnvelope` v4). |

The table lists the host-facing (authoritative) ranges and defaults. The GUI uses the same ranges (`INPUT` −24 to +24 dB, `OUTPUT` −48 to +24 dB); values written by the GUI are clamped by the parameter layer (`src/clap/extensions/params/mod.rs`). Legacy `v0`–`v2` states preserve their historical defaults and are soft-clamped only when outside the unified range.

Model file paths (`.nam`/`.namb`) and Cabinet slot file paths (`.wav`, `.nam`, or `.namb`) are managed as **DAW State Properties** (`clap_plugin_state`), enabling project-level serialization and restoration.

### 3.3 Mandatory Asset Identity (SHA-256)

Every asset reference persisted in state **must** carry its SHA-256 hex digest (`model_hash` / `ir_hash`, exactly 64 characters) — representing the content-based portable identity of the file.

> **Asset Verification Invariant:** No asset is adopted without a valid digest verified in the same restore cycle, preventing silent corruption across different machines.

| Path Context                           | Verification Policy                                                                                                                                                                                                                                                                                                                                                 |
|:-------------------------------------- |:------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Full Restore** (Project / Duplicate) | If `model_path` exists, the digest is mandatory and must match the file at restore time. A missing, malformed, or divergent digest rejects that path. The basename fallback executes only when the expected digest exists and matches a candidate. Full state without an expected digest results in an explicit failure — leaving the previously active DSP intact. |
| **Basename Search** (Cross-Machine)    | A candidate file is adopted only when its computed digest equals the saved `model_hash`. A reference without a saved hash is rejected outright.                                                                                                                                                                                                                     |
| **CabSim IR**                          | The same rule applies: an `ir_path` without a matching `ir_hash` never loads the WAV file.                                                                                                                                                                                                                                                                          |
| **Legacy Presets (No Hash)**           | Rejected during automatic restore. Users migrate presets via the explicit GUI action — loading the model/IR file via the dialog recomputes the digest and saves an updated preset.                                                                                                                                                                                  |
| **State Save**                         | `state.save` and `state-context.save` refuse to persist any asset reference lacking a well-formed digest.                                                                                                                                                                                                                                                           |

All adoption paths compute the digest up-front and **fail closed** if it cannot be computed (e.g., file exceeding the 256 MiB streaming-hash limit). An asset without a digest is never adopted and never persisted. Verified WAV IR bytes are decoded in memory via `NeuralAmpModeler-rs` 5.0's `CabSimLoadedIr` API with zero temporary-file round-trip.

---

## 4. CLAP Extensions Framework

Extensions are registered in `declare_extensions()` (`src/clap/plugin/mod.rs`) via `clack-extensions`:

| Extension                              | Reference File                                  | Purpose                                                                                      |
|:-------------------------------------- |:----------------------------------------------- |:-------------------------------------------------------------------------------------------- |
| `clap_plugin_audio_ports`              | `src/clap/extensions/audio_ports.rs`            | Single main input/output audio port (Mono 1 ch or Stereo 2 ch per negotiated config).        |
| `clap_plugin_audio_ports_config`       | `src/clap/extensions/audio_ports.rs`            | Layout negotiation: Config 0 ("Mono", default) and Config 1 ("Stereo"). Selection when off.  |
| `clap_plugin_audio_ports_config_info`  | `src/clap/extensions/audio_ports.rs`            | Introspection of active configuration and port characteristics per configuration ID.         |
| `clap_plugin_configurable_audio_ports` | `src/clap/extensions/audio_ports.rs`            | Host-driven push negotiation for symmetric Mono (`1 ch`) or Stereo (`2 ch`) when off.        |
| `clap_plugin_audio_ports_activation`   | `src/clap/extensions/audio_ports_activation.rs` | Port activation gating; rejects port > 0; strictly rejects Float64 (`f32` only).             |
| `clap_plugin_params`                   | `src/clap/extensions/params/`                   | Parameter mapping, DAW automation, gesture tracking, and `flush()`.                          |
| `clap_plugin_state`                    | `src/clap/extensions/state.rs`                  | DAW project state serialization (parameters + model path + IR path).                         |
| `clap_plugin_state_context`            | `src/clap/extensions/state_context.rs`          | Context-aware state restore (distinguishes portable presets vs. project duplicates).         |
| `clap_plugin_latency`                  | `src/clap/extensions/latency.rs`                | Dynamic latency reporting (resampler + oversample + CabSim total delay).                     |
| `clap_plugin_track_info`               | `src/clap/extensions/track_info.rs`             | Host track color synchronization to GUI accent theme.                                        |
| `clap_plugin_remote_controls`          | `src/clap/extensions/remote_controls.rs`        | Three 8-slot control pages (*Gain & Gate*, *Calibration & Cabinet*, *Quality & Protection*). |
| `clap_plugin_param_indication`         | `src/clap/extensions/param_indication.rs`       | GUI visual cues for mapped/automated/overridden parameter status.                            |
| `clap_plugin_preset_load`              | `src/clap/extensions/preset_load.rs`            | Direct model loading (`.nam`/`.namb`) from host preset browser.                              |
| `clap_plugin_render`                   | `src/clap/extensions/render.rs`                 | Offline render detection. Forces `AdaptiveCompute::Off` + `Standard` activation precision.   |
| `clap_plugin_tail`                     | `src/clap/extensions/tail.rs`                   | Host tail query reporting remaining CabSim IR ring-out frames.                               |
| `clap_plugin_timer_support`            | `src/clap/extensions/timer.rs`                  | Periodic 250 ms watchdog timer driving autonomous housekeeping and RT recovery.              |
| `clap_plugin_gui`                      | `src/clap/extensions/gui.rs`                    | Hardware-accelerated Slint GUI with native X11 XEmbed embedding and floating fallback.       |

> [!NOTE]
> `clap_plugin_track_info` drives a 2 px header accent strip (`track_accent_color`), and `clap_plugin_param_indication` renders mapping/automation/override rings and corner dots on the `INPUT`, `OUTPUT`, and `GATE` knobs in the Slint GUI.

Besides the plugin factory, `NamEntry` (`src/clap/entry.rs`) registers a **preset discovery factory** (`NamPresetDiscoveryFactory`, `src/clap/factory/preset_discovery.rs`) that serves `.nam`/`.namb` model metadata from `~/.nam/models` to host browsers. Using `IndexerInfo` at `create_provider()` time, it declares `CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN` (with per-file `load_key` metadata) for PreSonus/Fender indexers and `CLAP_PRESET_DISCOVERY_LOCATION_FILE` for Bitwig Studio and other standard indexers, while `PluginPresetLoadImpl::load_from_location` (`src/clap/extensions/preset_load.rs`) accepts both location kinds symmetrically and preserves `PresetLocationOrigin` across asynchronous model load notifications.

### 4.1 Windowing Support Matrix

| Negotiation (`is_floating`)         | Wayland Session (`WAYLAND_DISPLAY`)                                                                | X11 Session / XWayland                                       |
|:----------------------------------- |:-------------------------------------------------------------------------------------------------- |:------------------------------------------------------------ |
| `CLAP_WINDOW_API_X11`, **embedded** | `create` rejected unless `DISPLAY` reachable (XWayland); forces X11 loop → **Native XEmbed child** | **Native XEmbed child** of the host `Window` (preferred API) |
| `CLAP_WINDOW_API_X11`, floating     | X11 floating window via XWayland                                                                   | Plugin-owned top-level X11 window                            |
| `CLAP_WINDOW_API_WAYLAND`, floating | Native Wayland top-level window (preferred API)                                                    | Wayland window if compositor is present; else rejected       |
| `CLAP_WINDOW_API_WAYLAND`, embedded | **Rejected** (no XEmbed equivalent on Wayland per CLAP spec)                                       | **Rejected**                                                 |

**Guarantees:**

- An embedded request is honored **only** when true embedding succeeds (create-time viability gate + strict `set_parent` error path). The plugin never silently delivers a floating window for an embedded request and never creates two windows.
- Repeated `create`/`destroy` cycles and multiple in-process instances share the process-wide GUI worker (`SharedGuiWorker`).

#### 4.1.1 Host Integration Compatibility Matrix

| Host / Session                             | GUI Presentation                      | Operational Behavior                                                                                                                                                                                                                                                                                                                   |
|:------------------------------------------ |:------------------------------------- |:-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Bitwig Studio** (X11)                    | Embedded (XEmbed)                     | Native XEmbed child window integration; fully verified.                                                                                                                                                                                                                                                                                |
| **REAPER** (Native Linux, X11)             | Embedded (XEmbed)                     | Native XEmbed child window integration; fully verified.                                                                                                                                                                                                                                                                                |
| **X11 Hosts in General**                   | Embedded / Floating                   | Supported as negotiated by host (`is_floating`).                                                                                                                                                                                                                                                                                       |
| **Fender Studio Pro 8.2** (Linux, Wayland) | Generic Host Controls (No Plugin GUI) | Host requests only embedded Wayland (`CLAP_WINDOW_API_WAYLAND` with `is_floating = false`) and does not negotiate floating by host design, falling back to its native generic parameter controls. Preset browsing/loading from `~/.nam/models` via `CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN` and `.song` state persistence are verified. |
| **Wayland Hosts Requesting Floating**      | Floating Window (*Experimental*)      | Plugin code supports `CLAP_WINDOW_API_WAYLAND` with `is_floating = true`; marked **experimental** due to absence of an available test host that negotiates floating windows under Wayland.                                                                                                                                             |

### 4.2 Audio Port Layout Negotiation Protocol

NAM-Plug negotiates channel configurations using standard CLAP `audio-ports-config` and `configurable-audio-ports`:

- **Design Comparison:** Declaring two independent mono ports (`Port 0` and `Port 1`) violates standard DAW track semantics; DAWs (such as Bitwig, Reaper) treat `Port 1` as an auxiliary sidechain or secondary bus rather than the Right channel of a stereo track. In contrast, `audio-ports-config` allows declaring full layout sets over a single main port, while `configurable-audio-ports` supports host-driven push negotiation (`can_apply_configuration()` / `apply_configuration()`) for symmetric Mono (`1 ch`) or Stereo (`2 ch`) on port 0:
  - **Config 0 (`Mono`, default):** 1 main port with 1 channel. Maintains backward compatibility with mono-only sessions and provides zero-overhead mono processing. In mono mode, only the active channel (L) is processed; the inactive side remains in full bypass with zero DSP CPU consumption.
  - **Config 1 (`Stereo` / Dual-Mono):** 1 main port with 2 channels (always announced; the former `dual-mono` Cargo feature no longer exists). Enables two independent, identical L/R dual-mono inference chains and independent CabSim IR convolution pairs (`CabSimPair`) with zero channel crosstalk.
- **Strict Host Negotiation (No Automatic Track Adaptation):** If the host does not invoke `PluginAudioPortsConfig::select()` or `PluginConfigurableAudioPorts::apply_configuration()`, Config 0 (`Mono`) remains active. The plugin does NOT attempt automatic, heuristic content-based or track-type sniffing; audio routing and port width are negotiated strictly through the CLAP extension contract.
- **Deactivation Invariant:** Reconfiguration via `PluginAudioPortsConfig::select()` or `PluginConfigurableAudioPorts::apply_configuration()` is permitted only while the plugin is deactivated (rejected from `activate()` until `deactivate()` per CLAP contract).
- **Activation & Precision Safety:** `PluginAudioPortsActivation` governs port 0 activation. Requests with `SampleSize::Float64` are strictly rejected (`return false`) because NAM-Plug's DSP kernels run exclusively in IEEE-754 32-bit float (`f32`).
- **Validation Status & GAP-HOST-MONO-STEREO:** DSP parity, zero crosstalk, anti-collapse hysteresis, and port gating are fully validated in unit/integration harnesses (`src/clap/processor_dual_mono_test.rs`). However, live validation inside real DAW hosts (Bitwig, REAPER) for dynamic configuration selection, session save/reload migration, and exact CPU/RSS scaling is formally classified as an explicit GAP (GAP-HOST-MONO-STEREO) pending physical host testing.

---

## 5. Lock-Free Communication & RT Safety Architecture

Shared cross-thread state is anchored in `NamClapShared` (`src/clap/plugin/shared/mod.rs` and `state_blocks.rs` with its `state_blocks/{state,cold,telemetry,slimmable}.rs` submodules). The audio thread hot path uses **zero mutexes, zero locks, and zero allocations**, relying on atomic primitives and lock-free SPSC channels (`rtrb`).

```text
┌─────────────────────────────────────────────────────────────────────────────┐
│                          NamClapShared Allocation                           │
├─────────────────────────────────────────────────────────────────────────────┤
│  #[repr(align(128))] RtToUi      (RT Thread -> UI Reads)                    │
│    - ui_in_peak_l/r, ui_in_rms_l/r, ui_in_clipped, ui_peak_l/r,             │
│      ui_out_rms_l/r, ui_clipped, dsp_load_permille, xrun/non_finite/        │
│      prewarm epochs, active_channel_count, current_latency, cabsim_tail     │
├─────────────────────────────────────────────────────────────────────────────┤
│  #[repr(align(128))] UiToRt      (UI Thread -> RT Reads)                    │
│    - 18 Writable Parameter Atomics, gesture_flags, gui_param_generation     │
├─────────────────────────────────────────────────────────────────────────────┤
│  #[repr(align(128))] ColdShared  (Main / UI / RT Setup)                     │
│    - SPSC Command, GC & Box-GC Queues, RetiredBoxOverflow, pending_model,   │
│      IR/Cab state, alive_fence                                              │
└─────────────────────────────────────────────────────────────────────────────┘
```

### 5.1 Cache-Line Isolation (`#[repr(align(128))]`)

To eliminate CPU cache bouncing (False Sharing) between the high-frequency audio thread and the UI/Main threads:

- **`RtToUi`** — Dedicated 128-byte aligned cache line for telemetry communicated from RT to UI (`ui_in_peak_l`, `ui_in_peak_r`, `ui_in_rms_l`, `ui_in_rms_r`, `ui_in_clipped`, `ui_in_clip_indicator`, `ui_peak_l`, `ui_peak_r`, `ui_out_rms_l`, `ui_out_rms_r`, `ui_clipped`, `ui_clip_indicator`, `ui_gate_active`, `ui_gate_gr_db`, `current_latency`, `cabsim_tail_samples`, `active_channel_count`, `dsp_load_permille`, `dsp_overload_peak_permille`, `xrun_epoch`, `non_finite_epoch`, `prewarm_starvation_epoch`, `prewarm_pending`).
  - Peak levels are accumulated across audio blocks by RT via `AtomicU32::fetch_max` and read/cleared by UI via `swap(0.0f32.to_bits())` without TOCTOU races.
  - The sticky clip flags (`ui_in_clipped`, `ui_clipped`) are set by RT and cleared by UI upon acknowledgement.
- **`UiToRt`** — Dedicated 128-byte aligned cache line for the 18 writable parameter atomics written by UI (`input_gain_db`, `output_gain_db`, etc.) and the `gui_param_generation` counter.
- **`ColdShared`** — Dedicated 128-byte aligned structure for low-frequency channels (`param_tx`/`rx`, `gc_tx`/`rx`, `box_gc_tx`/`rx`, `box_overflow`) and lifecycle flags (`alive_fence`, pending payloads).

### 5.2 Generation-Counter Parameter Synchronization

To prevent loading 18 atomic parameter fields on every audio block when parameters are stationary:

1. UI/Main updates parameter atomics and executes `fetch_add(1, Release)` on `gui_param_generation`.
2. Audio thread performs a single `Acquire` load of `gui_param_generation`. If unchanged, per-parameter reads are skipped. If incremented, it reads parameter targets with `Relaxed` ordering and passes them to `ParamSmoother`.

### 5.3 Three-Tier Real-Time Garbage Collection Cascade

Deallocating complex DSP structures (`Box<StaticModel>`, `Box<NamResampler>`, `ConvEngine`, `OversampleEngine`) on the audio thread causes allocator locks and priority inversion. Disposal cascades through three lock-free tiers (`gc_cascade` in `neural_amp_modeler_rs::common::spsc::gc`):

```text
RT Thread (Replaced Asset)
       │
       ▼
[Tier 1: SPSC gc_tx (32 slots)] ──────► Drained by Main Thread (housekeeping)
       │ (if full)
       ▼
[Tier 2: Processor Parking Lot (16 slots)] ──► Flushed back to SPSC next block;
       │                                          single-owner handoff on deactivate
       │ (if full)
       ▼
[Tier 3: GcOverflowBuffer Atomic Ring] ────► Controlled Leak + Sets RT_STATUS_GC_OVERFLOW
```

1. **Tier 1 (SPSC GC Queue):** Push to `gc_tx` (32 slots). The main thread drains and drops objects during periodic `housekeeping()`.
2. **Tier 2 (Processor Parking Lot):** Fixed array `[Option<GcItem>; 16]` inside `PluginAudioProcessor`. Flushed back to SPSC whenever capacity frees. At plugin teardown, `deactivate()` passes `&mut parking_lot` to `drain_gc_final()` for single-owner disposal on the main thread.
3. **Tier 3 (`GcOverflowBuffer`):** Atomic ring buffer probed via `compare_exchange` without overwriting undrained slots; off-RT control-thread backpressure rejects swaps before saturation (`PushError::GcSaturated`), while direct RT saturation raises `RT_STATUS_GC_OVERFLOW` without dropping heap memory on the audio thread.

Consumed boxed command envelopes (`ClapParamPayload`, `SlimmableRebuild`) follow a parallel zero-allocation retirement channel (`box_gc_tx` / `box_gc_rx` with `RetiredBoxOverflow` in `src/clap/plugin/retired_box.rs`) so heap envelopes are freed strictly on the main thread.

### 5.4 Poison-Resilient Activation Rollback Guard (`ActivateRollbackGuard` & `StagedItemsRollbackGuard`)

During plugin `activate()` (`src/clap/processor/activate.rs`), channel receivers (`param_rx`, `slimmable_rx`), `gc_tx`, and `deactivated_dsp` are transferred to the audio processor under `ActivateRollbackGuard` (`src/clap/processor/rollback.rs`). If activation panics or fails midway, `Drop` recovers poisoned mutexes and restores all resources back into `ColdShared` without dropping them on the audio thread.

Furthermore, `StagedItemsRollbackGuard` guarantees that any staged state restore or hot-swap payloads (`StagedRestore`, `StagedSwap`) are disarmed only upon successful processor construction, restoring staged items back to `NamClapMainThread` if activation encounters an error or early returns.

### 5.5 Cold-Path Latency Caching (`cached_effective_latency`)

Recomputing effective latency (resampler latency + oversample latency + CabSim IR latency) requires arithmetic and multiple structure queries. Effective latency is cached in `cached_effective_latency` (`src/clap/processor/state.rs`) and recomputed strictly during cold swap routines (`cold_load_model`, `cold_load_cabsim`, `apply_oversample`), eliminating latency math from the hot `process_events` path while driving instant PDC updates via `clap_plugin_latency`.

### 5.6 FFI Lifetime Safety, Panic Guard & Multi-Instance Isolation

- **Refcounted Shared State (`Arc<GuiSharedState>`):** `NamClapShared` owns plugin shared state through `Arc<GuiSharedState>` (`src/clap/plugin/shared/mod.rs`). Windows, background file pickers, and teardown reaper threads all hold refcounted references, preventing use-after-free conditions.
- **Logical Validity Gate (`alive_fence`):** An `Arc<AtomicBool>` lowered in `NamClapShared::drop`. During teardown, the main thread lowers the fence and joins background threads before releasing state. Callbacks gated by the fence become no-ops, preventing callbacks to the host after `destroy()`.
- **Safe Host Bridge (`GuiHostBridge`):** Stores the raw host pointer as `NonNull<()>` and reconstructs `HostSharedHandle<'static>` on demand, reflecting the CLAP guarantee that the host outlives the plugin.
- **C-ABI Panic Guard & Processor Poisoning Latch:** All CLAP entry points wrap execution in `catch_unwind(AssertUnwindSafe(..))`. If a panic occurs on the audio thread:
  1. The panic payload is dropped without allocation (`panic_to_error` uses static catalog messages).
  2. The processor latches `self.poisoned = true`, zeroes output audio ports, and asserts `RT_STATUS_PROCESSOR_POISONED`.
  3. Subsequent audio blocks execute an $O(1)$ containment branch, maintaining silence and returning `Ok(ProcessStatus::Continue)` without allocations or I/O, preventing panic cascades and acoustic spikes.
  4. Off-RT, the main thread detects the poisoned bit during `housekeeping()` and triggers `host.request_restart()`.
  5. Upon `deactivate()`, corrupted DSP state is discarded (`deactivated_dsp = None`). Subsequent activation cleanly resumes processing.
- **Multi-Instance Isolation:** Every instance receives a unique `instance_id` (`next_instance_id()`). Diagnostics and logging sinks are scoped per instance, preventing crosstalk in multi-track DAW sessions.

### 5.7 Deferred Model Load (`pending_model`)

When DAW state is restored prior to `activate()`, the host buffer size (`max_frames_count`) is unknown. The model payload is cached in `ColdShared::pending_model` and flushed via `flush_pending_model()` during `activate()` or initial `housekeeping()`.

**UI Synchronization Invariant:**

- `commit_prepared_model` publishes identity (`params.model_path/hash`) up-front, but display telemetry (`ui_model_metadata`, `ui_model_name`, `model_load_counter`, and error clearing) lands together in `finish_commit_ui`. The UI advances only after the model is retained.
- `flush_pending_model` uses an RAII restore guard: any error re-inserts the model into `pending_model` for retry instead of dropping it, setting `RT_STATUS_MODEL_LOAD_FAILED` and populating `ui_load_error_msg`.

### 5.8 Channel Preservation and DSP Resource Reuse on `deactivate()`

Calling `deactivate()` (`src/clap/processor/deactivated.rs`) returns SPSC channel consumers (`param_rx`, `gc_tx`, `slimmable_rx`) back into `ColdShared`, allowing hosts to stop and restart audio processing without reconstructing channels or reallocating memory.

Additionally, `DeactivatedDspState` preserves heavy DSP resources (active neural model weights, CabSim convolution pair, polyphase resamplers, streaming resample buffers, and oversampling engines) across deactivate/activate cycles:

- **Model weights:** Reusable unconditionally across activations, as weights are independent of host sample rate and buffer size.
- **CabSim convolution pair:** Reusable across buffer size (quantum) renegotiations because the underlying driver partitions blocks internally; only an effective host sample rate change forces a rebuild.
- **Resampler & Streaming buffers:** Reused if the newly negotiated host sample rate and maximum block size match the preserved configuration.
- **Poisoning Invariant:** If the processor was poisoned by a runtime panic, `deactivated_dsp` is discarded (`None`) so that the subsequent activation rebuilds a clean DSP pipeline from scratch.

### 5.9 Transactional State Restore (Stage / Commit / Ack)

State restoration (`clap_plugin_state`, `clap_plugin_state_context`, and preset loading) follows a 3-phase **Stage → Commit → Ack** protocol ensuring atomic transitions where no observer ever sees a hybrid of two restore generations:

1. **Stage:** `build_restore_package()` validates asset digests, resampler feasibility, and parameter subsets. Heavy resources (model, IR adapter) are moved **by value** into the transaction without modifying active DSP state.
2. **Commit (RT):** The package is pushed as a single `ClapParamPayload::RestoreTxn` item into the SPSC command ring. The audio thread applies model, IR, and parameters atomically in a single audio block without heap allocation.
3. **Ack:** Once the audio thread acknowledges the sequence number (`is_acked(seq)`), `publish_restore()` updates UI metadata, parameter atomics, and host state flags. UI and disk observe the new state only after the audio thread has committed it.

### 5.10 Host Log & Host Call Quiescence and Teardown Protocol

To prevent Use-After-Free (UAF) of the host handle when tearing down plugin instances:

- **Strict Memory Safety over Bounded Teardown:** Under the CLAP specification, the DAW host owns the `clap_host` pointer and can deallocate it immediately once `destroy()` returns. If a background worker (`ModelLoader`, `SharedGuiWorker`, `file_dialogs`) or logger thread is executing a host callback (`host_log.log()`, `request_callback()`, `request_flush()`, `gui_host.closed()`), returning before that callback finishes causes an immediate UAF crash.
- **Coordination Mechanisms:**
  - **`HostLogQuiescence`:** Coordinates logger sinks, ensuring `host_log.log()` dispatches quiesce cleanly before the host sink is cleared.
  - **`HostCallQuiescence`:** Unified barrier coordinating all external host calls from detachable threads (`request_callback`, `request_flush`, `closed`).
  1. **Immediate Rejection:** As soon as instance teardown begins (`alive_fence` lowered), all subsequent calls from detachable threads return `None` immediately without contacting the host.
  2. **Zero-CPU Wait:** In-flight calls are waited on via `Condvar` rather than busy-spinning.
  3. **Grace Period & Telemetry:** If an in-flight foreign host callback exceeds 50 ms, diagnostic `[E2130 | HOST_LOG_QUIESCENCE_STALLED]` or `[E2131 | HOST_CALL_QUIESCENCE_STALLED]` is emitted once, outside the coordinator mutex.
  4. **Quarantine Teardown Policy (no free while the host may be active):** Memory safety wins over resource liberation. After the deadline the diagnostic is emitted, but the wait remains until `in_flight == 0`; plugin resources (host handle, sinks, shared state) are **not** freed, dropped or reused while a host call may still be executing. If the host never returns, the resources stay quarantined with the blocked thread instead of being released under a possible Use-After-Free. A poisoned coordinator mutex is recovered via `into_inner`, `in_flight` is still decremented by the RAII guard, and the poisoning is reported — it can neither leave the count stuck nor spin forever without a diagnostic.
- **Teardown Execution Sequence (`NamClapMainThread::drop`):**
  1. Emit remaining telemetry logs.
  2. Unregister instance sink from `NamLogger`.
  3. Quiesce `HostLogQuiescence` (50 ms grace period, wait for `in_flight == 0`).
  4. Clear host log sink slot.
  5. Unregister periodic watchdog timer.
  6. Lower `alive_fence` (`store(false, Ordering::Release)`).
  7. Quiesce `HostCallQuiescence` (50 ms grace period, wait for in-flight calls to complete).
  8. Synchronous GUI teardown (`teardown_gui_resources`): close window, join workers or hand off to reaper.
  9. Final GC drain of SPSC and overflow rings.
- **Validation Status & GAP-HOST-LOG-TEARDOWN-BOUND:** The coordinators' thread-safety, immediate closure, clean completion and the blocked-host path are tested in unit tests (`src/clap/plugin/quiescence.rs`) and product integration tests (`tests/clap_quiescence_test.rs`), which prove with explicit synchronization that a real in-flight host call finished before `destroy()` returned and that subsequent calls are rejected. Because memory safety strictly precludes returning — and precludes freeing — while a foreign host callback is executing, a buggy or deadlocked host callback can delay teardown indefinitely and leaves the plugin resources quarantined. This trade-off is formally documented as an explicit GAP (GAP-HOST-LOG-TEARDOWN-BOUND).

---

## 6. DAW Audio Processing & DSP Pipeline

The audio thread entry point `PluginAudioProcessor::process()` (`src/clap/processor/mod.rs`) executes the signal chain:

```mermaid
graph TD
    HostInput[/"Host Input Buffer"/] --> DryDelay["DryDelayLine (circular ring, L/R)"]
    DryDelay --> BypassCheck{"Bypass Active?"}
    BypassCheck -->|"Yes"| RunBypass["copy_delayed_dry_to_output() (Latency-compensated passthrough)"]
    BypassCheck -->|"No"| ChanExt["extract_channels() (Mono / Dual-Mono Stereo)"]

    ChanExt --> InGain["Input Gain (SIMD + ParamSmoother)"]
    InGain --> InMeter["Input Metering Tap (ui_in_peak / ui_in_rms)"]
    InMeter --> InStage["Input Stage (Dither, Gate Detector & smoother_cal_in)"]

    InStage --> GateCheck{"Silence Gate Closed?"}
    GateCheck -->|"Yes"| ZeroBuf["Fill Scratch Buffer with 0.0"]
    GateCheck -->|"No"| InferEngine["run_inference() (NamResampler, NamModel, 2x/4x OS)"]

    ZeroBuf --> OutStage
    InferEngine --> OutStage["Output Stage (Dither Comp, Musical/Silence Gate, smoother_cal_out, AdaptiveCompute)"]

    OutStage --> CabCheck{"Cabinet Slot Loaded?"}
    CabCheck -->|"Yes"| CabSlot["Exclusive Cab Slot (.wav UPOLS or 1x1/1x2 .nam/.namb) + PARAM_CAB_BYPASS"]
    CabCheck -->|"No"| OutGain
    CabSlot --> OutGain["Output Gain + Output Limiter (SIMD + ParamSmoother)"]

    OutGain --> OutMeter["Output Metering Tap (ui_peak / ui_out_rms)"]
    OutMeter --> HostOutput[/"Host Output Buffer"/]
```

### 6.0 Processor Subsystem Architecture (`src/clap/processor/`)

To ensure strict separation of concerns, the real-time audio processor lifecycle is decomposed into dedicated, cohesive submodules:

| Submodule               | Role & Responsibilities                                                                                                                                                                                                                                                                                                                                                                                     |
|:----------------------- |:----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **`activate.rs`**       | Off-RT activation entry point: buffer pre-allocation (`AlignedVec`), SPSC channel extraction, staged restore/swap adaptation, DSP component assembly, and initial latency reporting (submodules `activate/{build,helpers,sri}.rs` hold construction, buffer/CabSim/rollback helpers, and SRI bank assembly).                                                                                                |
| **`deactivated.rs`**    | `DeactivatedDspState` definition and `deactivate()` lifecycle implementation, preserving reusable heavy DSP assets off the audio thread.                                                                                                                                                                                                                                                                    |
| **`activation_tls.rs`** | RAII `ActivationTlsGuard` scoping the thread-local activation precision to one DSP entry point and restoring the previous slot value on exit or unwind.                                                                                                                                                                                                                                                     |
| **`ftz.rs`**            | RAII `FtzDazGuard` asserting hardware FTZ/DAZ denormal flushing (`MXCSR` on `x86_64`, `FPCR.FZ` on `aarch64`) during block rendering and restoring host FP control state on drop with zero leakage.                                                                                                                                                                                                         |
| **`mod.rs`**            | CLAP `PluginAudioProcessor` trait implementation for `NamClapProcessor`: `start_processing()` thread setup, top-level callback (`process()`), reset logic, and panic containment.                                                                                                                                                                                                                           |
| **`dsp/`**              | Audio signal chain (channel extraction, latency-compensated dry delay, noise gate FSM, neural inference, peak/EWMA RMS telemetry) and the `orchestrator/` event scheduler with sub-block slicing. The orchestrator keeps the block entry and shared port-slicing helper in `orchestrator.rs`, with wet/dry/event/telemetry methods in sibling submodules (`wet.rs`, `dry.rs`, `events.rs`, `telemetry.rs`). |
| **`events/`**           | SPSC command ring drainage (`RtSwapHandler` binding), host event handling, GUI parameter sync, cabinet neural rebuild dirty/generation signaling, and latency monitoring (`mod.rs`, plus `command_handler.rs` and `slimmable_handler.rs`).                                                                                                                                                                  |
| **`gc.rs`**             | Allocation- and lock-free disposal of replaced resources (parking lot + overflow buffer), see §5.3.                                                                                                                                                                                                                                                                                                         |
| **`heap_audit.rs`**     | `CountingAllocator` registration under the `heap-audit` feature.                                                                                                                                                                                                                                                                                                                                            |
| **`params.rs`**         | Atomic parameter snapshotting, `ParamSmoother` integration, and the split-borrow `ParamTarget` construction used by host events, GUI sync, and scheduled RT events.                                                                                                                                                                                                                                         |
| **`prewarm_policy.rs`** | Proportional zero-budget stabilization policy and execution step sizing for two-phase model resets.                                                                                                                                                                                                                                                                                                         |
| **`rollback.rs`**       | Panic-resilient resource recovery guard (`ActivateRollbackGuard`).                                                                                                                                                                                                                                                                                                                                          |
| **`state.rs`**          | `NamClapProcessor` struct declaration, click-free `BypassCrossfader` state machine, and cabinet neural rebuild state (`cab_neural_dirty` / generation tracking).                                                                                                                                                                                                                                            |

### 6.1 Execution Sequence

1. **Subnormal & Denormal Setup:** First block applies one-shot thread setup (`apply_rt_thread_setup()`), and every callback asserts Flush-To-Zero / Denormals-Are-Zero (`MXCSR` on `x86_64`, `FPCR.FZ` on `aarch64`) via RAII `FtzDazGuard` (`src/clap/processor/ftz.rs`), restoring the host's control register upon exit.
2. **Event & Command Draining (`process_events()`):** Drains command and slimmable rings via `RtSwapDrain` schedulers (at most one structural swap per callback), then updates local parameter targets from GUI atomics.
3. **Channel Extraction (`extract_channels()`):** Maps host input buffers into contiguous working scratch buffers and detects active channel count (`1` or `2`) for adaptive metering.
4. **Input Gain, IN Metering & Stage:** Applies user input gain (SIMD + `ParamSmoother`), records post-trim/pre-model IN peak and EWMA RMS telemetry, injects anti-subnormal dither (`-220 dBFS`), evaluates the Noise Gate FSM, and applies input calibration (`smoother_cal_in`).
5. **Neural Inference (`run_inference()`):**
   - Upsamples host sample rate to native 48 kHz via minimum-phase polyphase `NamResampler` (bypassed if host rate is 48 kHz).
   - Accepts validated `1→1` (mono / dual-mono `model_l`/`model_r`) and coupled `1→2` (mono-in / stereo-out `model_l`) external amp models (with optional 2x/4x oversampling; off-RT buffer pre-sizing via `compute_amp_model_max_buffer_size` covers resampling + 4× OS). `Sequential` chains with multichannel interior stages remain accepted; MIMO (`>=2` in), `>2` out, `0`-ch, and inconsistent `Container` submodels are rejected fail-closed off-RT (`InvalidModelTopology` / `E1305`).
   - **DAW Routing Policy (`NeuralAmpModeler.cpp:393,780,877`):** `1→1` preserves independent L/R dual-mono; `1→2` averages stereo host inputs `0.5 * (L + R)` before Stage 1, triggers `MusicalNoiseGate` coherently (`apply_shared_gain_stereo`), and emits stereo L/R; mono host output buses (`out_r` absent) downmix stereo signals `0.5 * (L + R)` (`NeuralAmpModeler.cpp:906`), including stereo dry bypass.
   - Downsamples 48 kHz back to host sample rate.
6. **Output Stage & Degradation Check:** Compensates dither, applies `Silence` gate fade ramps or `Musical` downward-expander gain, applies output calibration/normalization (`smoother_cal_out`), and checks block deadlines for `AdaptiveCompute` CPU fallback.
7. **Cabinet Stage (Optional Single Exclusive Slot):** Executes either Uniform-Partitioned Overlap-Save (UPOLS) frequency-domain convolution (`WavIr` via `ConvEngine::process()`) for `.wav` IRs **or** a dedicated `1→1` or `1→2` neural cabinet model (`CabNamSlot` with dedicated `StreamingResampleBuffer`, off-RT dirty/generation rebuilds on sample-rate/oversampling changes, averaging `0.5 * (amp_L + amp_R)` when feeding stereo amp output into a `1→2` cabinet, strict unity gain isolated from amp calibration and `IrLevelPolicy`). Compatible WaveNet post-stack heads are supported by the engine; MIMO/`>2`-ch/inconsistent `Container` models fail closed. Independent `PARAM_CAB_BYPASS` (13) routes the cabinet stage through a latency-aligned `DryDelayLine`, 64-sample cosine crossfade, lazy `reset()` on re-engagement, and steady-state DSP skip while preserving constant host PDC.
8. **Output Gain, Output Limiter & OUT Metering:** Applies output gain (SIMD + `ParamSmoother`), applies the configured zero-latency output limiter (`Off`/`Clamp`/`SoftClip`, `Off` pass-through), and updates OUT peak and EWMA RMS telemetry atomics.

### 6.2 Branchless FMA Bypass Crossfader (`process_crossfade_sub_block`)

To prevent clicks, pops, or phase artifacts when toggling plugin bypass:

- **Branchless Scalar FMA Loop:** The inner blend loop executes across `n_xfade` samples without internal branching (`wet[i] = dry[i] + (wet[i] - dry[i]) * mix`) using scalar FMA instructions. Under strict IEEE-754 semantics (avoiding non-compliant fast-math), scalar recurrence guarantees deterministic transitions.
- **Mix Clamping:** Mix parameters are clamped to `[0.0, 1.0]` at each step, preventing saturation artifacts.

#### 6.2.1 Latency-Compensated Dry Path (`DryDelayLine`)

The wet DSP chain introduces algorithmic latency (`cached_effective_latency` = resampler delay + oversampling filter delay + CabSim partition delay). The dry path is latency-compensated to match this delay exactly:

- **Pre-allocated Circular Ring:** `DryDelayLine` (`src/clap/processor/dsp/dry_delay.rs`) wraps two engine `DelayLine<f32>` rings allocated once in `activate()`.
- **Single Dry Source:** `process_sub_block` feeds raw host input into the ring every sub-block. Both the bypass output (`copy_delayed_dry_to_output`) and the crossfade blend consume this compensated dry signal, preventing phase cancellation and comb filtering.
- **Seamless Host PDC:** In the bypassed state, the output is delayed by the exact declared latency, ensuring host Plugin Delay Compensation (PDC) remains aligned without temporal jumps.

### 6.3 Model Gain Calibration Isolation

NAM models may supply embedded metadata (`input_level_dbu`, `output_level_dbu`, `loudness`). Linear calibration multipliers are computed in `f64::powf` (avoiding `GainLUT` ±30 dB saturation across the full `[-60, +60]` dBu calibration range) and driven through dedicated per-processor `smoother_cal_in` and `smoother_cal_out` exponential smoothers into `DspPipelineContext` rather than multiplying user gain smoothers:

- `input_mult_adj`: when `calibrate_input` is enabled and `input_level_dbu` exists, `10^((input_calibration_level_dbu - input_level_dbu) / 20)` applied post-gate / pre-nonlinearity; otherwise `1.0` (the noise gate continues evaluating raw pre-calibration input).
- `output_mult_adj`: `Raw` -> `1.0`; `Normalized` -> `10^((-18.0 - loudness) / 20)` if `loudness` exists else `1.0`; `Calibrated` -> `10^((output_level_dbu - input_calibration_level_dbu) / 20)` if `output_level_dbu` exists else `1.0`.
- **State Migration (`StateEnvelope` v2+):** Sessions persist `CalibrationState` (`calibrate_input`, `input_calibration_level_dbu`, `output_mode`), optional `gate_mode` (`Silence` / `Musical`), and optional `cab_bypass` (`bool`) alongside cabinet slot `.wav`/`.nam`/`.namb` identity (`ir_path` + `ir_hash`). Restoring `v0`/`v1` envelopes lacking `"calibration"` defaults calibration fields to legacy values (`calibrate_input = true`, `12.0` dBu, `Normalized`), while missing `gate_mode` / `cab_bypass` default cleanly to `Silence` / `false`; however, envelopes with missing or malformed `model_hash` / `ir_hash` are explicitly rejected at restore time and require manual reload via the GUI. In `Musical` mode, `MusicalNoiseGate` (re-exported from `NeuralAmpModeler-rs` via `src/clap/extensions/gate_mode.rs`) triggers post-user-trim / pre-calibration and applies gain post-model / pre-cabinet while keeping neural inference continuous without hard cutouts.
- **Extreme sample-rate / block-size limit:** `activate()` fails closed (returning `false` without crashing) when the computed model-rate FIFO exceeds `MAX_MODEL_CAP = 65536` frames (for example, host 4721 Hz with a 48 kHz model at block size 7249, or 8 kHz with a 96 kHz model at block size ≥ 5462).

### 6.3.1 Signal Conditioning Chain (v3)

The wet chain is `input trim → gate detection (pre-calibration) → input calibration → model → cabinet/IR → DC blocker → output calibration → output trim → output limiter` (`Musical` mode's expander applies its gain post-model / pre-cabinet):

- **DC blocker:** a 5 Hz `f64` TDF-II engine `DcBlocker` sits after `process_cabinet_stage`, including the cabinet-bypass and NAM-cabinet paths, so offset never reaches the output limiter or host.
- **Output limiter:** engine `OutputLimiter` is applied after the output gain in the steady, crossfade and tail-drain paths. The plugin exposes only the zero-latency policies (`Off`, `Clamp`, `SoftClip`); `TruePeak` is stored in v3 state for forward compatibility but maps to `SoftClip` to avoid unreported PDC.
- **Gate enable:** when `Gate Active` is false the gate is parked open without mutating the user's threshold, so enabling it later restores the v3 musical calibration.
- **IR policy:** `IrLevelPolicy` is re-exported from the engine; the default is `LoudnessNormalized` in v3. Policy changes rebuild the IR pair off-RT.

#### Calibration quick guide (dBu)

| Interface family                 | Typical 0 dBFS reference |
| -------------------------------- | ------------------------ |
| Generic / onboard                | `12.0 dBu`               |
| Focusrite Scarlett (3rd/4th gen) | `12.2 dBu`               |
| Audient iD / EVO                 | `13.5 dBu`               |
| RME / pro line-level             | `18.0 dBu`               |

The GUI exposes `0.1 dBu` steps and quick presets; the generic parameter panel
uses the same `Input Cal Level` parameter.

`StateEnvelope` v3 persists `dc_blocker`, `gate_active` and `output_limit`; `v0`–`v2` restore with `dc_blocker = false`, `gate_active = true` (legacy threshold-driven gate), `output_limit = Off`, `PeakNormalized` and `Silence` as applicable. `StateEnvelope` v4 adds `gate_profile` (default `false`); `v0`–`v3` payloads without it restore with the profile off. Input gain, output gain and gate threshold are clamped to their announced ranges on every restore. A state whose `version` is greater than the supported version is rejected without changing the current instance.

### 6.4 Host Event Scheduling, In-Block Slicing & Anomaly Containment

Host parameter automation and modulation events are processed through `ParamTarget::apply` (`src/clap/processor/dsp/orchestrator/worker.rs`), scheduled by `src/clap/processor/dsp/orchestrator.rs` and its event submodule:

1. **Bounded Event Buffer (`MAX_SCHEDULED_EVENTS`):** Input events are parsed into a pre-allocated buffer of 4096 entries. Floods exceeding capacity discard the excess events of that block in every build profile, asserting `RT_STATUS_SPSC_DRAIN_TRUNCATED` for off-RT logging; no debug assertion is raised.
2. **Sample-Accurate Sub-Block Slicing:** The block is partitioned into consecutive slices bounded by distinct event timestamps (`sub_end = scheduled_events[event_idx].time`). Sliced audio is processed through the DSP chain, events are applied at slice boundaries via the canonical split-borrow `ParamTarget`, and smoothers resynchronize.
3. **Effective Gain Range:** The effective input and output gain are the base value plus the host modulation amount, clamped to the announced range (input `[-24, +24] dB`, output `[-48, +24] dB`) before conversion. The gate threshold modulation is not clamped, so it can still hold the gate closed. Finite host values beyond the `f32` range saturate; non-finite values take the parameter default.
4. **Temporal Anomaly Policy:**
   - **Jittered Events (`time < block_offset`):** Clamped to `block_offset` and applied immediately before subsequent DSP processing.
   - **Out-of-Bounds Events (`time >= n_samples`):** Clamped to `n_samples` and applied at the block close boundary, guaranteeing parameter values are never lost.
   - **Telemetry:** Timing anomalies assert `RT_STATUS_EVENT_TIMING_ANOMALY` for off-RT diagnostic reporting via `log::warn!`.

### 6.4.1 Canonical Parameter Assignment & Drain Acknowledgments

- **Parameter Assignment:** Host `set_*` adapters, GUI `sync_*` snapshots, CLAP modulation copies, and scheduled RT events converge on `ParamTarget::apply` (`worker.rs`). GUI sync uses `apply_synced` so equality/tolerance checks do not republish atomics, while scheduled events and host adapters publish normally. Full `RtProcessingParams` snapshots remain on their snapshot-specific path. Gate-mode changes reset both `musical_gate` and `silence_hyst` from the same helper, including restore transactions and structural payloads.
- **Monotonic Acknowledgments:** The drain callback, rollback, and deactivation consumer publish absolute sequence watermarks through `ack_processed` (`fetch_max`) in `command_scheduler.rs`; the drain invokes it once in `after_drain`, and no load-then-store update remains.
- **Shared Port Slicing:** Wet and dry paths share `for_each_port_slice` for channel pairing, active-port gating and oversize chunking, while retaining their distinct gate/FSM/cabinet side effects in closures.
- **Model Install Registration:** Activation and RT install paths share `dsp/install.rs::on_model_installed`; main-thread identity publication stays in the loader.

### 6.5 Two-Phase Non-Finite Containment

Non-finite (NaN/Inf) host input samples poison recurrent neural network states. To contain poisoning without synchronous multi-millisecond resets:

1. **Detection:** Input stage detects non-finite samples and asserts `RT_STATUS_NON_FINITE_INPUT_DETECTED`.
2. **Fast Containment (O(1)):** At the start of the audio block, `NamModel::prewarm_reset()` restores model state without synchronous stabilization loops. Delay lines and parameter smoothers snap to target, clearing pre-fault history.
3. **Held Dry Block:** The faulted callback outputs latency-compensated dry audio (`process_dry_contained_block`) while the model reconverges over an amortized window, avoiding heavy blocking resets (1.8–4.2 ms) on the audio thread.

### 6.6 Transparent Oversize Block Slicing

When DAW hosts deliver audio buffers exceeding internal design limits (`n_samples > MAX_RESAMP_BUF`, where `MAX_RESAMP_BUF = 2048` frames):

1. **Cold Path Chunking:** `process_sub_block` branches via `cold_path()` to `process_sub_block_chunked`.
2. **Zero-Allocation Slicing:** Partitions the oversize block into successive slices of at most 2048 frames using pre-allocated scratch buffers (`SubBlockScratch`).
3. **DSP Continuity:** All stateful components (delay rings, crossfaders, smoothers, resamplers, CabSim partitions) advance continuously across slices without boundary clicks or state resets.

### 6.7 Dual-Mono & Stereo Processing Architecture

To support true dual-mono processing for stereo guitar tracks:

1. **Dual Independent Chains (`model_l` & `model_r`):** In Stereo mode (`CONFIG_ID_STEREO`), the loader builds two distinct model instances with identical weights and architectures. Both models maintain isolated recurrent/FIR histories, ensuring zero crosstalk between channels.
2. **Independent Dual-Mono CabSim (`CabSimPair`):** In Stereo mode with an active IR, convolution is processed via a stereo-decoupled `CabSimPair` (`l` and `r` adapters). Channel R is processed strictly along its own time axis and is never duplicated from Channel L.
3. **Zero-Cost Mono Mode:** In Mono mode (`CONFIG_ID_MONO`, default), only `model_l` and `cabsim_pair.l` are evaluated; the right channel remains in full bypass with zero DSP CPU consumption. No implicit downmixing or channel mixing is performed on incoming tracks.
4. **Anti-Collapse Invariant (`mono_epsilon`):** In standard mono processing, `apply_input_stage` computes channel divergence against `mono_epsilon` (`1e-4`) to collapse identical channels into a mono fast-path. In stereo dual-mono mode, `mono_epsilon` is clamped to `-1.0`. Because absolute difference `|L - R| >= 0.0 > -1.0`, the hysteresis detector never triggers, preventing independent guitar tracks from collapsing to mono during silent passages or identical musical intervals.
5. **Port Activation Gating:** Inactive input ports (`port_input_active == false`) zero the input buffers; inactive output ports (`port_output_active == false`) skip output slice writes entirely.

#### 6.7.1 Polyphase (SRI) Oversampling Bank

Instead of running the *dilated* graph at `M × fs` (the legacy rate-shifting
path, which introduces a tonal shift in every nonlinear model), the plugin can
run `M` **native** model instances on the deinterleaved phase planes. The
result is bit-identical to the dilated graph but free of the shift.

1. **Off-RT Construction:** The banks are built during `activate()` (or in the
   loader worker) by `src/clap/processor/activate/sri.rs` and handed to the
   audio thread, which never allocates a bank itself. The retained parsed
   model data (`Arc<NamModelData>`) is what allows the bank to be rebuilt
   without re-parsing the `.nam` file.
2. **Zero-Touch `Off`:** `OversampleFactor::Off` never builds a bank: the whole
   path is skipped, so the plugin keeps exactly the same allocation footprint
   it had before SRI was adopted.
3. **Coupled-Topology Support and Fallback (D1):** `SriModelBank` supports
   mono `(1,1)` models, True Dual-Mono (`1×1 + 1×1`) pairs, and coupled
   mono-to-stereo `(1,2)` models (with two independent half-band decimators
   inside the bank). Multi-input coupled topologies — `(2,1)` and `(2,2)` —
   fall back to `Off` with an explicit warning and telemetry. The fallback is
   *fail-safe*: the plugin keeps running and the applied factor is the one the
   bank actually applied, so the UI never advertises a factor that was not in
   effect.
4. **Intelligent Linear Bypass:** A `StaticModel::Linear` model is strictly
   linear and therefore aliasing-free. It keeps a single instance, bypasses
   oversampling and reports zero added latency even when `2×`/`4×` is
   requested.
5. **Latency Publication:** The native oversampling latency is converted to
   host samples with `convert_os_latency_to_host(os_native, host_rate,
   model_rate)` and folded into `initial_latency`, which is published through
   `clap_plugin_latency`. The dry path is latency-compensated against the
   same total, so the wet/dry alignment is preserved at every host rate.
6. **RT Ownership:** The installed banks are owned by the processor state and
   are handed to the DSP pipeline through `with_sri_banks`. When a bank is
   attached to a channel, it owns that channel's model and the adaptive
   compute FSM drives the bank instead of the legacy model slot.

### 6.8 Two-Phase Reset & Prewarm Liveness Architecture

To reconcile CLAP synchronous reset requirements with hard real-time deadlines:

1. **Phase Zero (Synchronous `reset()`):** Calls `NamModel::prewarm_reset()` in-place for active models (`model_l` and `model_r`), clearing filter/delay-line histories, phases, FIFOs, and smoothers without heap allocations. Rate/buffer bookkeeping is preserved. LSTM, WaveNet A1, and WaveNet A2 all satisfy the universal real-time callback budget (`p99 ≤ 1.33 ms` mono / `≤ 2.66 ms` stereo @ 48 kHz; diagnostic `release-nolto` measurement for `a2_example.nam`: mono `p50=110.63 µs, p99=144.92 µs`; stereo `p50=154.28 µs, p99=214.13 µs`, pending final pinned-core certification in `utils/tests-long.sh` `rt-heap` phase).
2. **Phase One (Proportional Prewarm Amortization):** The stabilization zero feed is amortized across subsequent audio callbacks using `compute_prewarm_step()`. The step scales dynamically with callback frame count and is strictly bounded by the callback period safety margin (75% budget minus overhead). In dual-mono mode (`chains = 2`), the sample step budget is scaled by active chains so that stepping both models never exceeds the real-time deadline.
3. **Liveness & Zero-Budget Starvation Fallback:** When host callbacks are too small to fit even a single sample without breaching RT deadlines (`available_ns < step_cost_ns`), prewarm work is deferred (`step = 0`) to preserve the audio deadline and output remains strictly on the latency-compensated dry path (`process_dry_contained_block`). If zero-budget callbacks persist, upon reaching `PREWARM_ZERO_BUDGET_STARVATION_LIMIT` (64 callbacks), the transition triggers a single host callback request (`host.request_callback()`) and increments `prewarm_starvation_epoch` telemetry. Subsequent zero-budget callbacks do NOT re-request host callbacks, preventing callback storms. Any elevated EWMA sample cost is cleared to retry against conservative table costs. When the host resumes standard quantum, prewarm converges deterministically and wet processing commences with deterministic parity matching a fresh instance.

---

## 7. Graphical User Interface (Slint GUI Architecture)

The graphical interface is built using Slint (v1.19) under `src/clap/gui/`.

```text
┌─────────────────────────────────────────────────────────────────────────────┐
│                       NAM-Plug Slint GUI Architecture                       │
├─────────────────────────────────────────────────────────────────────────────┤
│  5-Zone UI Layout (main.slint)                                              │
│    Zone 1: Identity Bar (Brand, SIMD badge, ModelCard, IrCard)              │
│    Zone 2: Gain & Gate Stages (INPUT/OUTPUT/GATE knobs, Gate ON/OFF, Sil/Mus, Gate LED) │
│            + Oversample (Off/2×/4×), Precision (Std/Fast),                  │
│            + Calibration (CAL IN, dBu stepper) & Out (Raw/Norm/Cal)         │
│    Zone 3: Meters Section (Dual IN/OUT VuMeter: Mono/Stereo, RMS, Clip)     │
│    Zone 4: Master Bypass (ToggleSwitch, "DSP ACTIVE" / "BYPASS")            │
│    Zone 5: Status Bar (SR, BUF, LAT, CH, DSP load, alert pill, backend)     │
├─────────────────────────────────────────────────────────────────────────────┤
│  Rendering Pipeline: Slint v1.19 ──► FemtoVG / OpenGL backend via winit     │
├─────────────────────────────────────────────────────────────────────────────┤
│  Windowing: X11 embedded (native XEmbed) + X11/Wayland floating fallback    │
│             Process-shared GUI worker thread + bounded teardown reaper     │
├─────────────────────────────────────────────────────────────────────────────┤
│  Async File Picker: rfd (Background Worker File Dialog, Non-Blocking)       │
└─────────────────────────────────────────────────────────────────────────────┘
```

### 7.1 Module Organization

- `src/clap/gui/mod.rs` — GUI entry point, default window dimensions (`600x312`), and `GuiHostBridge`.
- `src/clap/gui/worker.rs` — Process-shared GUI worker thread (`SharedGuiWorker`; submodules `worker/{thread,jobs,lifecycle}.rs`) owning the Slint platform and event loop.
- `src/clap/gui/x11_embed.rs` — X11 XEmbed embed-at-creation engine and backend selection hooks.
- `src/clap/gui/lifecycle.rs` — `GuiLifecycle` finite state machine for window visibility.
- `src/clap/gui/slint/main.slint` — Declarative 5-Zone UI layout (`MainWindow`).
- `src/clap/gui/slint/` — Modular Slint components (`RotaryKnob`, `VuMeter`, `ToggleSwitch`, `SelectorButton`, `LedIndicator`, `ModelCard`, `IrCard`).
- `src/clap/gui/slint_view_model/` — `SlintViewModel` (`mod.rs`, `callbacks.rs`, `formatting.rs`, `gate_profile.rs`, `telemetry.rs`): bridges Slint properties with plugin atomics, drives adaptive 60/30 Hz polling, and applies peak-meter ballistics.
- `src/clap/gui/file_dialogs.rs` — Asynchronous background file pickers using `rfd::AsyncFileDialog`.
- `src/clap/gui/dialog_state.rs` — Lock-free state synchronization for file dialogs.
- `src/bin/ui_preview.rs` — Standalone binary for rapid visual inspection without a DAW host.

### 7.2 Telemetry Synchronization & Peak-Meter Ballistics

- A Slint timer polls atomic telemetry from `NamClapShared::rt_to_ui` at 60 Hz (`TELEMETRY_PERIOD_FULL`), relaxing to 30 Hz (`TELEMETRY_PERIOD_LOW`) while the signal is below −90 dBFS and the UI is idle; the timer is suspended with the window.
- Peak levels follow IEC 60268-10-inspired peak-programme ballistics (constants in `src/clap/gui/slint_view_model/telemetry.rs`), paired with continuous EWMA RMS cores ($\tau = 300\text{ ms}$) for both IN and OUT stages:
  - **Attack:** Immediate (single-block peak capture).
  - **Decay:** Exponential release with a per-frame multiplier of `0.962` (`BALLISTICS_DECAY_RATE`, ≈ 20 dB in ~1.0 s at 60 Hz).
  - **Peak-Hold Indicator:** 2.0-second retention (`PEAK_HOLD_FRAMES = 120`) before release.
  - **Dual Clip LEDs:** Independent `IN CLIP` and `OUT CLIP` latching indicators cleared on user click. Both latch only for magnitudes strictly greater than 1.0 (0 dBFS); an exact ±1.0 does not trigger them (`IN CLIP` reads the post-trim input, `OUT CLIP` the post-gain output peak).
- **Adaptive Track Configuration:** Adapts automatically between centered mono IN/OUT bars and independent stereo L/R IN/OUT bars based on `active_channel_count`.

#### 7.2.1 Identity and Status-Bar Readouts

- **`model_arch` (Live):** Displays loaded model architecture (e.g., WaveNet A1, LSTM) from `ui_model_metadata` in the `ModelCard`. Shows `"No model loaded"` when inactive.
- **`simd_badge` (Static, Zone 1):** Displays the runtime-detected instruction set (`"AVX2+FMA"`), set once per window creation.
- **`SR` / `BUF` / `LAT` / `CH` (Live, Zone 5):** Host sample rate, last block size, total latency as `"<N> spl (<ms> ms)"`, and active channel layout.
- **`dsp_load_text` (Live, Zone 5):** Formatted as `"{pct}% DSP"` from `rt_to_ui.dsp_load_permille`, with an LED that holds for 2 seconds after an overload (XRUN) and a hover hint.
- **`backend_text` (Static, Zone 5):** Displays the negotiated window backend (`"X11 (Embedded)"`, `"X11 (Floating)"`, `"Wayland (Floating)"`).

#### 7.2.2 Status Alert Banner

Operational warnings are derived off-RT from `ColdShared::ui_alert_bits` and displayed as status bar pills with tooltips:

- Captures processor poisoning, host contract violations, CabSim errors, resampler rebuild failures, dynamic CPU degradation, and non-finite input events (3-second hold).

### 7.3 Process-Shared GUI Worker & Bounded Teardown (`nam-gui-reaper`)

**Thread-Pinning Rationale:** Slint 1.19 binds its platform, event loop, and window hooks to the thread that first initializes it. In in-process CLAP hosts loading multiple or recreated instances, spawning a thread per window or per plugin instance causes `SetPlatformError` ("The Slint platform was initialized in another thread"). NAM-Plug therefore runs **one** process-shared `"nam-slint-gui"` thread for the lifetime of `NamEntry`, even when zero plugin instances are open.

**Shared Event Loop & Per-Instance Isolation:**

- The shared worker initializes the Slint/winit backend once on demand and runs `slint::run_event_loop_until_quit()`, draining commands queued from any host main thread via `slint::invoke_from_event_loop`.
- Each window generation receives a monotonic `WindowGenId`. Non-`Send` `MainWindow` and `SlintViewModel` values live strictly inside a `thread_local!` map on the `"nam-slint-gui"` thread.
- `OpenWindow` runs serially on the GUI thread: it writes the target X11 parent id to `x11_embed`, calls `MainWindow::new()` inside `catch_unwind`, and restores `EMBED_TARGET = 0` immediately via an RAII guard, eliminating races on the process-global XEmbed hook.
- Mixed-backend requests (`BACKEND_KIND` pinned to non-X11 vs. embedded X11) fail closed before enqueuing `OpenWindow`.

**Teardown Protocol:**

1. When the host invokes `gui.destroy()`, the user closes the window, or a plugin instance is destroyed, `CloseWindow { gen_id }` removes only that instance's entry from the map, drops its `SlintViewModel` (and telemetry timer), hides and drops the window inside `catch_unwind`, and sends an acknowledgement within a bounded 2000 ms timeout. It **never** calls `slint::quit_event_loop()`, so sibling instances keep running unaffected.
2. During instance destruction, `alive_fence` is lowered before `CloseWindow`, ensuring any residual callback becomes a no-op even if the acknowledgement times out.
3. When the last loaded `NamEntry` drops with zero open windows, the plugin enqueues `Shutdown` (`slint::quit_event_loop()`) and joins the shared worker with a bounded 2000 ms timeout, falling back to a detached `"nam-gui-reaper"` thread if the backend delays release.
4. **Known Slint 1.19 Limit (`deinit()` → `init()` without `dlclose()`):** Once the process-global event loop has exited during `deinit()`, Slint 1.19 does not support re-initializing the platform in the same process without an intervening `dlclose()`. Subsequent `open_window()` / `set_parent()` calls return an honest error instead of panicking or hanging.

### 7.4 Asynchronous Model Loader (`nam-model-loader`)

Model loading is divided into two phases:

1. **Prepare Phase (Off-RT):** File reading, JSON parsing, SHA-256 calculation, and model/resampler instantiation execute on a dedicated background thread (`"nam-model-loader"`).
2. **Commit Phase (Main Thread):** The completed result is swapped atomically on the main thread and pushed to the audio thread via SPSC command queues.

- **Adaptive Structural Rebuild Offload:** The model loader also offloads allocation-heavy tasks for the audio thread, including WaveNet slimmable slices and oversampling engine rebuilds. The main thread's housekeeping watchdog accelerates from 250 ms to 50 ms while a rebuild is pending.
- **Slimmable Request Identity:** Each slimmable request carries a monotonic identity plus its channel/generation snapshot. The worker tags the rebuilt payload with that identity and the main thread acknowledges it with a CAS: a result built for request A can never clear the flag of a newer request B published while A was in flight. A model swap cancels the pending request and re-arms or clears the adaptive registration, so the FSM never publishes channel widths derived from a model that is no longer loaded.

### 7.5 GUI Lifecycle State Machine

Window visibility is governed by `GuiLifecycle` (`Hidden → ShowRequested → Active → HideRequested → Hidden`):

- **Host-driven:** `create()`, `show()`, and `hide()` initiate state transitions on the main thread.
- **Backend-driven:** The GUI worker notifies the main thread upon window readiness (`WindowReady`) or user closure (`gui_user_closed`), advancing the state machine off-RT.

### 7.6 X11 Embedding Architecture

NAM-Plug supports native X11 window embedding (XEmbed) under Linux using Slint's `with_winit_window_attributes_hook` (`unstable-winit-030` feature).

**Architectural Decision: Embed-at-Creation:**

- **Mechanism:** Before creating the window, `BackendSelector` registers a hook that applies `.with_embed_parent_window(parent_id)`. Winit creates the window as a direct child of the host window and sets the `_XEMBED` property at creation time.
- **Alternative Rationale:**
  - *Reparent-after-creation (Rejected):* Reparenting after mapping causes race conditions with Window Managers and requires an external X11 connection.
  - *Custom WindowAdapter (Rejected):* Re-implements complex window management already handled by Slint.
- **Parent ID Passing:** The host window ID is passed by value (`u32`) through an atomic variable (`EMBED_TARGET`), preventing raw pointers from escaping to the GUI thread.
- **Viability Gate & Honest Fallback:** The plugin checks display reachability at `create()`. If X11 embedding is unavailable (e.g., pure Wayland without XWayland), `create()` rejects the embedded request cleanly (`CLAP_WINDOW_API_WAYLAND` with `is_floating = false` is rejected per CLAP specification). Conforming hosts may negotiate a floating window (`is_floating = true`), or fall back to their native generic parameter editor if floating is not supported or requested by the host (as observed in Fender Studio Pro 8.2).
- **Stability Caveat & Pinning Policy (`slint/unstable-winit-030`):** `winit` is not a direct dependency; it is re-exported through Slint's `unstable-winit-030` feature (`src/clap/gui/x11_embed.rs`). Because this feature is explicitly outside Slint's SemVer guarantees, upgrades to `slint` or `winit` may break `EventLoopBuilderExtX11` / `WindowAttributesExtX11` APIs on a minor release. Upgrades are therefore pinned via `Cargo.lock` and validated against both embedded X11 and floating Wayland build/smoke checks before bumping the constraint in `Cargo.toml`.

---

## 8. Error Catalog Summary (`NamErrorCode`)

NAM-Plug utilizes typed diagnostic codes (`NamErrorCode` in `neural_amp_modeler_rs::common::diagnostics`) for structured logging and UI error toasts:

| Range   | Category            | Representative Examples                                                                                                      |
|:------- |:------------------- |:---------------------------------------------------------------------------------------------------------------------------- |
| `E1xxx` | Model Loading & I/O | `E1100` FILE_NOT_FOUND, `E1200` NAM_JSON_PARSE_ERROR, `E1201` NAMB_CRC32_MISMATCH, `E1300` UNSUPPORTED_ARCHITECTURE          |
| `E2xxx` | Audio & Real-Time   | `E2001` PROCESSING_OVERLOAD, `E2130` HOST_LOG_QUIESCENCE_STALLED, `E2200` RESAMPLER_BUILD_FAILED, `E2300` RT_PRIORITY_DENIED |
| `E3xxx` | SPSC / Lock-Free GC | `E3100` PARAM_CHANNEL_FULL, `E3101` GC_OVERFLOW, `E3102` GC_CORRUPTED                                                        |
| `E4xxx` | Runtime & CLI       | `E4100` INVALID_GAIN_VALUE, `E4103` IR_LOAD_FAILED                                                                           |
| `E5xxx` | System Resources    | `E5000` OUT_OF_MEMORY                                                                                                        |

---

## 9. Test Infrastructure & Contract Validation

Validation is implemented across dedicated testing and certification layers:

### 9.1 Host Harness (`src/clap/host_harness.rs`)

Simulated DAW host environment within library unit tests:

- Implements the host-side CLAP extensions the plugin queries (`thread-check`, `log`, `latency`, `tail`, `params`, `preset-load`, and optionally `timer`).
- Provides helpers (`make_test_plugin_with_harness()`, `process_block_harness()`) to test activation cycles, parameter automation, and state migration.

### 9.2 Dynamic Artifact Validator (`tests/clap/artifact_validator.rs`)

Dynamic-links against the compiled `.so` binary using `PluginEntry::load(&artifact.path)` to assert ABI symbol compliance and verify release binary hashes.

### 9.3 SIMD Segregation & Hardware Baseline (x86-64-v3)

Adherence to the baseline `x86-64-v3` (AVX2/FMA/BMI2) architecture is contractual across every `x86_64` build target (`x86_64-unknown-linux-gnu` and `x86_64-pc-windows-msvc` via `[target.'cfg(target_arch = "x86_64")']` in [`.cargo/config.toml`](../.cargo/config.toml) and the core engine's `.cargo/config.toml`):

- Compiles with `-Ctarget-cpu=x86-64-v3` and without enabling the engine's opt-in `avx512` feature, ensuring zero EVEX instructions in `.text`.
- Hot-path kernels such as `sanitize_copy_peak_sum_sq` ([`output.rs`](../src/clap/processor/dsp/orchestrator/audio_loop/output.rs)) invoke `#[target_feature(enable = "avx2", enable = "fma")]` directly under `#[cfg(target_arch = "x86_64")]` without runtime CPUID branching; on `aarch64`, the equivalent kernel dispatches to the fused NEON/FMA implementation `sanitize_copy_peak_sum_sq_neon`.
- Verified across compile-time feature matrices in `utils/lints.sh`.

#### 9.3.1 Entry-Time CPU Feature Validation Gate

To protect legacy CPUs from crashing with `SIGILL` upon plugin load:

- `NamEntry::new()` calls `check_cpu_requirements()` during `clap_entry.init` before allocating plugin resources.
- Verifies `avx2`, `fma`, and `bmi2` via CPUID (`is_x86_feature_detected!`).
- If features are missing, logs an error to `stderr` and returns `false` cleanly, allowing the host to handle hardware incompatibility gracefully. Direct execution bypassing `clap_entry.init` (e.g., standalone/test harnesses or hosts ignoring `init() == false`) on CPUs without AVX2/FMA/BMI2 terminates with `SIGILL`.
- Dynamic initialization sections (`.init_array`) contain only baseline `x86-64-v1` instructions, ensuring execution reaches the validation gate safely.

### 9.4 Real-Time Heap Allocation Audit

Enforces zero heap allocation on the audio thread:

- Global memory interceptor (`CountingAllocator`) active under `--features "testing,heap-audit"`.
- Static AST scanner (`utils/verify_no_rt_alloc.sh`) asserting zero `Box`, `Vec`, or `format!` calls in `src/clap/processor/` and in the RT-reachable regions of `src/clap/extensions/cabinet.rs` and `src/clap/plugin/command_scheduler.rs`.
- Codegen verifier (`utils/verify_rt_codegen.sh`) disassembling the `.so` with `objdump` to verify zero `malloc`/`free`, zero `div`/`idiv` in hot loops, and zero `__tls_get_addr` calls.

### 9.5 Headless GUI Testing (Xvfb)

Floating window lifecycles and clipboard integration are validated under a virtual X11 display allocated by `xvfb-run -a` with Mesa software rendering (`llvmpipe`).

### 9.6 E2E CLAP vs. NAMCore Parity & CabSim IR Test

- **NAMCore Parity (`tests/clap/clap_parity_multi_sr.rs`):** Loads `.so`, loads models via CLAP state, and compares processed output against the reference C++ NAMCore oracle (`ESR < 1e-8`, `SNR > 80 dB`).
- **CabSim IR Test (`tests/clap/clap_cabsim_ir.rs`):** Dynamically loads release `.so` to verify that impulse responses transform audio output accurately.

### 9.7 Performance Certification Gate (`src/bin/nam_perf_guard.rs` + `nam_perf_guard/` modules)

`nam_perf_guard certify --clap <artifact>` measures statistical latency distributions (p50, p95, p99, ns/sample) of the shipped `.clap` across all 20 canonical scenarios in `scenarios.rs` (P1-P20: passthrough, WaveNet A1/A2 Slimmable, LSTM, stereo 32/64-sample blocks, 44.1/96 kHz hosts, 2×/4× oversampling, WAV/NAM cabinets at 64/128 samples, cabinet-bypass/automation/bypass/model-swap transitions, and linear 1→2 stereo amp/cab routes), validating real-time deadline margins (p99 < 85% of the block budget) and regressions against a paired reference series. Model-swap scenarios count a swap as applied only when the published model identity read back through `PluginState::save` matches the request, and report transition-window blocks separately from steady-state p99; unconfirmed, retried, or restart-pending swaps yield a non-PASS status. See [`docs/testing.md` §4.3](./testing.md#43-performance-certification-gate).

For relative local regression tracking outside artifact certification, `utils/perf-contract.sh` (`nam_perf_guard contract --check|--save`) checks 24 canonical Criterion `clap_bench` targets against versioned hardware-class contracts (`docs/perf-contract_{x86_zen3_laptop,x86_avx2_c8i,aarch64_linux_server}.json`). `effective_hardware_class_for` maps AVX-512 silicon built without the `avx512` feature to `x86_avx2_c8i`; `effective_limit_us` scales the 0.05 µs additive floor by `batch_factor`; dirty baselines (`git_dirty` / `engine_dirty`) are rejected as `NOT_VERIFIED`. See [`docs/testing.md` §6.1.1](./testing.md#611-versioned-performance-contracts-docsperf-contract_json).

#### 9.7.1 A/B Optimization Ceremony & Promotion Fallback Policy

`NAM-Plug` requires empirical proof via `utils/ab-opt-ceremony.sh` (`plug_ab_opt compare`) before promoting PGO or LLVM-BOLT in `utils/build-release.sh`. Hardware LBR is used when available; when it is unavailable or capture fails, the ceremony falls back to `llvm-bolt -instrument` with `merge-fdata` (recording `bolt_mode: "instrumented"`), and records gap `bolt_lbr_unsupported` only when `merge-fdata` is also absent (or `bolt_skipped` when `llvm-bolt` itself is missing). When PGO/BOLT does not beat the unoptimized release baseline by $\ge 1.0\%$ across all three canonical topologies (`wavenet_a1`, `wavenet_a2`, `lstm` — e.g., hand-tuned AVX2/FMA kernels already saturating execution ports with `verdict: "UNOPTIMIZED"`, `verdict_reason: "pgo_margin_not_met"`), `build-release.sh` automatically promotes the deterministic plain release artifact (`bolt_status: "not_proven"`, `bolt_proof: "fallback_plain"`, `pgo_status: "skipped_unproven"`), recording `"unproven_claims": ["pgo_win", "bolt_win"]` in `build-receipt.json` and `release-receipt.json`. See [`docs/testing.md` §5.4.2](./testing.md#542-ab-optimization-ceremony--llvm-bolt-promotion-policy).

---

## 10. Flatpak Packaging & CLAP Discovery Architecture

NAM-Plug supports distribution as a Flatpak audio plugin extension, enabling integration with containerized DAWs (Bitwig Studio, REAPER, Fender Studio Pro Flatpaks) without host filesystem sandbox holes (`--filesystem=host`):

### 10.1 Freedesktop LinuxAudio Extension Topology

Freedesktop Flatpak audio applications utilize a standardized extension point (`org.freedesktop.LinuxAudio.Plugins`):

```text
┌─────────────────────────────────────────────────────────────────────────────┐
│                           Flatpak DAW Container                             │
│                  (e.g., com.bitwig.BitwigStudio)                            │
├─────────────────────────────────────────────────────────────────────────────┤
│  Mount Point: /app/extensions/Plugins/                                      │
│    └── clap/                                                                │
│         └── nam_plug.clap ◄── Mounted dynamically from host runtime         │
├─────────────────────────────────────────────────────────────────────────────┤
│  AppStream Catalog: /app/extensions/Plugins/share/metainfo/                 │
│    └── org.freedesktop.LinuxAudio.Plugins.NAMPlug.metainfo.xml              │
└─────────────────────────────────────────────────────────────────────────────┘
                               ▲
                               │ (Flatpak runtime extension bind mount)
┌──────────────────────────────┴──────────────────────────────────────────────┐
│                    Host User Extension Storage (~/.local/share/flatpak)     │
│  runtime/org.freedesktop.LinuxAudio.Plugins.NAMPlug/x86_64/26.08/active/    │
│    └── files/clap/nam_plug.clap                                             │
└─────────────────────────────────────────────────────────────────────────────┘
```

- **Runtime Extension Ref:** `runtime/org.freedesktop.LinuxAudio.Plugins.NAMPlug/x86_64/26.08`
- **Base Extension:** `org.freedesktop.LinuxAudio.BaseExtension`
- **Container Mount Path:** `/app/extensions/Plugins/clap/nam_plug.clap`
- **Extension Priority:** `--extension-priority=100` during `flatpak build-finish`.

### 10.2 AppStream Addon Metadata

The metadata descriptor (`packaging/flatpak/org.freedesktop.LinuxAudio.Plugins.NAMPlug.metainfo.xml`) declares `<component type="addon">` and establishes discovery links with supported DAWs:

```xml
<component type="addon">
  <id>org.freedesktop.LinuxAudio.Plugins.NAMPlug</id>
  <extends>org.freedesktop.LinuxAudio.BaseExtension</extends>
  <extends>com.bitwig.BitwigStudio</extends>
  <extends>fm.reaper.Reaper</extends>
  <extends>com.fender.studioapp8</extends>
  <name>NAM Plug</name>
  <summary>Neural Amp Modeler CLAP audio plugin</summary>
</component>
```

### 10.3 Manifest Specification

The Flatpak manifest (`packaging/flatpak/org.freedesktop.LinuxAudio.Plugins.NAMPlug.yml`) targets the canonical `26.08` runtime branch (`utils/build-release.sh --package` builds both `26.08` and `25.08` compatibility bundles from the single compiled `nam_plug.clap`):

```yaml
id: org.freedesktop.LinuxAudio.Plugins.NAMPlug
branch: "26.08"
runtime: org.freedesktop.LinuxAudio.BaseExtension
runtime-version: stable
sdk: org.freedesktop.Sdk//26.08
build-extension: true

build-options:
  prefix: /app/extensions/Plugins/NAMPlug

modules:
  - name: nam-plug
    buildsystem: simple
    build-commands:
      - install -Dm755 nam_plug.clap ${FLATPAK_DEST}/clap/nam_plug.clap
      - install -Dm644 LICENSE.txt -t ${FLATPAK_DEST}/share/licenses/org.freedesktop.LinuxAudio.Plugins.NAMPlug/
      - install -Dm644 NOTICE -t ${FLATPAK_DEST}/share/licenses/org.freedesktop.LinuxAudio.Plugins.NAMPlug/
      - install -Dm644 org.freedesktop.LinuxAudio.Plugins.NAMPlug.metainfo.xml -t ${FLATPAK_DEST}/share/metainfo/
```

### 10.4 Integrated Release Pipeline (`build-release.sh`)

Flatpak bundle creation is integrated into Phase 6 (`packaging`) of `utils/build-release.sh` with zero-recompile **multi-stack** bundling across `26.08` and `25.08`:

1. **Initialize:** Runs `flatpak build-init --type=extension --extension-tag=<branch>` for each branch.
2. **Install:** Reuses the single optimized host binary `nam_plug.clap` into `files/clap/`, `LICENSE.txt` and `NOTICE` into `files/share/licenses/org.freedesktop.LinuxAudio.Plugins.NAMPlug/`, and AppStream XML into `files/share/metainfo/`.
3. **Finish:** Runs `flatpak build-finish --extension-priority=100`.
4. **Export OSTree:** Executes `flatpak build-export --update-appstream`.
5. **Create Bundles:** Generates the canonical bundle `target/dist/nam-plug-<VERSION>-<ARCH_TAG>.flatpak` (branch 26.08; `ARCH_TAG` is `linux-x86_64` or `linux-aarch64`) and the compatibility bundle `target/dist/nam-plug-<VERSION>-<ARCH_TAG>-25.08.flatpak` (recorded in receipts as `flatpak_compat_path` / `flatpak_compat_sha256`).
6. **Deploy:** Automatically installs both branches when `--certify --install` succeeds.

### 10.5 AppStream Catalog Dynamics & Bundle Semantics

1. **Local Bundles vs. Remote Repositories (Flathub):**
   - Standalone `.flatpak` bundles encapsulate only the commit objects for the plugin ref. They do not contain repository-wide AppStream catalog branches (`appstream/x86_64`).
   - Consequently, local bundle installations show generic icons and fallback names in graphical software centers (e.g., Warehouse).
   - In production (Flathub), `flatpak build-update-repo` indexes the metainfo XML into the centralized AppStream branch, displaying full titles, release notes, and icons.
2. **Semantic Versioning in `flatpak list`:**
   - The `Version` column in `flatpak list` is populated from the cached AppStream catalog. When installed from a standalone bundle without catalog indexing, this column remains blank while the `Branch` column displays `26.08` (or `25.08`).
3. **Sandbox Permissions:**
   - Plugin extensions are shared libraries mounted into host containers, not standalone sandboxed applications. They declare zero independent sandbox permissions (`--filesystem`, `--device`) and inherit the security boundary of the host DAW. Running `flatpak info --show-permissions` legitimately displays zero lines.

### 10.6 Developer Commands

```bash
# 1. Build canonical release plugin and Flatpak bundle, then audit and certify/install
./utils/build-release.sh --strict --package
./utils/tests-long.sh --strict --artifact
./utils/build-release.sh --strict --certify --install

# 2. Validate AppStream metadata
appstreamcli validate packaging/flatpak/org.freedesktop.LinuxAudio.Plugins.NAMPlug.metainfo.xml

# 3. Query installed extension metadata
flatpak info org.freedesktop.LinuxAudio.Plugins.NAMPlug

# 4. Verify mounting inside host Flatpak DAW (e.g., Bitwig Studio)
flatpak run --command=ls com.bitwig.BitwigStudio -la /app/extensions/Plugins/clap/

# 5. Remove installed extension
flatpak uninstall --user org.freedesktop.LinuxAudio.Plugins.NAMPlug
```

---

## 11. Support, Evidence & Provenance Matrix

The DAW host owns the routing policy; the engine remains host-agnostic. The
table below summarizes implemented behavior and the scope of available evidence.
A passing test covers its recorded configuration, not universal model parity.

### Reference comparison and limits

New instances start with the gate disabled. The center panel exposes a dedicated `Gate Active` ON/OFF enable (keyboard reachable, independent from the attenuation LED) that maps to the CLAP parameter; hosts that do not display the custom GUI can still enable it from their generic parameter controls or automation. The gate indicator reports attenuation, not the enable state.

The comparison targets NeuralAmpModelerPlugin `v0.8.2` (commit `698c4e2f8ebb20da65229d3ebdcbd54efb4e6561`) and Core `v0.6.2` (commit `c52bc01c510fefeb466b674a6f4441719f690177`); the plugin's Core gitlink matches that release. Earlier plugin releases `v0.8.1` (`635c4ad3a88d4542fcecdc7b82707f68af49b126`, Core `91d7a1391d01f7081c055560393658828ba825ce`) and `v0.8.0` (`ae6da2af21158f1fb5b10185c504811257a5fe36`, Core `d3189ed482ded880c128bf312941266c4fa5ceec`) preceded this pin. Both the reference plugin and NAM-Plug provide WAV and NAM cabinet loading and mono-to-stereo model routing; the table below documents this host's narrower external channel contract. For a mono-input model, the reference DAW plugin averages its input channels before inference, whereas NAM-Plug's stereo configuration offers independent dual-mono processing: asymmetric stereo signals therefore need not produce equivalent output. The reference plugin includes a tone stack, while this plugin intentionally omits it. The v0.8.2 reference enables its gate by default at −80 dB; a new NAM-Plug instance disables the gate and uses −70 dB. The Musical detector is pre-calibration, unlike the reference detector, which runs after input gain and calibration. Default IR leveling, DC blocking and other optional stages can also differ; compare matched configurations rather than assuming identical output. The CLAP artifact's NAMCore comparisons exercise selected engine and host paths, not the complete C++ plugin, its state format or its UI. Historical engine results against Core `v0.6.0` do not certify the current `v0.6.2` pin. The upstream author describes these model building blocks in [Gateway v1.1](https://www.neuralampmodeler.com/post/gateway-v1-1-is-released).

| Area                                                           | Behavior                                                                                                                                                                        | Evidence                                                                                                                             | Limits / GAP                                                                                                                  |
|:-------------------------------------------------------------- |:------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |:------------------------------------------------------------------------------------------------------------------------------------ |:----------------------------------------------------------------------------------------------------------------------------- |
| Amp `1→1`                                                      | Independent L/R dual-mono, mono preserved                                                                                                                                       | `tests/clap/clap_parity_multi_sr.rs`, `tests/cabinet_slot_and_bypass_test.rs`, C++/`f64` oracle suites                               | Near-bit-exact only on covered fixtures; non-zero ESR.                                                                        |
| Amp `1→2`                                                      | Stereo host inputs averaged `0.5*(L+R)` before inference; stereo L/R output                                                                                                     | `tests/cabinet_slot_and_bypass_test.rs::t08_4_1to2_amp_and_1to2_cab_daw_matrix_and_zero_alloc_audit`; `benches/multichannel_clap.rs` | Formal artifact certification requires operator performance and RT gates.                                                     |
| Amp `2→1`, `2→2`, `>=2`-in, `>2`-out, inconsistent `Container` | Fail-closed off-RT `InvalidModelTopology` (`E1305`), previous model/state preserved                                                                                             | `tests/cabinet_slot_and_bypass_test.rs` fail-closed guards; state-transaction tests                                                  | Arbitrary MIMO is not a host contract.                                                                                        |
| Cabinet WAV IR                                                 | UPOLS convolution, independent latency-aligned bypass                                                                                                                           | `tests/cabinet_slot_and_bypass_test.rs`, `tests/ir_level_policy_test.rs`                                                             | —                                                                                                                             |
| Neural cabinet `1→1` / `1→2`                                   | Unity gain, isolated from amp calibration/`IrLevelPolicy`; `1→2` fed by stereo amp averages `0.5*(L+R)`                                                                         | `tests/cabinet_slot_and_bypass_test.rs`; C++/`f64` oracle parity                                                                     | —                                                                                                                             |
| WaveNet post-stack `config.head` cabinet                       | Accepted when well-formed (`1→1`); unbuildable head weight streams fail closed                                                                                                  | `t08_2_fail_closed_guards_preserve_active_cab_and_leave_amp_unaffected` (valid head accepted + broken-weight rejection)              | Earlier fixture was malformed and masked this behavior; corrected.                                                            |
| `Sequential 1→2→1` interior                                    | Accepted as external `1→1`; fail-closed for broken links/containers                                                                                                             | `tests/cabinet_slot_and_bypass_test.rs`                                                                                              | —                                                                                                                             |
| Host bypass / gate / PDC                                       | 64-sample crossfade, constant latency, mono downmix on mono buses                                                                                                               | `tests/processor_bypass_test.rs`, `tests/cabinet_slot_and_bypass_test.rs`, `heap-audit`                                              | —                                                                                                                             |
| RT safety                                                      | Zero allocation/deallocation/locks/panic in callback                                                                                                                            | `heap-audit` phase; static RT allocation lints                                                                                       | Planar `1→2` deadline/jitter under contention remains a GAP.                                                                  |
| Engine provenance                                              | `variables.env` declares the intended `ENGINE_COMMIT`; `Cargo.toml` resolves `NeuralAmpModeler-rs 5.0.0` from crates.io (`fuzz/Cargo.toml` patches `../../NeuralAmpModeler-rs`) | Compare `variables.env`, `Cargo.lock`, the sibling checkout (when used by fuzz/oracle), and the build receipt for each run           | A matching checkout alone does not bind the engine source to the resulting binary; previously recorded receipts may be stale. |
| Platform                                                       | Ubuntu Linux x86-64-v3 (AVX2/FMA) reference                                                                                                                                     | Linux x86-64 and ARM64 CI; local gates                                                                                               | CI success is not isolated-host RT certification. Other platforms require evidence for each claimed configuration.            |

---

## 12. References

- [`NeuralAmpModeler-rs`](https://github.com/fabiohl/NeuralAmpModeler-rs) — Neural Amp Modeler DSP engine library.
- [CLAP (CLever Audio Plug-in) Specification](https://cleveraudio.org/) — Official CLAP plugin specification.
- [Clack Framework](https://github.com/prokopyl/clack) — Safe Rust bindings for CLAP plugins and hosts.
- [NeuralAmpModelerCore](https://github.com/sdatkinson/NeuralAmpModelerCore) — Reference C++ implementation of NAM.
