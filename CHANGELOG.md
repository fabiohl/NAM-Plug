<!--
SPDX-License-Identifier: GPL-3.0-or-later
Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
-->

# Changelog

All notable changes to the **NAM-Plug** project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Control begins formally with version 1.0.0.

---

## [1.3.0] - 2026-12-30

### Added [1.3.0]

- **Gate Profile parameter (`PARAM_GATE_PROFILE`, id `18`) & `StateEnvelope` v4:** Exposed the 19th CLAP parameter selecting the `-80 dB` gate profile while preserving the user's base `gate_thresh_db` and `gate_active` values, persisted in `StateEnvelope` v4.
- **Multi-architecture `clap_bench` performance contracts:** Added `docs/perf-contract_x86_avx2_c8i.json` and `docs/perf-contract_aarch64_linux_server.json`, and updated `docs/perf-contract_x86_zen3_laptop.json` from clean commit `e001418` (`rustc 1.101.0`, `[profile.bench]`, 24 targets, `batch_factor`-scaled envelope).
- **Cross-revision A/B comparator (`nam_perf_guard compare`):** Added comparison-only A/B reporting across two certified `.clap` artifacts, binding `build-receipt.json` provenance and requiring explicit `--allow-diff` declarations without waiving cleanliness, hash, host, scenario, or observed-compiler invariants.
- **Model swap lifecycle tracking (`P18` in `nam_perf_guard`):** Verified swaps strictly via `PluginState::save` model-hash readback, untimed post-swap audio probes, and separate transition-window accounting (`transition_blocks`, `steady_p99_ns`, `swap_status`).
- **Reference parity harness & `f64` stage transcriptions:** Added `docs/reference-parity.md`, `src/testing/reference_parity.rs`, `tests/reference_parity_harness_test.rs` (`self_reference_control` plus P01–P05 operator render contract with `sweep`/`burst_v2`), and `tests/reference_stages_f64_test.rs`.
- **Unified dynamic safety audit (`utils/dynamic-audit.sh`):** Replaced `utils/miri-audit.sh` with a single Class D workflow covering `miri`, `asan`, `tsan`, and `cargo-fuzz`, adding `utils/asan-suppressions.txt`, `utils/tsan-suppressions.txt`, and curated seeds under `fuzz/seeds/`.
- **Typed `clap-validator` report validation:** Added `src/receipt/clap_validator.rs` (invoked by `plug_long_receipt validate-clap-validator` in `utils/tests-long.sh`) for fail-closed JSON parsing against `CLAP_VALIDATOR_SKIP_ALLOWLIST`.
- **Audited build provenance (`build-env-audit` & `capture-compile`):** Expanded `BuildProvenance` and wrapped workspace `rustc` invocations in `utils/build-release.sh` to reject unprovable wrappers/overrides and record exact compiler flags, toolchain versions, and pre-BOLT hashes.
- **Host track-info and parameter-indication visuals in Slint GUI:** `track_accent_color` renders a subtle 2 px header accent strip, and `param_indication` displays mapping/automation/override rings and corner dots on the `INPUT`, `OUTPUT`, and `GATE` knobs.
- **Fused NEON/FMA output kernel (`aarch64`):** Added `sanitize_copy_peak_sum_sq_neon` in `audio_loop/output.rs` with branchless finiteness masking and parity coverage against the scalar reference.
- **Long QA on Linux aarch64:** `long.yml` runs the hosted long suite on `ubuntu-26.04-arm` in parallel with x86-64-v3, using the identical phase list. The aarch64 leg compiles the pinned `clap-validator` revision from source because upstream publishes no Linux aarch64 asset.
- **`CLAP_EXT_CONFIGURABLE_AUDIO_PORTS` (`clap.configurable-audio-ports/1`):** Implemented `PluginConfigurableAudioPortsImpl` (`can_apply_configuration` / `apply_configuration`) alongside `audio-ports-config` for atomic, symmetric Mono (`1 ch`) or Stereo (`2 ch`) negotiation on port 0 while deactivated. Removed `layout-configurable-audio-ports` from `CLAP_VALIDATOR_SKIP_ALLOWLIST` (reducing `clap-validator 0.4.1` expected skips from 6 to 5).
- **Signal conditioning parameters & state v3:** Exposed `IR Level Policy`, `DC Blocker`, `Gate Active` and `Output Limit` and upgraded `StateEnvelope` to v3 with explicit `dc_blocker`, `gate_active` and `output_limit`. New instances default to `LoudnessNormalized`, DC blocker on (5 Hz), musical gate, `-70 dB` threshold, gate inactive and output limit `Off`; v0–v2 sessions keep their historical sound (peak normalization, silence gate, no DC blocker, no limiting), with out-of-range legacy trims soft-clamped.
- **Three thematic remote-control pages:** *Gain & Gate*, *Calibration & Cabinet* and *Quality & Protection*, eight controls per page for hosts without the GUI.
- **Transparent calibration readout and 0.1 dBu workflow:** GUI shows `Model: … dBu | ADC: … dBu → Δ … dB` (amber when metadata is absent) and offers `12.0/12.2/13.5/18.0` quick presets with 0.1 dB steppers.
- **Post-IR DC blocker and zero-latency output limiter:** Engine `DcBlocker` (5 Hz, `f64`) and `OutputLimiter` (`Off`/`Clamp`/`SoftClip`) wired into the audio loop. IR level policy now uses the engine implementation, including loudness and RMS modes.
- **Unified gain ranges:** Input `[-24, +24] dB`, Output `[-48, +24] dB`, with matching CLAP, GUI and state sanitizers.

### Changed [1.3.0]

- **Performance contract hardening (`nam_perf_guard_contract.rs`):** Scaled the `0.05 µs` additive floor by `batch_factor`, mapped AVX-512 silicon built without the `avx512` feature to `x86_avx2_c8i`, rejected dirty baselines (`baseline_git_dirty`, `baseline_engine_dirty`), and added `src/bin/nam_perf_guard_contract_test.rs`.
- **Bounded automation and restored gain:** effective input and output gain (base plus host modulation) are clamped to their announced ranges before conversion; restored states are clamped on every version, so an out-of-range saved gain no longer reaches the smoother; host values beyond the `f32` range saturate instead of becoming the default. A state whose version is newer than the supported version is rejected without changing the current instance. Event floods above 4096 discard the excess of that block in every build profile, with the saturation flag raised, instead of asserting in debug builds.
- **Audio-port configuration gated by activation state:** `clap_plugin_audio_ports_config` selection and `clap.configurable-audio-ports` negotiation are rejected from `activate()` until `deactivate()` (CLAP contract), instead of only while processing.
- **Hot-path codegen gates for sub-block kernels:** the steady-state bypass leg and the crossfade mixing run in dedicated helpers, cutting `process_sub_block` spills from 383 to 276 and instructions from 4513 to 2666 (`verify_rt_codegen`). `spills_lt` gates pin both sub-block targets.
- **Module decomposition for maintainability (no behavior change):** split large QA, receipt, and processor modules into focused submodules: `nam_perf_guard` (`cli/host/measure/probe/reference/scenarios/time/types`), `plug_long_receipt` (`build/common/phase/release_commands` and `compile_provenance/{mod,wrapper,toml_config,env_audit,capture}`), `receipt::ab_opt` (`ceremony/decision/metrics`), `state_blocks` (`cold/slimmable/state/telemetry`), `state_transaction::validate` (`cabinet/hashing/model`), GUI worker (`jobs/lifecycle/thread`), model loader (`rebuild/types`), parameter descriptors (`params/descriptors.rs`), and command-scheduler coalescing (`command_scheduler/coalesce.rs`).
- **Idle housekeeping overhead reduced:** `update_alert_bits()` skips `Instant::now()` and redundant atomic writes when no alert flags are set, reading `status_bits` once per tick; timer ticks call `emit_pending_logs_after_housekeeping()` to avoid a duplicate `update_alert_bits()` pass while `Drop` continues calling `emit_pending_logs()`.
- **Vectorized metering and downmix (`x86_64` AVX2/FMA, `aarch64` NEON):** input peak/sum-of-squares and the mono downmix sanitize pass process 8 (AVX2) or 4 (NEON) samples per iteration with scalar tails, bit-exact on stored samples.
- **Cheaper RMS EWMA coefficient:** the meter's `1 - exp(-x)` uses a degree-4 polynomial for `x <= 0.07` (truncation error below `1.4e-8`), with the exact `exp` as fallback.
- **FTZ/DAZ guard skips redundant control-register writes:** `FtzDazGuard` neither writes on entry nor restores on drop when the host already asserts the bits.
- **Migrated to `NeuralAmpModeler-rs` 5.0 API:** `NamResampler::new` / `new_linear` replace the removed `new_simple*` constructors; `CabSimLoadedIr` replaces `CabSimIr` (in-memory IR loading no longer stages a temporary WAV file); `CabSimPair` is built through `CabSimPair::new` / `from_samples`; `DspPipelineContext` carries `channel_mode` (`DualMono`); `InstructionSet::Avx512VnniBf16` badge removed; cabinet and model loads use `ModelLoader`.
- **`dual-mono` Cargo feature removed:** stereo processing is always compiled and selected at runtime through the Stereo port configuration; default behaviour is unchanged. Unused `anyhow` dependency removed.
- **Polyphase (SRI) oversampling bank adoption documented:** `docs/architecture.md` §6.7.1 describes the off-RT bank construction, the Zero-Touch `Off` path, coupled `(1,2)` support alongside `(1,1)` and True Dual-Mono (with `(2,1)`/`(2,2)` fallback to `Off`), the intelligent linear bypass, the host-rate latency conversion (`convert_os_latency_to_host`) folded into `initial_latency` and published through `clap_plugin_latency`, and the RT ownership model where an attached bank owns its channel's model.
- **`x4` phase-plane transposition is now a full 4x4 SIMD transpose:** the engine's `deinterleave_x4` / `reinterleave_x4` kernels consume 16 interleaved samples per iteration and write each phase plane with contiguous 128-bit stores instead of the previous broadcast-plus-scalar-store scheme. The transposition is a pure permutation, so the audio output is bit-identical to the scalar reference for every block length. Measured on an isolated core of the reference host: deinterleave −34.0%, reinterleave −20.6%. The `Off` path and the legacy rate-shifting path are untouched, so the shipped `perf-contract_x86_zen3_laptop.json` baselines are unaffected.
- **DSP-first GUI ordering:** Input/Calibration → Gate → Amp → Cab/IR → Output/VU, card-based layout.
- **Version badge derives from `CARGO_PKG_VERSION`** instead of a hard-coded string.
- **Removed deprecated `GainLUT` usage** in favor of `db_to_linear_fast`.

### Fixed [1.3.0]

- **Activation precision is scoped per DSP entry point:** the thread-local activation slot is installed for each `activate` prewarm, `start_processing` setup, `reset` and `process()` block and restored on exit, so instances with different precisions alternating on one thread no longer use each other's mode.
- **Host FP state is no longer left modified by `start_processing`:** the one-shot DAZ/FTZ setup and the activation prewarm run under a restoring guard (`MXCSR` on `x86_64`, `FPCR.FZ` on `aarch64`) instead of persistently writing the thread's FP control register.
- **Failed window show rolls back only its own generation:** when `show()` returns an error or panics, the generation is unregistered and the open request fails, while sibling windows stay open and registered.
- **Host sample rates above 384 kHz pass audio through dry:** the engine no longer processes a stream at a rate it was not built for; the activation succeeds and logs a diagnostic instead.
- **Audio-port config info for unknown IDs:** `clap_plugin_audio_ports_config_info` reports nothing for unknown configuration IDs instead of describing a mono port.
- **Removed improper `HostGui::closed(..., true)` calls in `set_parent()` and `destroy()`:** Per the CLAP spec, `HostGui::closed()` is now called only with `was_destroyed = false` on asynchronous user-initiated window close events (`worker.rs`), avoiding redundant destruction callbacks during host-driven `destroy()` or failing `set_parent()` paths.
- **RT panic payload no longer frees on the audio thread:** the terminal panic payload is forgotten rather than dropped in `panic_to_error`, avoiding `free()` on a `SCHED_FIFO` thread (one-shot, once per poisoned processor).
- **GUI X11 suite fails closed:** `tests-long.sh` runs every `gui_x11_*` test with `--nocapture` under `env -u WAYLAND_DISPLAY xvfb-run -a -e "$LOG_DIR/long-gui-xvfb.log"`, includes `gui_x11_two_instances_open_and_close_independently`, and reports `TEST_RESULT[...]=GAP:` lines as gaps and failures instead of silent passes. `create_host_parent_window()` returns `Result<..., String>` and logs connection errors plus display environment variables before reporting `GAP:no_dedicated_x11`. The rt-heap case count uses the executed subcase count.
- **Miri runs with strict provenance:** the `miri` phase of `utils/dynamic-audit.sh` adds `-Zmiri-strict-provenance` to `MIRIFLAGS`.
- **Release build on aarch64:** `utils/build-release.sh` no longer applies `-Ctarget-cpu=x86-64-v3` on non-x86_64 hosts. The `.cargo/config.toml` scope (`cfg(target_arch = "x86_64")`) was lost by the rustflags extraction, and on aarch64 an explicit `target-cpu` discards the default target features and crashes `rustc` (SIGSEGV in LLVM scheduling-model lookup) under PGO instrumentation.
- **PGO on aarch64:** `utils/build-release.sh` resolves `llvm-profdata` from the host triple instead of the hardcoded `x86_64-unknown-linux-gnu` sysroot.
- **Audio-thread panics defer crash-report I/O to the main thread:** the processor marks its audio thread for the engine panic hook and the watchdog housekeeping persists the deferred report, so a contained panic no longer writes files inside the audio callback.
- **Cabinet post-stack `head` coverage corrected:** integration tests now use a well-formed `1→1` WaveNet head fixture (accepted, finite audio) and separately assert fail-closed rejection of an unbuildable head weight stream, replacing a malformed fixture that made the old rejection assertion pass for the wrong reason. Documentation no longer claims that all post-stack head models are rejected.
- **Portuguese tooltip translated:** `Reduza oversampling ou habilite computação adaptativa` → `Reduce oversampling or enable adaptive compute`.
- **GC & retired-box saturation backpressure:** Updated `RetiredBoxOverflow::store_ptr` to claim free slots via `compare_exchange` without overwriting undrained pointers (`try_push` + `discarded_total` telemetry), and added off-RT GC/retired-box headroom checks in `CommandProducer` (`PushError::GcSaturated`) and slimmable rebuild dispatch so swaps are rejected and retained off-RT before saturating RT retirement queues.

## [1.2.0] - 2026-11-24

### Added [1.2.0]

- **CLAP Preset Discovery & Loading via `Location::Plugin`:**
  - Extended `NamPresetDiscoveryFactory`, `PluginPresetLoadImpl`, `PresetLocationOrigin`, and main-thread notifications (`housekeeping.rs`) to support `CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN` with per-file `load_key` metadata alongside `CLAP_PRESET_DISCOVERY_LOCATION_FILE`.
  - Added deterministic host indexer routing in `create_provider()` (`use_plugin_location`), declaring `Location::Plugin` for PreSonus/Fender indexers and `Location::File` for Bitwig Studio and other standard indexers while supporting both location kinds in `get_metadata()` and `load_from_location()`.
  - Verified empirical preset browsing, model loading, dynamic detection of newly added `.nam` files in `~/.nam/models`, and model-bearing `.song`/`.clappreset` state persistence in Fender Studio Pro 8.2 under Linux Wayland.
- **Exclusive Cabinet Slot, Independent Bypass (`PARAM_CAB_BYPASS`), & IR Level Policy:**
  - Expanded the single exclusive Cabinet slot (`src/clap/extensions/cabinet.rs`) to accept either `.wav` impulse responses (UPOLS FFT convolution) or 1-in/1-out neural cabinet models (`.nam`/`.namb`, dual-mono at strict unity gain with WaveNet post-stack `head` rejection scoped to the cabinet slot), plus off-RT neural cabinet rebuilds with dirty-flag and generation tracking (`events.rs`, `state.rs`).
  - Added independent `Cabinet Bypass` (`PARAM_CAB_BYPASS`, ID 13) with latency-aligned `DryDelayLine`, 64-sample cosine crossfade, lazy state reset on re-engagement, and steady-state DSP skip while preserving constant host PDC.
  - Added explicit selectable IR Level Policy (`IrLevelPolicy`: `PeakNormalized` / `Peak` `"peak-normalized"` default, `Preserved` `"preserved"`, `LegacyNamPlugin` `"legacy-nam-plugin"`) with backwards-compatible state persistence.
- **Input Calibration & Output Normalization Modes:**
  - Added `Calibrate Input` (`PARAM_CALIBRATE_INPUT`, ID 9), `Input Cal Level` (`PARAM_INPUT_CALIBRATION_LEVEL`, ID 10, `[-60.0, +60.0]` dBu), and `Output Mode` (`PARAM_OUTPUT_MODE`, ID 11: `Raw`, `Normalized`, `Calibrated`) backed by `StateEnvelope` v2 migration.
- **Musical Noise Gate Mode & Dual IN/OUT Metering:**
  - Added selectable `Gate Mode` (`PARAM_GATE_MODE`, ID 12: `Silence` legacy Schmitt gate vs. `Musical` C++-compatible downward expander re-exported from `NeuralAmpModeler-rs`).
  - Implemented lock-free dual IN (post-trim/pre-model) and OUT (post-gain) peak + EWMA RMS VU metering (`tau = 300 ms`) with dual clip latching in the Slint GUI.
- **Lock-Free Retired-Box Overflow & Miri Audit Gate:**
  - Added `RetiredBoxOverflow` (`src/clap/plugin/retired_box.rs`) for zero-allocation off-RT disposal of consumed boxed command envelopes alongside the existing SPSC GC cascade.
  - Added optional Class D `utils/miri-audit.sh` UB/aliasing audit gate covering `retired_box`, `GuiHostBridge`, and `quiescence`.

### Changed [1.2.0]

- **DSP Engine & Toolchain Upgrades:**
  - Upgraded `NeuralAmpModeler-rs` to **`v4.0.0`** (with pinned provenance `ENGINE_TAG="v4.0.0"` and `ENGINE_COMMIT="7de6fe17ea7238d8905d7c918214fcbf77cc3328"` in `variables.env`), updated Slint GUI to **`1.19`**, and aligned MSRV to Rust **`1.99.0`**.
- **Gate Threshold & 14-Parameter Contract Alignment:**
  - Harmonized `Gate Threshold` (`PARAM_GATE_THRESH`) range and sanitizer to `[-90.0, 0.0]` dB (default `-90.0` dB).
  - Expanded CLAP exposed parameter set from 9 to 14 parameters (`PARAM_COUNT = 14`), applying `ParamInfoFlags::IS_ENUM` across stepped enum parameters and `ParamRescanFlags::VALUES | ParamRescanFlags::TEXT` on model changes.
- **Dual-Stack Flatpak Architecture (`26.08` & `25.08`) & Certified Compatibility Artifacts:**
  - Upgraded `packaging/flatpak/org.freedesktop.LinuxAudio.Plugins.NAMPlug.yml` and `utils/build-release.sh` with zero-recompile multi-stack bundling targeting both `26.08` (canonical) and `25.08` (compatibility) runtimes for universal Flatpak DAW discovery.
  - Tracked compatibility Flatpak bundles (`flatpak_compat_path` / `flatpak_compat_sha256`) in `BuildArtifacts` / `ReleaseArtifacts` and enforced fail-closed installation under `--certify --install`.
- **Codebase & Build-Profile Modularization:**
  - Scoped `clap_entry` symbol retention to the `cdylib` target (`build.rs`) and introduced `[profile.release-nolto]` in `Cargo.toml` for non-LTO release test linking in `utils/tests-long.sh`.
  - Decomposed `slint_view_model.rs` into `src/clap/gui/slint_view_model/{mod,callbacks,formatting,telemetry}.rs` and extracted `src/bin/plug_long_receipt_test.rs` and `src/clap/gui/worker_test.rs`.
- **CI & QA Infrastructure Hardening:**
  - Extracted shared composite GitHub Actions (`load-env`, `engine-checkout`, `qa-summary`, `record-provenance`) and provisioned preset discovery fixtures in CI workflows.
  - Added typed `build-status` parsing with multiline gap reconciliation (`plug_long_receipt`), expanded `utils/rt_alloc_scan.awk` RT-API guards, added bidirectional cross-target clippy checks (`x86_64` ↔ `aarch64`) in `utils/lints.sh`, and added `kernel.perf_event_paranoid` restoration in `utils/tests-long.sh`.

### Fixed [1.2.0]

- **Model Load Error Reporting:** Preserved specific `NamErrorCode` diagnostics when asynchronous model loading fails instead of collapsing error categories.
- **Telemetry & PMU Robustness:** Discarded anomalous block elapsed times exceeding 1 second in RT telemetry, captured warm-up state in DSP overload telemetry tests, and updated `median_pmu` to handle both PMU and PMC counter schemas.
- **Documentation, Packaging & Templates Synchronization:** Updated `README.md`, `docs/`, `packaging/flatpak/`, and `.github/` templates to match the 14-parameter surface, exclusive Cabinet slot, `Location::Plugin` preset discovery, `NeuralAmpModeler-rs 4.0.0`, and current QA/release workflows.

## [1.1.0] - 2026-11-10

### Added [1.1.0]

- **Release Receipts & Certified Artifact Identity Chain:** Rust-based long-phase receipts (`plug_long_receipt`), golden quick-receipt validation, and fail-closed contract tests enforcing cryptographic hash parity across the distribution artifact chain.
- **Adaptive Worker Polling & Alert Standardization:** Integrated adaptive polling and standardized host log alert transitions in main-thread housekeeping.
- **Proportional Reset Stabilization:** Proportional zero-budget stabilization policy for model resets, preserving real-time execution deadlines and numerical parity.
- **CI Provenance Tracking:** Independent lint and quick workflows with deterministic engine provenance logging (`Cargo.lock` and `variables.env`) and always-uploaded gate evidence.

### Changed [1.1.0]

- **Processor Lifecycle Decomposition (`src/clap/processor/`):**
  - Decomposed monolithic processor lifecycle into dedicated submodules (`activate.rs` for off-RT buffer pre-allocation and DSP component assembly; `deactivated.rs` for `DeactivatedDspState` resource preservation and zero-allocation re-activation; `ftz.rs` for RAII-scoped `FtzDazGuard` MXCSR management).
  - Fully isolated off-RT allocation and lifecycle stages from the per-block audio processing callback in `mod.rs`.
- **Asynchronous Model Loader Integration:** Integrated asynchronous background model loading (`nam-model-loader`) and offloaded heavy WaveNet slimmable slice and oversampler rebuilds from the audio thread.
- **Host Compatibility & Windowing Documentation:**
  - Updated documentation across `README.md`, `docs/architecture.md`, and `docs/functional-tests.md` reflecting empirical Linux host compatibility.
  - Documented native X11 XEmbed integration (verified in Bitwig Studio and REAPER) and generic host controls behavior under native Wayland hosts requesting unsupported embedded configurations (such as Fender Studio Pro 8.2).
  - Classified Wayland floating window support as experimental due to absence of verified test hosts negotiating floating windows under Wayland.
  - Added dedicated operational guidance on running without a graphical interface (parameter access, state persistence via `~/.nam/models`, and Flatpak sandbox boundaries).
- **Cleaned Main Thread APIs:** Streamlined model data builders, removed obsolete experimental asynchronous state-restore flags, and updated lint and quick disciplines with typed status carriers (`_status.tsv`).

### Fixed [1.1.0]

- **Performance Certification Harness (`nam_perf_guard` & `tests-long.sh`):**
  - `utils/tests-long.sh` automatically bootstraps the paired baseline series (`target/logs/perf-reference.json`) for the current `nam_plug.clap` SHA-256 when absent or stale, resolving certification bottlenecks on clean release builds.
  - `nam_perf_guard` applies in-process real-time hardening (`mlockall`, 64 KiB stack prefaulting, and `SCHED_FIFO` priority 80 promotion), pre-allocates and prefaults latency buffers before timing, checks kernel `effective_affinity_list` (with fallback to `smp_affinity_list`) when detecting shared IRQs on `isolcpus=managed_irq` hosts, and records `cpufreq/boost` as diagnostic provenance.
  - Pre-allocated and prefaulted timing vectors in `processor_command_budget_test` and `processor_drain_latency_test` to eliminate page-fault jitter during `rt-heap` micro-latency certification.
- **Long Audit & Ceremony Script Hardening:**
  - `utils/tests-long.sh` conforms to the Class B decoupled audit contract (`set -o pipefail`), derives `tests=` counts automatically for `catch-all`, and executes `catch-all`, `artifact`, and `perf` consecutively before `gui` (`--features testing,gui-x11`) to eliminate redundant ~3 min release recompilations.
  - `utils/ab-opt-ceremony.sh` sources `variables.env` before emitting provenance and ceremony receipts, ensuring `engine_commit` records the pinned engine SHA.
- **Activation Sample Rate Clamping:** Host sample rate in `activate()` is bounded to `[4_000, 384_000]` Hz so ultra-high-frequency test harnesses (such as `clap-validator` at 768 kHz) activate cleanly without panic.
- **Dual-Mono Teardown Accounting:** GC stress verification accounts for all 98 in-flight items of the dual-mono layout (32 SPSC + 16 parking lot + 50 overflow) drained off the audio thread.
- **State Transaction Quantum:** Passed buffer size through state transactions and aligned CabSim tests with the engine's constant partition-sized priming latency.
- **Release Packaging Integrity:** Included `LICENSE.txt` and engine `NOTICE` in tarball and Flatpak distributions, installed verified artifacts directly to `~/.clap`, and ensured Flatpak installation errors are caught fail-closed.

---

## [1.0.0] - 2026-10-22

### Added [1.0.0]

#### CLAP 1.2+ Audio Plugin Integration

- **Native CLAP Specification**: Full implementation of the CLAP (CLever Audio Plug-in) standard built on the `clack` framework (`clack-plugin`, `clack-extensions`), eliminating bridging overhead and running natively inside Linux DAWs.
- **CLAP Extensions Compliance**: Supported host extensions include `audio-ports`, `audio-ports-activation`, `params`, `state`, `state-context`, `latency`, `gui`, `track-info`, `remote-controls`, `param-indication`, `preset-discovery`, `render`, `tail`, `timer`, and `log`.
- **Sample-Accurate Parameter Automation**: Continuous parameter automation with sub-block slicing and smoothing (`ParamSmoother`), maintaining sample-accurate response for gain staging, noise gate, and model parameters.
- **Dynamic Plugin Delay Compensation (PDC)**: Cold-path cached effective latency reporting via `clap_plugin_latency`, notifying the host (`HostLatency::changed()`) immediately upon oversampling factor or CabSim changes without per-block audio thread overhead.
- **Bit-Transparent Bypass**: Latency-compensated bypass mode featuring a 64-sample click-free linear crossfader with phase compensation.
- **State Persistence & Asset Identity**: Full project state save/load serialization with mandatory cryptographic SHA-256 asset hashing (`model_hash`, `ir_hash`), ensuring reliable cross-machine project restoration and preset portability.

#### Core Neural DSP Engine (`NeuralAmpModeler-rs`) [1.0.0]

- **Extensive Topology Support**: Native execution of WaveNet (A1 and A2 standard and slimmable profiles), LSTM (1-layer and 2-layer configurations, multi-I/O), ConvNet, Linear FIR/FFT, and Sequential compositions.
- **Dual-Oracle Parity Validation**: Formally certified against canonical C++ NAMCore ($f32$) and double-precision ($f64$) oracles across 52 model baselines (WaveNet Standard ESR $< 2.31 \times 10^{-14}$, SNR $> 136.4\text{ dB}$; ConvNet ESR $< 9.33 \times 10^{-16}$, SNR $> 150.3\text{ dB}$).
- **x86-64-v3 SIMD Acceleration**: Mandatory AVX2/FMA/BMI2 baseline vectorization using hand-crafted SIMD kernels, tap-major memory layouts, and static `dispatch_simd!` monomorphization (zero vtables, zero function pointers).
- **Const-Generic Optimization**: 24 model variants (16 static compile-time monomorphized channel profiles for canonical geometries $CH=16, 12, 8, 4, 3$ + dynamic zero-allocation fallbacks).
- **Native Minimum-Phase Polyphase Sinc Resampler**: Built-in 256 phases × 64 taps Kaiser sinc resampler (Kaiser $\beta=12$, $>105\text{ dB}$ stopband attenuation, zero pre-ringing, $0.7\text{–}1.3\text{ µs}$) adapting 48 kHz models to 44.1 kHz, 96 kHz, and 192 kHz host sample rates.
- **Cabinet IR Convolution (UPOLS)**: Uniform-Partitioned Overlap-Save FFT convolution engine processing speaker cabinet impulse responses (`.wav`) in $1.3\text{ µs}$ for 512-sample IRs.
- **Half-Band Anti-Aliasing Oversampling**: Multi-stage polyphase FIR oversampling (`Off`, `2x`, `4x`, $>100\text{ dB}$ stopband attenuation) centered around the neural inference stage.
- **Activation Math Modes**: Selectable `Standard` (exact Taylor minimax, +89.5 dB SNR) and `Fast` (Padé polynomial approximations) modes.
- **Binary `.namb` v2 Container**: Support for pre-transposed binary model containers (Gate-Major LSTM, Interleaved-4 WaveNet) with IEEE 802.3 CRC32 integrity validation (<1 ms hot-swap time).

#### Strict Real-Time Safety & Threading [1.0.0]

- **Hard RT Audio Contract**: Guaranteed zero heap allocations, zero heap deallocations, zero mutex locks, and zero blocking syscalls on the audio thread (`process()`), audited dynamically via `CountingAllocator`.
- **3-Tier Lock-Free GC Cascade**: Dropped models, IRs, and oversamplers traverse lock-free SPSC queues (32 slots) → processor parking lot (16 slots) → atomic overwrite ring for deterministic off-RT disposal.
- **Fault Containment & Poisoning Recovery**: Real-time exception and panic containment latching `poisoned = true`, immediately zeroing output buffers in O(1) without leaks, and signaling autonomous off-RT host restart.
- **Denormal & Subnormal Armor**: Per-block hardware MXCSR FTZ/DAZ reassertion combined with symmetric $-220\text{ dBFS}$ deterministic dither injection, preventing CPU microcode stalls on digital silence.

#### Hardware-Accelerated Declarative GUI (Slint 1.18) [1.0.0]

- **Native X11 XEmbed Embedding**: Seamlessly embeds the plugin GUI inside host plugin panels (`CLAP_WINDOW_API_X11`, embedded) in Bitwig Studio and REAPER.
- **Wayland & X11 Floating Fallbacks**: Top-level floating window fallbacks for hosts requesting floating GUI surfaces (`CLAP_WINDOW_API_WAYLAND` / `CLAP_WINDOW_API_X11`).
- **Hardware-Accelerated Rendering**: Slint 1.18 UI rendered via FemtoVG and OpenGL (`winit` backend) on a dedicated `"nam-slint-gui"` event loop thread.
- **5-Zone Layout**:
  - Zone 1: Asset management (Model and CabSim IR loaders, status display, clear IR).
  - Zone 2: Gain staging and noise gate (Input/Output gain knobs from $-20\text{ dB}$ to $+20\text{ dB}$, noise gate from $-90\text{ dB}$ to $-40\text{ dB}$, off by default at $-90\text{ dB}$).
  - Zone 3: Quality modes (Oversampling `Off`/`2x`/`4x` and Activation `Standard`/`Fast`).
  - Zone 4: Tricolor adaptive VU meters (dynamic Mono / Stereo L/R layout with IEC 60268-10 PPM ballistics, peak-hold, and clip LEDs).
  - Zone 5: Real-time telemetry footer reporting host sample rate, buffer latency, DSP CPU load %, cycle counts, quantum size, RT thread priority, and diagnostic status flags.
- **Accessibility & Interaction**: Full keyboard navigation (Tab/Shift-Tab focus, arrow key parameter adjustments), double-click reset to default values, Ctrl-drag fine tuning, and drag-and-drop `.nam` model file loading.

#### Distribution, Packaging & Tooling [1.0.0]

- **Flatpak Plugin Extension**: Standalone Flatpak bundle (`org.freedesktop.LinuxAudio.Plugins.NAMPlug`) targeting `org.freedesktop.LinuxAudio.BaseExtension` 25.08, providing native access to sandboxed Flatpak DAWs (Bitwig, REAPER) without filesystem sandbox holes.
- **Mega-Optimized Release Pipeline (`utils/build-release.sh`)**: 5-phase optimization workflow combining Profile-Guided Optimization (PGO) on neural workloads, LLVM BOLT machine code layout optimization, and real-time deadline certification (`nam_perf_guard`).
- **Linker-Level Symbol Isolation**: Scoped version script (`hide-libm-shadow.map`) ensuring libm symbols resolve dynamically to `glibc` without dangerous PLT/GOT self-referential loops in release builds.
- **Automated QA & Verification Suite**: Multi-tier test scripts (`lints.sh`, `tests-quick.sh`, `tests-long.sh`, `tests-gui.sh`, `verify_rt_codegen.sh`, `tests-performance-regression.sh`) validating static RT safety, machine code codegen, property-based tests, and multi-rate C++ oracle parity.

[1.3.0]: https://github.com/fabiohl/NAM-Plug/compare/v1.2.0...HEAD
[1.2.0]: https://github.com/fabiohl/NAM-Plug/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/fabiohl/NAM-Plug/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/fabiohl/NAM-Plug/releases/tag/v1.0.0
