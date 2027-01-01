<!--
SPDX-License-Identifier: GPL-3.0-or-later
Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
-->

# Automated Test Suite & Benchmark Architecture - `NAM-Plug`

This document outlines the architecture, execution workflows, memory invariants, and benchmark methodologies of the automated test suite for the `NAM-Plug` CLAP plugin.

> [!NOTE]
> For manual QA procedures and host-specific functional workflows (Bitwig Studio, Reaper / Fender Studio Pro), see [functional-tests.md](./functional-tests.md). For overall plugin architecture and internal component design, see [architecture.md](./architecture.md).

---

## 1. Scope & Crate Features Taxonomy

`NAM-Plug` testing relies on Cargo feature flags defined in [`Cargo.toml`](../Cargo.toml):

| Feature Flag     | Description                                                                                                                                                                                | Test / Bench Usage Scope                                                                              |
|:---------------- |:------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |:----------------------------------------------------------------------------------------------------- |
| **`default`**    | Empty default feature set. Channel topology is a runtime choice (port configuration), not a Cargo feature.                                                                                 | Standard production builds and default compilation checks.                                            |
| *(removed)*      | The former `dual-mono` feature was removed with engine `5.0.0`. Stereo (`DualMono`) is always compiled and selected at runtime through the Stereo port configuration (`CONFIG_ID_STEREO`). | Not applicable.                                                                                       |
| **`testing`**    | Enables engine test utilities, generators, and fixture resolution (`NeuralAmpModeler-rs/testing`).                                                                                         | Mandatory feature flag when running `NAM-Plug` integration tests, receipts, and Criterion benchmarks. |
| **`heap-audit`** | Intercepts memory allocations via `CountingAllocator` (`NeuralAmpModeler-rs/heap-audit`).                                                                                                  | Used by RT-safety tests to ensure zero heap allocations occur on the audio thread during `process()`. |
| **`gui-x11`**    | Display-server lifecycle tests (requires dedicated Xvfb/X11 server).                                                                                                                       | Off by default; exercised in dedicated GUI integration test phases.                                   |

### 1.1 Dependency Graph & Feature Unification Behavior

- **Engine Feature Forwarding**: In [`Cargo.toml`](../Cargo.toml), the dependency `NeuralAmpModeler-rs` is declared as `version = "5.0.0"` with the engine's `default` feature set (currently empty as of `5.0.0`; channel topology is a runtime `ChannelMode`). Therefore `cargo build --no-default-features` (and `--lib`/artifact builds alike) produce a genuine lean engine graph: the engine resolves with zero features from crates.io. Only `fuzz/Cargo.toml` still applies `[patch.crates-io]` to the sibling `../../NeuralAmpModeler-rs` checkout.
- **Dev-Dependency Edges**: `dev-dependencies.NeuralAmpModeler-rs` is declared with `features = ["testing"]` (inheriting the empty default set), while `dev-dependencies.nam-plug` (self) is declared with `default-features = false` plus `features = ["testing"]`; with no optional engine features, every feature combination exercises the same topology-selecting runtime. In short: `--all-targets` output is not the production graph; inspect production resolution with `cargo tree -e features --edges normal` (or `--no-default-features`) instead.
- **`clack-host` Gating**: `clack-extensions/clack-host` is enabled only under the `testing` feature (and `dev-dependencies`), so production `--lib` builds do not compile CLAP host harness code.
- **Verification**: `cargo tree -e features -i NeuralAmpModeler-rs` shows the engine's resolved features; the production graph carries no engine features.

---

## 2. Integration Harness & Dynamic Artifact Validation

The `NAM-Plug` test suite simulates real CLAP host environments using [`clack-host`](https://crates.io/crates/clack-host).

### 2.1 Dynamic Artifact Validation

*Source: [`tests/clap/artifact_validator.rs`](../tests/clap/artifact_validator.rs)*

Integration tests execute against the dynamically compiled `.so` plugin binary rather than in-process static links where applicable. The `ArtifactValidator` helper:

1. **Locates the compiled artifact:** Resolves `target/debug/libnam_plug.so` or `target/release/libnam_plug.so` (honoring `CLAP_PLUGIN_UNDER_TEST`).
2. **Fingerprints the binary:** Computes the cryptographic SHA-256 hash of the `.so` to ensure complete traceability.
3. **Loads via CLAP entrypoint:** Dynamically binds and executes plugin symbols through `PluginEntry::load(&artifact.path)`.

### 2.2 RT Heap Allocation Audit & Static Guards

Real-time audio processing strictly prohibits dynamic memory allocations, blocking I/O, and non-deterministic locks. Safety is enforced across three defensive layers:

- **Dynamic Interceptor ([`tests/common/alloc_audit.rs`](../tests/common/alloc_audit.rs)):**
  When compiled with `--features "testing,heap-audit"`, `tests/clap.rs` registers `CountingAllocator` as the global memory allocator. The test harness samples allocation counters before and after `process()`, asserting **zero heap allocations** on the audio thread.
- **Static AST-Light Scanner ([`utils/verify_no_rt_alloc.sh`](../utils/verify_no_rt_alloc.sh) / [`utils/rt_alloc_scan.awk`](../utils/rt_alloc_scan.awk)):**
  Executes during static analysis (`lints.sh`). **Full RT-reachable coverage:** the lexical scan covers `src/clap/processor/` plus the two RT-reachable modules that also hold off-RT code — `src/clap/extensions/cabinet.rs` (CabSlotDsp reached from the wet chain and the command handler; its off-RT builders/UI helpers `impl CabUiMeta`, `disambiguated_cab_label`, `prewarm_model_to_completion`, `build_cab_nam_from_bytes`, `build_cab_nam_slot_for_host`, `build_cab_nam_from_cold`, `build_cab_nam_from_shared` and `reset_and_prewarm_off_rt` are skipped by name inside `rt_alloc_scan.awk`) and `src/clap/plugin/command_scheduler.rs` (scanned from `impl<'a> CommandConsumer<'a>` onward; the main-thread push path above it is skipped wholesale). Both files are required to exist (fail-closed). Scans those sources, tracks brace scoping while ignoring comments and string literals, excludes authorized off-RT lifecycle hooks (`activate`, `deactivate`, panic handlers), and flags forbidden heap patterns (`Box::new`, `Vec::new`, `format!`, `Arc::new`, `HashMap`) plus allocation-bearing engine calls whose scalar/in-place `_rt` counterparts belong on the audio thread (`take_slimmable_rebuild`, `peek_slimmable_rebuild`, `confirm_slimmable_rebuild`, `wavenet_slimmable_targets`, `set_wavenet_full_ch`, `set_wavenet_slimmable_info`, `inject_rt_status`). The dynamic heap audit remains the authoritative gate, since textual matching cannot follow transitive allocations inside the engine.
- **Dynamic Safety Audit ([`utils/dynamic-audit.sh`](../utils/dynamic-audit.sh)):**
  Optional Class D nightly gate unifying four phases (`miri`, `asan`, `tsan`, `fuzz`) with `--only <csv>` (`scope=partial`) and `--fuzz-seconds <n>` (integer $\ge 1$, default `30`). Requires floating `nightly` (`--component miri,rust-src`) and `cargo-fuzz` (`0.13.2` in CI), plus `xvfb` for headless `asan`/`tsan` runs. On `x86_64`, `RUSTFLAGS` always includes `-Ctarget-cpu=x86-64-v3`; `llvm-symbolizer` (including versioned `llvm-symbolizer-22..18`) is auto-detected for ASan/TSan.
  - **Miri (`miri`):** Runs with `-Zmiri-disable-isolation -Zmiri-strict-provenance` (`-Zmiri-ignore-leaks` scoped strictly to `retired_box`, multi-seed verified by `assert_miri_many_seeds`) across `retired_box` ($\ge 2$), `gui::tests::test_gui_host_bridge_roundtrip` ($\ge 1$), `quiescence_test` ($\ge 11$; cap `15` iterations under `cfg!(miri)` vs `40` natively), `channels` ($\ge 6$, `-Zmiri-tree-borrows`), `audio_loop::output::output_test` ($\ge 4$), `shared_test` ($\ge 11$, `-Zmiri-tree-borrows`), `pending_loads` ($\ge 2$), and `command_scheduler::tests` ($\ge 22$). `channels` and `shared_test` use Tree Borrows because `clack 0.2.0` triggers an upstream Stacked Borrows violation; `command_scheduler_test::structural_classification_light_vs_heavy` and `shared_test::test_preinject_rt_status_attaches_canonical_instance` carry `#[cfg_attr(miri, ignore = ...)]` (`MirroredBuffer` allocation is unsupported under Miri).
  - **ASan (`asan`):** Builds the ASan-instrumented `libnam_plug.so` (`asan-build-lib`), exports `CLAP_PLUGIN_UNDER_TEST`, and runs `--lib --tests --features testing --no-fail-fast` under `-Zbuild-std -Zsanitizer=address` (floor $\ge 700$) with `detect_leaks=0` and surgical suppression `utils/asan-suppressions.txt` (`interceptor_via_lib:libxkbcommon`, false positive in `libxkbcommon 1.13.1` `get_aliases -> strndup` under `strict_string_checks=1`).
  - **TSan (`tsan`):** Runs 7 targets under `-Zbuild-std -Zsanitizer=thread` and `setarch <arch> -R`: `tsan-plugin` ($\ge 82$), `tsan-gui` ($\ge 30$), `tsan-processor` ($\ge 340$, `--lib clap::processor -- --test-threads=1`), `tsan-processor-gc` ($\ge 3$, `--lib clap::processor::tests::processor_gc_stress_test -- --include-ignored`), `tsan-quiescence` ($\ge 1$), `tsan-e0-containment` ($\ge 6$), and `tsan-cabinet-slot` ($\ge 4$). Surgical suppressions for uninstrumented C graphics/X11 libraries live in `utils/tsan-suppressions.txt` (`called_from_lib:libgallium`, `called_from_lib:libdrm_amdgpu`, `race:amdgpu_bo_cpu_map`, `race:amdgpu_bo_create`, `race:get_lazyreply`).
  - **Fuzz (`fuzz/`):** Runs `fuzz_clap_state` (`clap_state.dict`), `fuzz_cab_nam` (`cab_nam.dict`), and `fuzz_param_events` with curated seeds (`fuzz/seeds/`) under `-max_len=65536 -rss_limit_mb=2048 -timeout=10`. Note: `Cargo.toml` already resolves `NeuralAmpModeler-rs` from crates.io; when running fuzzing without a sibling checkout, remove `[patch.crates-io]` from `fuzz/Cargo.toml`.
  - **Measured durations (Ubuntu 26.04, `x86-64-v3`, floating `nightly`):** `asan` cold `483s`, `tsan` cold `339s`, `fuzz` (3 targets × 60s, cold pair) `~697s`, full `scope=full` warm cache `1242s`. Missing toolchain/component fails closed with exit `2`.
- **Static Machine-Code Codegen Guard ([`utils/verify_rt_codegen.sh`](../utils/verify_rt_codegen.sh)):**
  Executes during artifact certification (`tests-long.sh` `artifact` phase) and packaging (`build-release.sh`). Operates under the canonical Class D lifecycle (installing `trap_fail`, emitting `PHASE: <phase-name>` — `codegen` by default, `codegen_pre`/`codegen_post` when `build-release.sh` selects a phase — generating `target/logs/verify_rt_codegen-status.tsv`, and concluding via `finish`). Disassembles the compiled `.so` using `objdump` and runs the unified filter ([`utils/dsp-hotpath-filter.py`](../utils/dsp-hotpath-filter.py)), which auto-detects `elf64-x86-64` or `elf64-littleaarch64` (or accepts `--arch x86_64|aarch64`, failing closed with exit code `2` on unknown architectures), against the repository symbol profile ([`utils/codegen-profile.json`](../utils/codegen-profile.json)), which declares 10 hot-path symbol targets (`process`, `process_dsp_audio`, `process_sub_block`, `process_sub_block_chunked`, `process_crossfade_sub_block`, `process_tail_drain`, `drain_tail_into`, `process_cabinet_stage`, `blend_cabinet_crossfade`, `process_dry_contained_block`) with per-symbol gates — zero `zmm` (AVX-512 on `x86_64`), zero `libm` calls, zero allocations everywhere, zero `div`/TLS in the sub-block loops, and small explicit budgets for the `process()` entry. `process_sub_block` (`spills_lt` 300, measured 276) and `process_crossfade_sub_block` (`spills_lt` 360) also cap stack spills, so a regression of `process_sub_block` back to its pre-split baseline (383) fails the gate. On `aarch64`, calls (`bl`/`blr`), integer divisions (`sdiv`/`udiv`), TLS (`mrs ... tpidr_el0`), stack spills (`[sp,`), and branch CFG (`b`/`b.*`/`cbz`/`cbnz`/`tbz`/`tbnz`/`br`/`ret`/`brk`) are audited. Standalone `python3 utils/dsp-hotpath-filter.py --test-synthetic-violation` validates fail-closed detection for both architectures. It verifies:
  - **Fail-closed disassembly:** Every invocation of `objdump` (full or per-symbol) validates exit status and rejects empty/truncated output.
  - **Zero AVX-512 / EVEX registers:** No `zmm` / `ymm16..31` / opmask instructions that could trigger downclocking or violate the `x86-64-v3` baseline.
  - **Zero `libm` calls:** No `expf`, `tanhf`, `powf`, `logf`, or trigonometric PLT calls on the RT hot path.
  - **Zero heap calls:** No `malloc`, `free`, or `realloc` instructions.
  - **Zero integer divisions:** No `div` or `idiv` in the sub-block DSP loops (bounded budget on the `process()` entry).
  - **Bounded TLS access:** No `__tls_get_addr` calls in the sub-block loops (bounded budget on the `process()` entry).
  - **Post-BOLT resilience:** Disassembles symbol-by-symbol and normalizes `.bolt.org.text*` sections to prevent false positives from dead bytes left by binary reordering.

---

## 3. Automated Test Inventory

Test targets reside in [`tests/`](../tests/) and test modules within `src/`.

Processor in-crate test modules are declared in [`src/clap/processor/tests/mod.rs`](../src/clap/processor/tests/mod.rs) with `#[path = "../../processor_*_test.rs"]`; the test bodies remain in their original `src/clap/processor_*_test.rs` and `src/clap/processor_state_test/` paths so module path resolution and coverage are unchanged. Every `unsafe` block in the crate (production, test-support, and binaries) carries an explicit `// SAFETY:` annotation; `clippy::undocumented_unsafe_blocks` is enabled crate-wide via `[lints.clippy]` in `Cargo.toml` and enforced under `-D warnings` in `utils/lints.sh`.

### 3.1 Main Harness Entrypoint

*Source: [`tests/clap.rs`](../tests/clap.rs)*

`tests/clap.rs` acts as the primary harness, binding test configuration, shared allocators, and submodules under `tests/clap/`.

### 3.2 Modular Sub-Suites

*Directory: [`tests/clap/`](../tests/clap/)*

| Submodule / Test Target                                                               | Scope & Invariants Verified                                                                                                                                                                                                    |
|:------------------------------------------------------------------------------------- |:------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **[`artifact_validator`](../tests/clap/artifact_validator.rs)**                       | Dynamic artifact discovery, `dlopen` loading, and SHA-256 fingerprint verification.                                                                                                                                            |
| **[`clap_cabsim_ir`](../tests/clap/clap_cabsim_ir.rs)**                               | Release-artifact CabSim test: a loaded impulse response measurably transforms the output.                                                                                                                                      |
| **[`clap_cross_machine`](../tests/clap/clap_cross_machine.rs)**                       | Cross-machine determinism, buffer chunk boundary invariance, and numerical float consistency.                                                                                                                                  |
| **[`clap_lifecycle_test`](../tests/clap/clap_lifecycle_test.rs)**                     | Lifecycle transitions (`init`, `activate`, `deactivate`, `reset`), host log quiescence coordinator (`HostLogQuiescence`), and dynamic audio configuration changes.                                                             |
| **[`clap_multi_instance`](../tests/clap/clap_multi_instance.rs)**                     | Multi-instance concurrency, thread safety, and RT-priority behavior across parallel instances.                                                                                                                                 |
| **[`clap_multi_instance_isolation`](../tests/clap/clap_multi_instance_isolation.rs)** | Per-instance state, diagnostics, and logging-sink isolation.                                                                                                                                                                   |
| **[`clap_parity_multi_sr`](../tests/clap/clap_parity_multi_sr.rs)**                   | CLAP × NAMCore C++ oracle parity across topologies and rates (44.1, 48, 96 kHz), oversampling, CabSim IR path, and asymmetric stereo dual-mono (`test_clap_parity_asymmetric_stereo`, stereo port config, per-channel oracle). |
| **[`clap_state_migration`](../tests/clap/clap_state_migration.rs)**                   | State serialization, parameter persistence, backward compatibility, and corrupt payload recovery.                                                                                                                              |
| **[`tail_semantics`](../tests/clap/tail_semantics.rs)**                               | CLAP tail read through the host API end-to-end (state load, activation, teardown): IR ring-out coverage, fixed budget without IR, return to budget after IR removal.                                                           |

#### 3.2.1 Multi-Rate Resampling Reference Oracle

*Source: [`tests/clap/clap_parity_multi_sr.rs`](../tests/clap/clap_parity_multi_sr.rs)*

`test_clap_parity_asymmetric_stereo` renders distinct L/R signals and compares each channel against its own NAMCore render with the dual-mono stereo port config selected (gates: ESR < 1e-8, SNR > 80 dB; measured ≈1e-12 / ≈118–120 dB). With the default mono port config the plugin intentionally passes R through dry; the test therefore selects the stereo config explicitly.

`test_clap_parity_multi_rate` exercises the plugin at **44.1 kHz**, **48 kHz** (native), and **96 kHz** with irregular buffers against the C++ NAMCore oracle. For `host_sr ≠ model_sr`, the expected host-rate curve is generated by a 5-step reference-resampling pipeline:

```text
Stress Signal (48 kHz) ───► [C++ Oracle @ 48k] ───► [Reference Resampler 48k→host_sr] ───► Expected Curve
         │                                                                                       ▲
         ▼                                                                                       │
[Reference Resampler 48k→host_sr]                                                          ESR / SNR Gate
         │                                                                                       │
         ▼                                                                                       ▼
   Plugin Input ──────────► [NAM-Plug (StreamingResampler + DSP)] ────────────────────────► Actual Curve
```

1. **Native Stress Generation:** Input is generated at the model's native rate (48 kHz) and rendered by the C++ oracle.
2. **Host Input Formulation:** Native stress is resample-converted (`model_sr → host_sr`) to form the plugin input.
3. **Roundtrip Oracle Input:** The host input is resample-converted back (`host_sr → model_sr`) with the same independent `f64` polyphase oracle.
4. **Expected Output Resampling:** The oracle's output is converted (`model_sr → host_sr`) with the independent `f64` linear-phase polyphase sinc oracle (`neural_amp_modeler_rs::testing::f64_resampler`, center-aligned / zero group delay; never the production `NamResampler`).
5. **Group Delay Alignment:** The independent reference has zero group delay; only its finite-kernel edge guard is skipped. The plugin output is skipped by `latency_samples()` (its declared production resampler latency) plus the oracle edge guard, and ESR/SNR are calculated over the steady state with no best-shift search.

##### Certified Baseline Parity Matrix

The matrix evaluates four topologies (`wavenet_a1_standard.nam`, `a2_example.nam`, `lstm.nam`, `convnet_test.nam`) across all three rates:

| Fixture                  | 44.1 kHz ESR / SNR  | 48 kHz ESR / SNR    | 96 kHz ESR / SNR    | Gate Standard        |
|:------------------------ |:------------------- |:------------------- |:------------------- |:-------------------- |
| `wavenet_a1_standard`    | 9.01e-12 / 110.5 dB | 7.98e-12 / 111.0 dB | 8.13e-12 / 110.9 dB | ESR < 1e-8, SNR > 80 |
| `a2_example` (Slimmable) | 2.77e-12 / 115.6 dB | 2.75e-12 / 115.6 dB | 2.76e-12 / 115.6 dB | ESR < 1e-8, SNR > 80 |
| `lstm`                   | 1.91e-11 / 107.2 dB | 2.05e-11 / 106.9 dB | 2.03e-11 / 106.9 dB | ESR < 1e-8, SNR > 80 |
| `convnet_test`           | —                   | —                   | —                   | ESR < 1e-8, SNR > 80 |

Measured floors above come from the per-fixture calibration comments in `tests/clap/clap_parity_multi_sr.rs` and were obtained with the former production-resampler reference; `convnet_test.nam` runs under the same uniform gate without a separately recorded baseline row. Re-qualification of these floors and of the matrix cells with the independent `f64` oracle is an operator Q1 measurement (`GAP` until executed); the gates above are unchanged.

Additional artifact gates verified in the `artifact` phase (`phase3`):

- **Oversampling and CabSim parity:** see [§3.2.2](#322-artifact-level-oversampling-and-cabsim-parity).
- **External `clap-validator`:** version pinned in [`variables.env`](../variables.env) (`CLAP_VALIDATOR_VERSION`, currently `0.4.1`); verified against `clap-validator --version`, the full `list tests --json` catalog of the same binary, and the exact absolute artifact path under test. The only expected skips are the 5 `(category, test_id)` entries of `CLAP_VALIDATOR_SKIP_ALLOWLIST` (`src/receipt/clap_validator.rs`): 64-bit float audio (2) and `note-ports` (3), because the plugin processes `f32` audio and implements no MIDI/note ports (see [§5.4.4](#544-external-clap-validator-skips)).

All configurations pass the uniform gate `ESR < 1e-8, SNR > 80 dB`. The definitive certified artifact hash is recorded in `target/dist/release-receipt.json`.

#### 3.2.2 Artifact-Level Oversampling and CabSim Parity

- **Oversampling Parity (`test_clap_parity_oversample`):**
  Tests the release `.so` at 48 kHz with `OversampleFactor::X2` and `X4` using the SRI polyphase oracle (Deinterleaved Polyphase Equivalence Theorem): the input is upsampled `M×` with `OversampleEngine`, deinterleaved into `M` phase planes (`x_os[M*k + p]`), each plane is rendered independently by the native-rate C++ oracle at `f_model`, the outputs are reinterleaved (`y_p[k] → y_os[M*k + p]`), and decimated `M×`. Also verifies `LinearBypass` reports zero samples latency for `linear_mono.nam` at `2×` and `4×`.
  *Reference measurement:* X2 ESR ≈ 8.43e-12 / SNR ≈ 110.7 dB; X4 ESR ≈ 7.99e-12 / SNR ≈ 111.0 dB (pre-SRI baseline; re-certify on artifact run).
- **CabSim Convolution Parity (`test_clap_parity_cabsim`):**
  Convolves the artifact's dry model output with an impulse response using an independent direct time-domain FIR, comparing it against the artifact's internal convolution output (`max_frames_count = 1024`).
  *Reference measurement:* ESR ≈ 9.95e-14 / SNR ≈ 130.0 dB.

---

### 3.3 Additional Automated Test Suites

Some unit-test defaults intentionally differ from production defaults for gate mode, IR level, DC blocker and gate activation. Their passing results do not alone establish behavior of a newly instantiated production artifact. A direct non-strict parity invocation may also return normally when the C++ renderer is unavailable; consult the aggregate typed GAP status rather than interpreting a libtest PASS as an executed comparison.

- **Regression Containment ([`tests/clap_e0_containment_test.rs`](../tests/clap_e0_containment_test.rs)):** Guards against architectural regressions (CabSim participation, parameter fidelity, reset semantics, sample rate negotiation, corrupt state recovery).
- **Host Quiescence & Teardown Safety ([`tests/clap_quiescence_test.rs`](../tests/clap_quiescence_test.rs)):** Verifies host call quiescence (`HostCallQuiescence`), ensuring teardown waits for in-flight callbacks and rejects subsequent dispatches to eliminate Use-After-Free (UAF). Uses explicit synchronization to prove a real in-flight host call finished before `destroy()` returned. The teardown follows the quarantine policy: after the grace-period diagnostic the wait remains, and plugin resources are never freed while the host may still access them (see [architecture §5.10](./architecture.md#510-host-log--host-call-quiescence-and-teardown-protocol)). The RT heap-audit region pre-allocates `AudioPorts`/`EventBuffer` outside the counted section.
- **Stereo CabSim Asymmetry ([`tests/clap_cabsim_stereo_asymmetric_test.rs`](../tests/clap_cabsim_stereo_asymmetric_test.rs)):** Proves that the dual-mono `CabSimPair` processes L and R independently (no channel duplication or crosstalk).
- **Property-Based Testing ([`tests/clap_e2_proptest.rs`](../tests/clap_e2_proptest.rs)):** Uses `proptest` to fuzz buffer lengths, parameter sequences, and event queues.
- **Processor Bypass Test ([`tests/processor_bypass_test.rs`](../tests/processor_bypass_test.rs)):** Verifies bit-transparent phase cancellation (< −120 dBFS) and smooth 64-sample crossfades.
- **Fault Containment & Poisoning ([`src/clap/processor_poisoning_test.rs`](../src/clap/processor_poisoning_test.rs)):** Ensures audio-thread panics latch `poisoned = true`, silence output via an $O(1)$ zero-alloc branch, raise `RT_STATUS_PROCESSOR_POISONED`, and safely trigger host restarts without crashing the DAW.
- **Fixtures Freshness Gate ([`tests/fixtures_freshness.rs`](../tests/fixtures_freshness.rs)):** Validates schema versions and cryptographic hashes of test models and audio fixtures.
- **Runtime Heap Audit ([`tests/heap_audit.rs`](../tests/heap_audit.rs)):** Enforces zero dynamic memory allocations during active processing.
- **Slint UI View Model, Widgets & Telemetry ([`tests/slint_view_model_test.rs`](../tests/slint_view_model_test.rs), [`tests/slint_widgets_test.rs`](../tests/slint_widgets_test.rs), [`tests/slint_telemetry_test.rs`](../tests/slint_telemetry_test.rs), [`tests/slint_alert_pill_test.rs`](../tests/slint_alert_pill_test.rs), [`tests/slint_gate_profile_test.rs`](../tests/slint_gate_profile_test.rs)):** Verifies declarative Slint view models, VU meter ballistics and synchronization, status-bar telemetry formatting, the alert pill, headless widget rendering, and the dedicated `Gate Active` enable control (distinct from the attenuation LED, with CLAP gesture/value/end emission and host→GUI sync without echo). The gate profile truth table (`Musical`/`Silence` × profile on/off) is verified against the window properties in its own binary, since the Slint backend initialises once per process.
- **Exclusive Cabinet Slot & Bypass ([`tests/cabinet_slot_and_bypass_test.rs`](../tests/cabinet_slot_and_bypass_test.rs)):** Exercises `.wav` IR and `1→1`/`1→2` neural cabinet loading, topology guards, routing, amp calibration isolation, selected f64 and C++ Core comparisons, bypass crossfade and state roundtrip. The `44.1 kHz → 48 kHz` case configures `4×` through the persisted state **before** activation, so the engines really run X4; `t08_5_oversample_requires_named_param_and_restart_lifecycle` proves that the historical `ID 8` event is `Activation Precision` (not oversampling) and that the named `PARAM_OVERSAMPLE` only changes the applied factor after the real `stop_processing → deactivate → activate → start_processing` lifecycle, verified by the reported latency (Off/0, 2×/12, 4×/18 half-band samples). Zero-allocation assertions for this scenario remain valid only in `heap-audit` builds; the audio-matrix assertions run in every build.
- **IR Level Policy ([`tests/ir_level_policy_test.rs`](../tests/ir_level_policy_test.rs)):** Verifies `PeakNormalized`, `Preserved`, and `LegacyNamPlugin` IR scaling policies, backwards-compatible state persistence, and off-RT rebuilds.
- **Calibration & Output Modes ([`tests/calibration_modes_test.rs`](../tests/calibration_modes_test.rs)):** Verifies `Calibrate Input`, `Input Cal Level`, and `Raw`/`Normalized`/`Calibrated` output modes, extreme dBu ranges, pre-nonlinearity saturation, and `v0`/`v1`/`v2` state migration.
- **Musical Noise Gate Parity ([`tests/musical_gate_parity_test.rs`](../tests/musical_gate_parity_test.rs)):** Compares selected gate cases against an f64 transcription of the C++ `AudioDSPTools/dsp/NoiseGate` equation across 44.1/48/96 kHz, with pre-calibration detector placement, post-model/pre-cabinet decay, envelope ceiling, and RT zero-allocation checks. `t03b` additionally drives `PARAM_GATE_ACTIVE` through `process()` and proves that disabling the gate passes below-threshold audio while above-threshold audio is unchanged, with the host `get_value` reflecting the applied event. It does not execute the complete C++ plugin or prove equivalence under different input calibration and routing.
- **Reference Stage Transcription ([`tests/reference_stages_f64_test.rs`](../tests/reference_stages_f64_test.rs)):** Transcribes in f64 the reference plugin's input and output calibration gain (`_SetInputGain`, `_SetOutputGain`, NeuralAmpModelerPlugin v0.8.2 source) and checks `compute_calibration_multipliers` over a 72-point grid of models, calibration modes, levels and missing metadata. Measured worst deviation is 9.686e-7 dB. A sign-flipped input term and a wrong Normalized target must be detected.
- **Reference Parity Harness ([`tests/reference_parity_harness_test.rs`](../tests/reference_parity_harness_test.rs)):** Renders the scenario matrix specified in [`reference-parity.md`](./reference-parity.md). Measurement contracts (strict WAV reading, finite samples, silent-output and zero-energy rejection, the ±64-sample alignment window, JSONL write failures) live in `src/testing/reference_parity.rs` and are covered by its unit tests (`cargo test --locked --features testing --lib reference_parity`). All harness tests are `#[ignore]` and run with `-- --ignored`:
  - `self_reference_control_matches_identical_instance`: replaces the reference by an identical in-process instance. ESR must be below `1e-12` at lag zero for P01 to P05 on `sweep` and `burst_v2` (measured `0.0` in all ten renders). A negative control requires gate on versus gate off to differ on `burst_v2` (measured ESR `3.753e-2`).
  - `external_reference_parity`: `scope=full`. Requires `NAM_REFERENCE_RENDER_DIR` containing `<cell>__<signal>.wav` renders (strict mono 32-bit float, cell sample rate, stimulus length) for all 5 runnable cells (P01–P05, including ConvNet `convnet_test.nam`). Missing renders and measurement failures keep it red. `self_reference_control_matches_identical_instance` runs in the `artifact` phase of `utils/tests-long.sh`.
  - `external_cell_p01` to `external_cell_p05`: `scope=partial`, one cell each. They never report the matrix as complete; omitted cells are GAP.
  - ESR, SNR, RMS levels, lag, MR-STFT and identity hashes are reported to `NAM_METRICS_JSONL` as `kind: fidelity` and are not thresholded. The stimuli are written to `target/tmp/reference-parity/stimuli/` and frozen. The reference renders are produced by the operator; see [`reference-parity.md`](./reference-parity.md) section 9.
- **Dual IN/OUT Metering Contract ([`tests/metering_contract_test.rs`](../tests/metering_contract_test.rs)):** Verifies lock-free input/output peak and EWMA RMS metering contracts, channel independence, and clip latching.

---

### 3.4 Integrated Scenario Matrix

This matrix is the single source of truth for *what a PASS means* when a
certification reports PASS, making every rate, quantum, channel, oversampling,
cabinet, and event combination in `nam_perf_guard` explicit. A cell is **M**
(mandatory for release) or **E** (experimental: the evidence is recorded but the
cell cannot block release). Absence of a cell's evidence is a `GAP`, never a
PASS.

**Status: proposed release-matrix specification.** The M/E column defines the
target coverage; nothing in this matrix is certified until all mandatory rows
are recorded in the certification report.

Every cell must record: host rate, quantum (frames), channel configuration
(the plugin starts **mono** when the host activates only one channel —
`src/clap/plugin/shared/state_blocks/cold.rs` — so stereo is explicit, never assumed), model/IR SHA,
artifact SHA-256, warmup, measurement duration, timed callbacks, gate and
report path.

#### 3.4.1 Plugin cells (`nam_perf_guard certify`)

| ID  | Scenario        | Channels | Rates (kHz) | Quantum | Oversampling | Cabinet | Events            | Gate                                                                            | Evidence                         | Tier |
|:--- |:--------------- |:-------- |:----------- |:------- |:------------ |:------- |:----------------- |:------------------------------------------------------------------------------- |:-------------------------------- |:---- |
| P1  | Passthrough     | mono     | 48          | 64      | Off          | none    | none              | p99 < 85% budget; AC passthrough probe `<=1e-5`                                 | `perf-certification-report.json` | M    |
| P2  | A1 standard     | mono     | 48          | 64      | Off          | none    | none              | p99 < 85% budget; AC probe divergence `>1e-2`                                   | report + model SHA               | M    |
| P3  | A2 slimmable    | mono     | 48          | 64      | Off          | none    | none              | p99 < 85% budget; AC probe divergence `>1e-2`                                   | report + model SHA               | M    |
| P4  | LSTM            | mono     | 48          | 64      | Off          | none    | none              | p99 < 85% budget; AC probe divergence `>1e-2`                                   | report + model SHA               | M    |
| P5  | A1 standard     | stereo   | 48          | 64      | Off          | none    | none              | p99 < 85% budget; dual-mono `L != R` (`>1e-3`)                                  | report + port config             | M    |
| P6  | A1 standard     | stereo   | 48          | 32      | Off          | none    | none              | p99 < 85% budget; dual-mono `L != R`                                            | report                           | M    |
| P7  | A1 standard     | mono     | 44.1        | 64      | Off          | none    | none              | p99 < 85% budget; resampled parity gate                                         | report + parity case             | M    |
| P8  | A1 standard     | mono     | 96          | 64      | Off          | none    | none              | p99 < 85% budget; resampled parity gate                                         | report + parity case             | M    |
| P9  | A1 standard     | stereo   | 48          | 64      | 2x           | none    | none              | p99 < 85% budget; OS parity `ESR<1e-8, SNR>80 dB`                               | report + OS parity               | M    |
| P10 | A1 standard     | stereo   | 48          | 64      | 4x           | none    | none              | p99 < 85% budget; OS parity                                                     | report + OS parity               | M    |
| P11 | A1 + CabSim WAV | stereo   | 48          | 64      | Off          | WAV     | none              | p99 < 85% budget; cab probe `>1e-3`; dual-mono                                  | report + IR SHA                  | M    |
| P12 | A1 + CabSim WAV | stereo   | 48          | 128     | Off          | WAV     | none              | p99 < 85% budget; cab probe `>1e-3`; UPOLS partitions                           | report + IR SHA                  | M    |
| P13 | A1 + Cab NAM    | stereo   | 48          | 64      | Off          | NAM     | none              | p99 < 85% budget; cab probe `>1e-3`; dual-mono                                  | report + NAM SHA                 | M    |
| P14 | A1 + Cab NAM    | stereo   | 48          | 128     | Off          | NAM     | none              | p99 < 85% budget; cab probe `>1e-3`                                             | report + NAM SHA                 | M    |
| P15 | A1 + CabSim WAV | stereo   | 48          | 64      | Off          | WAV     | cab bypass xfade  | p99 < 85% budget; `PARAM_CAB_BYPASS` crossfade                                  | report + event log               | M    |
| P16 | A1 standard     | stereo   | 48          | 64      | Off          | none    | automation (gain) | p99 < 85% budget; distributed gain steps                                        | report + event log               | M    |
| P17 | A1 standard     | stereo   | 48          | 64      | Off          | none    | bypass transition | p99 < 85% budget; bypass transparency `< -120 dBFS`                             | report + bypass test             | M    |
| P18 | A1 standard     | stereo   | 48          | 64      | Off          | none    | model swap (SPSC) | p99 < 85% budget; every swap confirmed applied; transition blocks within budget | report (swap lifecycle fields)   | M    |
| P19 | Linear 1x2      | stereo   | 48          | 64      | Off          | none    | none              | p99 < 85% budget; planar stereo `L != R` probe                                  | report + model SHA               | M    |
| P20 | A1 + Cab 1x2    | stereo   | 48          | 64      | Off          | NAM 1x2 | none              | p99 < 85% budget; cab probe `>1e-3`; dual-mono                                  | report + model SHA               | M    |

Rules for the plugin cells:

- All P1-P20 rows are the canonical scenario set executed by `nam_perf_guard smoke` and `certify` (`scenario_configs()` in `src/bin/nam_perf_guard/scenarios.rs`); there is no separate experimental tier in the binary.
- Every probe block is driven by a deterministic `440 Hz` sine at the scenario
  sample rate (amplitude `0.25`). Mono rows drive `R == L`; stereo rows drive
  `R = -0.7 * L`, so the engine's mono detector cannot collapse the dual-mono
  inference chains. Stereo rows with an active model also require
  `max |out_l - out_r| > 1e-3` on the probe block (`probe_stereo_collapse`).
- `nam_perf_guard certify` without `--reference` is `INCONCLUSIVE` (exit 2),
  never PASS; the reference must carry the artifact SHA-256.
- Each row needs a paired reference of the **same SHA** (repeatability)
  and, for cross-revision regression, a previously archived reference of the
  prior SHA; the two purposes are never conflated.
- Criterion groups are diagnostics, not certification. Only the `[profile.dist]`
  artifact certified by `nam_perf_guard` counts.

---

## 4. Benchmark Suite Architecture — `benches/clap_bench.rs`

Criterion measures the CLAP plugin boundary, event dispatch, host-to-RT command handling, and a small set of neural end-to-end anchors. Engine-only sweeps remain in `NeuralAmpModeler-rs`.

### 4.1 Measured Execution Groups

1. **`CLAP_Overhead`** measures `Passthrough/{16,64,256}_samp`, `Bypass/64_samp`, and `CopyAndMeter_Current/{mono,stereo}_64_samp`. Each sub-microsecond target batches `MICRO_BATCH = 64` operations and reports `Throughput::Elements(block_size * MICRO_BATCH)`.
2. **`CLAP_Events`** measures `Passthrough/{64,256}_samp_{16ev,1per1ev,1024ev}` and `LSTM_64_samp_{16ev,1per1ev}`, contrasting sparse, one-event-per-sample, and dense automation workloads.
3. **`CLAP_PluginPaths`** measures `Mono_vs_TrueDualMono/{Mono_L_eq_R,DualMono_L_neq_R}_64_samp`, `Bypass_Crossfade_64_samp`, `CabBypass_Crossfade_{WAV,NAM}_64_samp`, `RingOut_GateClosed_IR_64_samp`, `SpscCommandDrain_64_samp`, and `PrewarmOrNanContainment_64_samp`.
   The `Mono_vs_TrueDualMono` pair is a CLAP routing comparison: it changes the port configuration (mono versus stereo) and the L/R relation together, with default parameters and no fixture. It does not isolate the cost of one inference chain versus two; use the paired `ab_opt_bench --chains one|two` comparison for that question.
4. **`CLAP_Anchor`** contains only `LSTM_TrueDualMono_64_samp` and `WaveNet_A1_TrueDualMono_64_samp` for end-to-end trend tracking.

Stereo dual-mono cases use a deterministic 440 Hz signal with `R = -0.7 * L`; preflight runs outside the Criterion timer, uses NaN output sentinels, requires fully finite output, and verifies that stereo channels remain distinct. The SPSC case coalesces 64 GUI-side parameter snapshots into one command, then runs `process()` and the host callback to reclaim retired command envelopes on every cycle. No logging is performed directly by the timed benchmark loops.

### 4.2 Benchmark Fixtures & Real-Time Isolation

*Source: [`benches/common.rs`](../benches/common.rs)*

- **Deterministic fixtures:** model and cabinet paths are resolved before measurement and supplied with SHA-256 hashes when loaded as plugin state.
- **Setup outside timing:** signal buffers, event buffers, CLAP audio ports, and synthetic 512-sample WAV cabinet IRs are prepared before `b.iter()`. The prewarm benchmark intentionally resets the processor before each measured block to exercise the amortized `prewarm_pending` path.
- **SPSC reclamation preflight:** 64 successive coalesced command/process cycles each run the host callback off the audio thread, verifying command-envelope reclamation before Criterion starts timing.
- **Dual-mono excitation:** stereo benchmarks keep left and right input content different (`R = -0.7 * L`) so the engine cannot collapse the workload to mono.
- **Functional smoke:** validate all cases and preflights without collecting timing statistics using `cargo bench --locked --features testing --bench clap_bench -- --test`.
- **Distributed-artifact smoke:** `nam_perf_guard smoke --clap <artifact>` loads the shipped `.clap` and runs every canonical scenario (all 20 scenarios P1-P20: topologies, rates, quanta, cabinets, and event modes) with a 16-block warmup and 10 measured blocks. It executes the same fail-closed load/state/activation/probe/`process()` paths as `certify`, but ignores deadline/CV/isolation statistics so it is safe on shared CI runners. It exits `1` on any artifact load error, `process_errors`, `status_rejected`, non-finite output, model/cabinet probe failure, collapsed stereo chain, or a model swap not confirmed as applied (`swaps_applied` below `swaps_requested`), and prints `probe=PASS` per scenario. Add `--features testing` when building the binary (`cargo build --locked --release --features testing --bin nam_perf_guard`). This is the only `nam_perf_guard` form run in hosted CI; `certify` remains operator-only.
- **Local affinity:** Criterion is a developer diagnostic and does not select or pin a CPU. For stable local comparisons, use an operator-selected isolated core as described in §5.5; never assume a repository-fixed CPU number.

#### 4.2.1 Supplementary `1→2` multichannel suite

`benches/multichannel_clap.rs` (`cargo bench --locked --bench multichannel_clap`,
with `NAM_FIXTURES_DIR` pointing at the engine fixture root when the consumer
checkout lacks the `linear_*.nam` models) drives a real `NamClapPlugin` instance
through the CLAP audio path with `1→2` amp and neural cabinet models. It is
supplementary evidence for the `1→2` DAW policy and is **not** part of the
certified 24-target `clap_bench` contract. Measured on isolated `core 8`
(`performance` governor, `rustc 1.100.1`, 64-sample block, 48 kHz):

| Target               | Per-block latency | % of 1.33 ms budget |
|:-------------------- | -----------------:| -------------------:|
| `Amp_1x1_64`         | 0.641 µs          | 0.05%               |
| `Amp_1x2_64`         | 1.381 µs          | 0.10%               |
| `Amp_1x1_Cab_1x1_64` | 0.784 µs          | 0.06%               |
| `Amp_1x1_Cab_1x2_64` | 1.562 µs          | 0.12%               |
| `Amp_1x2_Cab_1x2_64` | 2.282 µs          | 0.17%               |

The full new chain stays below 0.18% of the real-time budget. The certified
`utils/perf-contract.sh --check` results (24/24 PASS) remain the regression
gate; this suite only proves the new route was actually exercised.

### 4.3 Performance Certification Gate

Criterion groups are local diagnostic comparisons only; they are not consumed by `nam_perf_guard`. Performance is certified against the canonical `.clap` artifact by `nam_perf_guard certify --clap target/dist/nam_plug.clap`, invoked by the `perf` phase of `utils/tests-long.sh --artifact` (receipt `phase_id=phase4`; without `--artifact` the phase is recorded as the typed GAP `perf:requires_artifact`):

- **Benchmark core:** resolved by the precedence in [§7](#7-script-contract--automation-disciplines): explicit `NAM_BENCH_CORE` → isolated online core → first allowed CPU → unpinned (`GAP`); then applied and verified in-process.
- **Fail-closed CLAP execution & activation probe:** scenarios with a model or cabinet fixture require `PluginState` (`state_extension_missing` if absent, `fixture_missing`/`fixture_hash_failed`/`state_load_failed` on invalid assets), and stereo scenarios explicitly select `CONFIG_ID_STEREO` via `PluginAudioPortsConfig`. Every `process()` call across warmup, probe, and measurement must return `Ok(ProcessStatus::Continue)`: errors abort with `process_error`, and other `ProcessStatus` values abort with `status_rejected` without entering the latency distribution (every certified scenario records `process_errors = 0` and `status_rejected = 0`). Between warmup and timed measurement, a non-timed probe block is driven by a deterministic `440 Hz` sine at the scenario sample rate (amplitude `0.25`), with `R == L` in mono scenarios and `R = -0.7 * L` in stereo scenarios so the engine's mono detector cannot collapse the dual-mono chains. Every output sample is compared against its per-channel AC input: passthrough stays within `1e-5` (`probe_passthrough_mismatch`; measured `0.0`), model scenarios diverge above `1e-2` (`probe_activation_failed`; measured `1.768e-1`–`5.432e-1`), and stereo scenarios with an active model keep `max |out_l - out_r| > 1e-3` (`probe_stereo_collapse`; narrowest measured `3.582e-2`). Scenarios with a cabinet fixture (`WAV` or `NAM`) additionally toggle `PARAM_CAB_BYPASS` after the timed loop and verify divergence above `1e-3` (`cab_probe_activation_failed`; measured `1.405e0` for `cabsim_ir_pgo.wav`, `2.834e-1` for `lstm.nam`).
- **Chain pairing (`ab_opt_bench --chains one|two`):** both runs use the same model, topology, quantum and stress excitation; only the right input differs (`R = L` for `one`, `R = -0.7 * L` for `two`). Each selection is confirmed on the output before timing: `one` requires `L` and `R` bitwise equal in the preflight and in every measured block (`ab_opt_one_chain_not_selected`); `two` requires `max |L - R| > 1e-3` in the preflight (`ab_opt_mono_collapse`). The receipt records `chains` per run. The measured cost difference is an operator measurement, not a property asserted by this document.
- **A/B measured window (`ab_opt_bench`):** each measured block is preceded by a NaN sentinel on both output channels, and after the timer the block must overwrite every sample with finite values; an unwritten or non-finite block aborts the run (`ab_opt_unwritten_or_non_finite_output`). Frames are counted only for validated blocks.
- **A/B optimization excitation (`ab_opt_bench`):** the `plain → PGO → PGO+BOLT` workload fills `L` from the deterministic stress ring and `R = -0.7 * L`, then runs a post-warmup preflight block outside the timed window requiring finite output and `max |out_l - out_r| > 1e-3` (`ab_opt_mono_collapse`; measured `1.095e-1`–`5.654e-1`). PGO/BOLT profiles and the ceremony verdict therefore cover true dual-mono inference instead of a collapsed mono path.
- **Paired reference & mandatory identity:** `--reference` reports must carry a non-empty `clap_artifact_sha256` matching the tested `.clap` artifact (`reference_identity_missing` if absent/empty, `reference_identity_mismatch` if divergent, `reference_status_failed` if `overall_status` is `"FAIL"`). Calling `nam_perf_guard certify` without `--reference` yields `INCONCLUSIVE` (exit 2), never `PASS`. Under `utils/tests-long.sh --artifact` (`phase4`), reference selection and schema/SHA provenance validation are performed exclusively in Rust by `nam_perf_guard select-reference --clap <artifact> --reference target/logs/perf-reference.json --candidate target/logs/perf-certification-report.json`: if `perf-reference.json` is valid for the artifact SHA-256 it is retained (`exit 0`); otherwise a valid `perf-certification-report.json` candidate is promoted (`exit 0`); otherwise `select-reference` exits `3` (`REFERENCE: missing`) and `tests-long.sh` captures a paired baseline series for the current artifact before re-validating via `select-reference` (recording the typed GAP `perf:reference_missing` if still invalid/absent, never a `PASS`). Because this automatic bootstrap compares the artifact against its own SHA-256, it proves repeatability of the same build only: it cannot detect regressions between commits. `certify --reference` is never a cross-revision comparison: its identity rule requires the reference SHA-256 to equal the tested artifact, so a previous release's report can only be used against that same binary. Cross-revision A/B is a separate, comparison-only flow: `nam_perf_guard compare --clap-a <previous.clap> --report-a <previous-report.json> --clap-b <new.clap> --report-b <new-report.json> [--build-receipt-a <a-build-receipt.json>] [--build-receipt-b <b-build-receipt.json>] [--allow-diff <field[,field...]>] [--out <comparison.json>]`. Each artifact is checked against its own report by exact SHA-256 (`artifact_identity_mismatch` = FAIL, exit `1`), and build provenance is bound from the `build-receipt.json` emitted at build time (explicit `--build-receipt-{a,b}`, embedded `report.build_provenance` captured during `certify`, or sidecar `<artifact>.build-receipt.json` / canonical `build-receipt.json` beside `nam_plug.clap`); a mismatched receipt hash, invalid receipt schema, or conflict between embedded and explicit receipts is a `FAIL` (exit `1`). The comparator verifies `git_commit` (clean worktree), `cargo_lock_sha256`, `rustc_vv` (`rustc -Vv`), `cargo_version` (`cargo -Vv`), `target`, `profile`, `rustflags`, `features`, pinned/clean `engine_provenance`, and `optimizations` (`pgo_applied`, `bolt_applied`) without ever querying `rustc` or `cargo` from the current environment, and additionally requires `rustc_invocation_observed == true` with no `provenance_unverified` receipt gap (legacy receipts without observed compiler provenance remain `GAP`). Missing, incomplete, legacy, `"unknown"`, dirty, unverified, or unpinned provenance, undeclared build differences (`build_mismatch:<field>`), scenario/host mismatches, missing `p99_ns`, or identical artifact hashes remain `GAP` (exit `3`). Controlled A/B runs declare expected differences explicitly via `--allow-diff` (`toolchain`, `git_commit`, `cargo_lock_sha256`, `engine`, `rustflags`, `features`, `profile`, `target`, `optimizations`); cleanliness, pin, hash, host, scenario, and `rustc_invocation_observed`/`provenance_unverified` invariants cannot be waived. `COMPARABLE` (exit `0`) is reachable only when all required evidence is complete and verified; its scope remains `comparison_only_not_certification`, never a certification, a gain claim, a reference promotion, or a threshold change. Ratios are printed as `new/previous` and are informative only.
- **Model swap lifecycle (P18):** a `PluginState::load` that returns success is only a *request*. A request counts as `applied` when the plugin's published model identity, read back through `PluginState::save` (`params.model_hash`), equals the requested payload's SHA-256 **and differs from the identity published before the request**. A request whose requested hash already equals the published identity is rejected fail-closed with the typed diagnostic `model_swap_identity_unchanged_at_<idx>` (without any new plugin API): a read-back change cannot prove application in that case. Publication happens only after the audio thread acknowledges the restore transaction, and the harness services the host's `request_callback` with `on_main_thread` between blocks, outside the timed interval. A `request_restart` is counted and never serviced, so a swap that needs a host restart is reported as restart-pending rather than applied. Each applied swap is validated by an untimed audio probe of the newly applied model (`swap_probes_passed` / `swap_probe_failures`). That probe consumes one extra DSP quantum between measured blocks and advances model state, but its execution time is intentionally outside the latency distribution and it is not counted as a measured or transition block; the post-confirmation transition window is `swap_settle_blocks` (cabinet settle: 128 samples, at least four blocks). A block is a **transition block** while a swap is pending confirmation, plus that settle window after confirmation. Transition blocks are reported separately (`transition_blocks`, `transition_max_ns`, `transition_deadline_violations` for blocks above the full block budget). The aggregate p50/p95/p99/max still cover every measured block, so the existing gate is unchanged, and `steady_p99_ns` reports the p99 of the steady blocks alone.
- **Swap verdict:** per scenario, `swap_status` is `PASS` (every request applied, no retry), `INCONCLUSIVE` (a request still waiting for a host restart, or a drain that found it unapplied), `FAIL` (a request that timed out before the next swap or the end of the run, a failed model probe, or a transition block above the full budget), or `N/A` without swaps. `INCONCLUSIVE` and `FAIL` are non-PASS states: an unapplied swap can never be reported as a silent pass. `FAIL` makes `overall_status` `FAIL` (exit 1); `INCONCLUSIVE` makes it `INCONCLUSIVE` (exit 2). `smoke` fails when any requested swap is not confirmed applied.
- **Report:** written to `target/logs/perf-certification-report.json`; a write failure aborts with exit 1 instead of silently losing evidence.
- **Budget:** p99 block execution must stay below 85% of the audio block budget (absolute real-time overload threshold).
- **Tail Certification (p99 vs Reference):** Relative regression checks compare p99 latency against the paired reference series (with p50 retained as informative). If a reference report lacks p99 statistics (e.g. legacy report), the comparison reports `INCONCLUSIVE` rather than PASS or FAIL.
- **Benchmark Groups vs. Shipped Artifact Certification:** Criterion benchmark groups (`cargo bench --bench clap_bench`) run under `[profile.bench]` (thin LTO, `codegen-units = 1`, as declared in `Cargo.toml`) to protect development machines from memory exhaustion (OOM). Local regression tracking against versioned hardware-class contracts (`docs/perf-contract_<hardware_class>.json`, tolerance `max(base × 1.1, base + 0.05 µs / batch_factor)`) is performed via `utils/perf-contract.sh` (`nam_perf_guard contract --check|--save`), which runs all 24 canonical targets pinned in [`src/bin/nam_perf_guard_contract.rs`](../src/bin/nam_perf_guard_contract.rs) (group prefixes listed in [`benches/clap_bench.manifest`](../benches/clap_bench.manifest)) on the resolved benchmark core (`CLAP_Overhead/*` divided by `MICRO_BATCH = 64`). AVX-512 silicon running with `avx512` disabled maps to `x86_avx2_c8i` (`effective_hardware_class_for`), and dirty baselines (`git_dirty` or `engine_dirty`) are rejected as `NOT_VERIFIED` (exit `3`). See [§6.1.1](#611-versioned-performance-contracts-docsperf-contract_json) for committed contracts. Formal performance certification applies strictly to the shipped `.clap` artifact built under `[profile.dist]` (fat LTO, single CGU) and evaluated by `nam_perf_guard certify`.

### 4.4 Engine DSP vs. CLAP Plugin Boundary Differentiation

The benchmark suite differentiates between core neural math and plugin host integration overhead:

| Architectural Layer     | Core Engine (`NeuralAmpModeler-rs`)                                   | CLAP Plugin (`NAM-Plug`)                                                                                 |
|:----------------------- |:--------------------------------------------------------------------- |:-------------------------------------------------------------------------------------------------------- |
| **Measurement Target**  | Raw DSP kernels (GEMM, Conv1D, WaveNet dilations, fast activations).  | Full CLAP plugin boundary, C ABI dispatch, buffer slicing, and audio/event routing.                      |
| **Memory Topology**     | Pre-allocated, contiguous, SIMD-aligned Rust slices.                  | Raw host pointer arrays (`*const *const f32`), non-contiguous channel buffers, dynamic `AudioPorts`.     |
| **Automation & Events** | Static parameters passed directly as scalar values to DSP kernels.    | Sample-accurate event demultiplexing, sub-block slicing, parameter smoothing ramps, and MIDI CC mapping. |
| **State & Lifecycle**   | Pure stateless or stateful mathematical models executed sequentially. | Lifecycle state transitions, dynamic delay compensation (PDC), bypass crossfading, CabSim ring-out.      |
| **Thread Topology**     | Deterministic single-thread execution in controlled test harnesses.   | Main-thread parameter coalescing and GUI→RT SPSC command draining during `process()`.                    |

---

## 5. Execution Commands & Developer Workflow

> [!NOTE]
> **Host Memory Management:**
> On systems with constrained RAM, configure `CARGO_BUILD_JOBS` in your host shell profile (e.g. `~/.bashrc`) to prevent memory exhaustion during parallel codegen.

All commands must be executed from inside `./NAM-Plug/`:

### 5.1 Verification Scripts (`utils/`)

| Script                           | Scope & Operation                                                                                                                                    | Usage Context                                 |
|:-------------------------------- |:---------------------------------------------------------------------------------------------------------------------------------------------------- |:--------------------------------------------- |
| **`utils/lints.sh`**             | Static analysis (`fmt`, `check`/`clippy -D warnings` matrix, `cross_target_check`, doc, SPDX headers, policies, static RT allocations).              | Core continuous verification gate             |
| **`utils/tests-quick.sh`**       | Agile QA suite (≤ 5 min budget; `cargo test --features testing` + heap-audit lib/cabinet gate).                                                      | First line of defense (local \& pre-commit)   |
| **`utils/tests-long.sh`**        | Pre-release \& nightly audit suite (GC, teardown, RT priority/latency, Xvfb GUI). Supports `--strict`, `--artifact`, and `--only`.                   | Nightly \& release audit (operator)           |
| **`utils/perf-contract.sh`**     | Versioned Criterion performance contract (`clap_bench` 24 targets; `--check`/`--save` against `docs/perf-contract_<hardware_class>.json`).           | Operator regression verification              |
| **`utils/ab-opt-ceremony.sh`**   | A/B optimization ceremony (`plain` vs. `pgo` vs. `pgo+bolt`); flags `--runs N` (≥ 3), `--blocks N`, `--no-pgo`, `--no-bolt`, `--bench-extra 'ARGS'`. | Before a release build (see §5.4.2)           |
| **`utils/verify_rt_codegen.sh`** | Disassembly inspection of `.so` (0 `malloc`, 0 `div`/`idiv`, bounded TLS).                                                                           | Invoked by `build-release.sh` (pre/post BOLT) |
| **`utils/build-release.sh`**     | Canonical release builder and receipt certifier (`--strict`, `--package`, `--certify`, `--install` with `--certify`).                                | Official release pipeline                     |
| **`utils/mod-update.sh`**        | Manual toolchain and Cargo dependency upgrade utility (Class D).                                                                                     | Dependency maintenance                        |
| **`utils/dynamic-audit.sh`**     | Optional Class D nightly dynamic audit: Miri, ASan, TSan, and `cargo-fuzz` (`--only`, `--fuzz-seconds`).                                             | After changes touching `unsafe`/parsers/SPSC  |

#### 5.1.1 Quick Suite Lifecycle (`utils/tests-quick.sh`)

`utils/tests-quick.sh` executes two distinct phases with a runtime budget of $\le 5$ minutes, writing detailed phase logs to `target/logs/quick-<phase>.log` and concluding with a canonical `RESULT: PASS` line:

1. **Phase 1: Tests (`tests`):** Executes all non-ignored unit and integration test targets under debug assertions (`cargo test --locked --features testing --no-fail-fast`, enforcing execution of $\ge 400$ tests via `assert_ran_tests "$CUR_LOG" 400`, with baseline: x86=736 and aarch64=733). Parity with C++ NAMCore, CabSim IR, oversampling, and codegen gates run exclusively in the long audit (`artifact` phase) and `build-release.sh`.
2. **Phase 2: RT-Safety Heap Audit (`heap-audit`):** Validates zero audio-thread memory allocations via `--features testing,heap-audit --lib processor_heap_audit_test` (`target/logs/quick-heap-audit.log`, enforcing $\ge 14$ lib cases) plus the cabinet integration case `t08_3_cab_bypass_constant_latency_phase_crossfade_and_heap_audit` (`target/logs/quick-heap-audit-cabinet.log`, enforcing $\ge 1$ cabinet case), which is compiled only under `heap-audit`. Each invocation is checked independently via `assert_ran_tests` so a zero-match filter cannot be masked by the other target. Measured execution cost is ~12% of total quick execution, retaining this critical zero-allocation gate in the first-line discipline.

If Phase 1 fails, Phase 2 is not executed: the script records a typed `PHASE: heap-audit GAP blocked_by_tests` line (so `RESULT:` never claims `gaps=none` for a gate that did not run), persists the panic context in `target/logs/quick-tests-fail.log`, and `qa-summary` publishes that excerpt plus `ci-provenance.log` in the step summary.

#### 5.1.2 Long Audit Lifecycle (`utils/tests-long.sh`)

The long suite uses the canonical phase names below; `utils/tests-long.sh --help` prints the same table. Each phase writes `target/logs/long-<name>.log`, and the typed receipt is staged at `target/logs/long-audit-receipt.<NAM_RUN_ID>.partial.jsonl` then published atomically as `target/logs/long-audit-receipt.jsonl` only after `summary`+`validate` succeed on a full run (with `phase_ids` `phase1`–`phase6` kept as the receipt contract). Timeouts per command are calibrated to $\approx 2\times$ observed $p_{100}$ (overridable via `NAM_PHASE_TIMEOUT_S`):

| Receipt `phase_id` | Canonical phase | Command, Invariant & Timeout                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Log                               |
|:------------------ |:--------------- |:----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |:--------------------------------- |
| `phase1`           | `catch-all`     | `cargo build --locked --profile release-nolto --features testing --lib` and `cargo test --locked --profile release-nolto --features testing --no-run --lib --bins --tests` first under 1200s build guards (outside `NAM_PHASE_TIMEOUT_S`), then `CLAP_PLUGIN_UNDER_TEST="$CARGO_TARGET_DIR/release-nolto/libnam_plug.so"` `cargo test --locked --profile release-nolto --features testing --no-fail-fast --lib --bins --tests` (auto-wrapped in `xvfb-run` when headless; execution timeout 300s; the receipt records the phase verdict without a `--tests-executed` count). Only non-ignored tests run; every `#[ignore]` suite has a dedicated phase (`artifact`, `perf`, `gui`, `heap-audit`, `rt-heap`), so nothing is orphaned and the build no longer consumes the test timeout.                                                                                                                                                                                                                                                                                                                                                                                                                      | `target/logs/long-catch-all.log`  |
| `phase3`           | `artifact`      | Parity and CabSim tests executed with `--exact` against a freshly built neutral release `--lib` `.so` (`target/neutral-artifact/release/libnam_plug.so`, built under a 1200s build guard) or `target/dist/nam_plug.clap` with `--artifact`, pre-compiling `--test clap` under a 1200s build guard before `run_named` (timeout 400s; 19 subcases with oracle, 3 without). Oracle-backed parity (`test_clap_parity_multi_rate`, `test_clap_parity_oversample`, `test_clap_parity_asymmetric_stereo`) runs only when `NAM_CORE_RENDER_BIN` or a `build/namcore_render/...` render binary is executable — then `NAM_REQUIRE_CPP_ORACLE=1` is exported under `--strict`; otherwise the phase records the typed `clap_parity:missing_cpp_oracle` GAP but still runs the oracle-free CabSim tests (`test_clap_parity_cabsim`, `test_cabsim_ir_changes_audio_release_artifact`), so `--strict` fails cleanly on the GAP instead of a contradictory `rc=101` panic. Each invocation writes `target/logs/long-artifact-<name>.log` validated with `ran_tests`; isolated `clap-validator` gate verifies exact version, full `list tests --json` catalog, and absolute artifact path (typed `artifact:clap_validator_missing` GAP if uninstalled). On failure, `close_phase` prints the last 40 log lines to stderr.                                                      | `target/logs/long-artifact.log`   |
| `phase4`           | `perf`          | Pre-builds `nam_perf_guard` under a 600s build guard, selects and validates the paired reference in Rust via `nam_perf_guard select-reference` (promoting a valid `perf-certification-report.json` or capturing a paired series on exit `3`), then executes `nam_perf_guard certify --clap target/dist/nam_plug.clap --reference <paired-series> --out target/logs/perf-certification-report.json` (timeout 120s; worst command $p_{100} \approx 30$s); reuses `--features testing`; requires `--artifact`. Enforces `PluginState` for model scenarios, `ProcessStatus::Continue` validation (`process_error`/`status_rejected`), non-timed model activation probe, and mandatory `clap_artifact_sha256` identity in `--reference`, recording `perf:reference_missing` (GAP) if `select-reference` still returns exit `3` after capture.                                                                                                                                                                                                                                                                                                                                                                    | `target/logs/long-perf.log`       |
| `phase2`           | `gui`           | Pre-builds `--features testing,gui-x11 --profile release-nolto --lib --no-run`, then executes individual named tests with `--exact` under `xvfb-run` via `run_named` (timeout 300s; 6 tests; worst command $p_{100} \approx 1.3$s warm); each invocation writes `target/logs/long-gui-<name>.log` validated with `ran_tests`; emits `gui:xvfb_not_found` when `xvfb-run` is absent.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `target/logs/long-gui.log`        |
| `phase5`           | `heap-audit`    | Deterministic GC swap/destroy, off-RT teardown, RT-priority stress, cabinet zero-allocation (`t08_3_cab_bypass_constant_latency_phase_crossfade_and_heap_audit`), TLS heap-stability soak tests, the musical gate RT zero-allocation proof (`t05_musical_gate_rt_zero_alloc_proof`), and the swap-handler drain zero-allocation gate (`test_swap_handler_drain_zero_alloc`) under `--features testing,heap-audit --profile release-nolto` (timeout 500s; worst command $p_{100} \approx 215$s). Each filter executes via `run_heap_test` writing a sublog `long-heap-<test>.log` verified with `ran_tests` fail-closed. The receipt sums the passed-test count parsed from each multi-test log and adds one per exact ignored invocation; `prop_gc_swap_idempotence` adds 1 plus its reported `HEAP_PROPTEST_CASES=500` budget under `--nocapture`, credited only when the invocation passes, since proptest reports success only after every case ran. The receipt does not count cases independently: a missing line counts zero proptest cases and records the typed GAP `heap:proptest_cases_unreported`, never a hard-coded constant. This phase never measures time thresholds, so it is hosted-safe. | `target/logs/long-heap-audit.log` |
| `phase6`           | `rt-heap`       | Operator-only time-threshold certification (`test_structural_burst_p99_within_contract`, `processor_drain_latency_test` [automation burst p50=214ns / p99=279ns < 1.0µs; scalar saturation p50=2,501ns / p99=2,630ns < 13.3µs], `test_reset_wall_clock_time_within_contract`, `measure_non_finite_containment_callback_distribution`) under `--features testing,heap-audit --profile release-nolto` on a pinned core; never selected by the hosted workflow because hosted runners are not a comparable speed gate. The receipt counts five subcases: `processor_drain_latency_test` contributes its two parsed tests and the other three invocations contribute one each.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `target/logs/long-rt-heap.log`    |

Dedicated suites are selected by Cargo features instead of a shell skip list: the six `gui_x11_*` tests require `gui-x11`, and the micro-latency/timing tests (`processor_drain_latency_test`, `test_reset_wall_clock_time_within_contract`, `test_structural_burst_p99_within_contract`, `measure_non_finite_containment_callback_distribution`) require `heap-audit`. The catch-all phase compiles neither feature and never passes `--include-ignored`, so it cannot run them without a display or pinned core; the dedicated phases enable the corresponding feature explicitly and own every `#[ignore]` target. Time-threshold tests belong exclusively to `rt-heap` (operator-only); `heap-audit` contains only deterministic, hosted-safe cases.

`--only <name>[,<name>]` (or `--only=<name>[,<name>]`) accepts only canonical non-empty phase names (missing, empty, or blank-component arguments fail before `lib_init` and before `sudo` with exit code `2`). Unselected phases are still appended to the receipt as `NOT_RUN` (with typed GAP), and `target/long` is preserved for iterative reruns (it is removed only when `CARGO_TARGET_DIR=target/long` is explicitly set and `--only` is absent; the canonical `target` directory is never removed). A partial run keeps its run-scoped staging receipt `target/logs/long-audit-receipt.<NAM_RUN_ID>.partial.jsonl`, emits `PHASE: phase-selection PASS only-subset:<phase>+<phase>`, records `scope=partial` in the summary and carrier (without counting as a GAP), and never deletes or replaces `target/logs/long-audit-receipt.jsonl` from a previous full run; a failed full run likewise keeps only its `.partial` for diagnosis. `target/dist`, logs and receipts are never removed. Certification (`utils/build-release.sh --certify`) strictly rejects partial scope. `RESULT:` lists are always comma-separated with no spaces (`fails=a,b gaps=c scope=partial`), matching the typed carrier.

**Absolute gain observability:** the parity matrix normalizes the comparison with the model's loudness calibration (`input_mult_adj`, `output_mult_adj`). To keep a gain or metadata regression visible, every matrix row logs `Absolute gain: oracle_rms=… artifact_rms=… ratio=±… dB` alongside both multipliers. The ratio is diagnostic only; the ESR/SNR gates are unchanged (measured cross-implementation floor above).

**Receipt test cardinality:** the downstream long script passes `append --tests-executed` explicitly, declaring subcases that a single Cargo invocation hides: the parity matrix contributes 12 (4 fixtures × 3 rates), oversampling contributes 2, asymmetric stereo parity contributes 2, and the GC property soak contributes its configured budget of 500 proptest cases, credited only when that invocation passes; every other invocation contributes 1. The receipt therefore states configured-and-completed units, not an independent per-case count. The engine log parser is not modified.

### 5.2 Direct Cargo Commands

```bash
# 1. Type check tests and benchmarks
cargo check --tests --benches --features testing

# 2. Run standard unit and integration tests
cargo test --features testing

# 3. Run allocation audit RT-safety tests
cargo test --features testing,heap-audit --lib processor_heap_audit_test
cargo test --features testing,heap-audit --test cabinet_slot_and_bypass_test t08_3_cab_bypass_constant_latency_phase_crossfade_and_heap_audit

# 4. Run property-based tests
cargo test --features testing --test clap_e2_proptest

# 5. Run Criterion benchmarks
cargo bench --features testing --bench clap_bench

# 6. Run CLAP × NAMCore parity oracle directly
NAM_REQUIRE_CPP_ORACLE=1 cargo test --features testing --release --test clap \
    test_clap_parity_multi_rate -- --ignored --nocapture
```

### 5.3 Isolated CI/CD Parity Oracle Resolution

When running in an isolated environment without a sibling checkout of `NeuralAmpModeler-rs`, the parity oracle resolves the NAMCore C++ render binary in the following priority order:

1. `NAM_CORE_RENDER_BIN` environment variable (authoritative contract). When set, it is used exclusively: an explicit value that does not point at a file fails closed in every mode — it never falls back to a discovered binary.
2. Local build directory: `build/namcore_render`.
3. Linked library path: `neural_amp_modeler_rs::testing::fixtures::render_bin_path()`.
4. Workspace sibling checkout: `../NeuralAmpModeler-rs/build/namcore_render`.

Each oracle run prints `ORACLE_SOURCE[cpp]=<source> path=<path>` (one of `env-override`, `repo-local-build`, `engine-fixture`, `sibling-build`) and `ORACLE_SHA256[cpp]=<hash>` to the log. The hash identifies the executed bytes; it is not, by itself, an attestation of provenance — the source tag is. A renderer that exists but fails its probe is a hard failure (present-but-broken renderer), distinct from a missing renderer (typed `SKIP_CAPABILITY` gap, which `--strict` escalates).

For standalone CI/CD:

```bash
export NAM_CORE_RENDER_BIN=/opt/namcore/build/namcore_render/tools/render
export NAM_FIXTURES_DIR=/opt/namcore/models
NAM_REQUIRE_CPP_ORACLE=1 cargo test --features testing --release --test clap \
    test_clap_parity_multi_rate -- --ignored --nocapture
```

#### 5.3.1 Hosted CI Jobs and Engine Source

- **`ci.yml`:** lints and quick run as separate jobs (`x86_64-linux-lints`, `x86_64-linux-quick`, `linux-arm64-lints`, `linux-arm64-quick`) plus `msrv` (which checks `--workspace --locked --all-targets --all-features`), so a lint failure cannot hide the functional suite. Both the x86_64 and ARM64 quick jobs are blocking; the ARM64 quick job runs natively and is no longer `continue-on-error`. `x86_64-linux-quick` installs the pinned `clap-validator` archive (verified with `sha256sum -c` and exact `--version`) so `utils/tests-quick.sh` validates the compiled debug `libnam_plug.so` on every PR; `linux-arm64-quick` does not build `clap-validator` from source yet and records the typed `clap_validator:missing` GAP (while `long.yml` builds it from source). Sibling checkout ref is pinned deterministically via [`variables.env`](../variables.env) (`ENGINE_COMMIT`) and every job verifies the checked-out SHA through `./.github/actions/engine-checkout`. Each job, including `msrv`, writes `target/logs/ci-provenance.log` recording package version, git SHA, compiled engine provenance resolved from `Cargo.lock` (`engine_type`, `engine_version`, `engine_checksum`) and auxiliary sibling engine status (`auxiliary_engine`), uploading `target/logs/**` with `if: always()`. The MSRV job sets `RUSTUP_TOOLCHAIN=1.99.0` so the repository's `rust-toolchain.toml` cannot silently select stable. Its cargo-check step uses the canonical `utils/_lib.sh` lifecycle (`lib_init`, `run_step`, `finish`), so the five-column `target/logs/msrv-status.tsv` carrier (`msrv`, verdict, gaps, fails, `scope=full`) and the single `RESULT:` line are produced by the same code path as every other discipline. Every `Load environment variables` step also fails closed if `ENGINE_COMMIT` is empty after sourcing [`variables.env`](../variables.env), preventing `actions/checkout` from silently falling back to a branch head; provenance steps resolve the sibling through `$GITHUB_WORKSPACE/NeuralAmpModeler-rs` instead of a relative path.
- **Engine Provenance & Sibling Checkout:** `Cargo.toml` resolves `NeuralAmpModeler-rs = "5.0.0"` from crates.io, so ordinary builds and quick tests do not depend on `[patch.crates-io]`. Only `fuzz/Cargo.toml` still patches `../../NeuralAmpModeler-rs`, and optional local C++ oracle provisioning uses the sibling checkout. `variables.env` records the engine revision expected by release tooling; check `Cargo.lock` and the sibling checkout (when used) when interpreting results.
- **`long.yml`:** zero-input workflow triggered only manually via `workflow_dispatch`: the GitHub "Run workflow" button always uses the single recommended configuration. The `long-qa` job is a two-leg matrix that runs the identical hosted-safe suite in parallel on the Linux platforms supported by the quick CI: `x86_64-linux` (`ubuntu-26.04`, x86-64-v3) and `linux-arm64` (`ubuntu-26.04-arm`, aarch64). `fail-fast` is disabled, so each leg reports its own verdict and receipt (`long-logs-receipts-<leg>` artifacts). `timeout-minutes: 120` per leg. Hosted runs select the fixed `--only catch-all,artifact,gui,heap-audit`; the `perf` and `rt-heap` timing phases are never selected because a hosted runner is not a comparable speed gate (`heap-audit` is deterministic and therefore hosted-safe). The hosted build is never strict; the operator release chain owns `--strict`. The runner provisions `clap-validator` (pinned via `variables.env`) and the C++ parity oracle (by running `utils/setup-third-party.sh` and `utils/ensure_namcore_render.sh` inside the `NeuralAmpModeler-rs` checkout and exporting `NAM_CORE_RENDER_BIN`), so the `artifact` phase executes the full CLAP × NAMCore matrix without GAPs. On `x86_64-linux` the archive is verified with `sha256sum -c` before extraction. Upstream publishes no Linux aarch64 `clap-validator` asset, so the `linux-arm64` leg compiles the pinned revision `CLAP_VALIDATOR_SOURCE_COMMIT` with `cargo install --locked`. Receipt and log upload enforces `if-no-files-found: error`. After the long QA phase, a dedicated `Benchmark & perf-guard smoke (functional, non-RT)` step runs `cargo bench --locked --features testing --bench clap_bench -- --test`, `cargo bench --locked --features testing --bench multichannel_clap -- --test`, builds `nam_perf_guard` in release mode, and runs `nam_perf_guard smoke --clap target/dist/nam_plug.clap`, proving the distributed artifact loads and every scenario's probes/`process()` calls execute without asserting any latency statistic on the shared runner. Certification and certification rehearsal are not performed in this workflow; the operator runs `build-release.sh --certify` on the isolated host. `clap-validator` is pinned by URL and SHA-256 in [`variables.env`](../variables.env). In the same workflow, the `dynamic-audit` job runs four parallel `ubuntu-26.04` legs (`fail-fast: false`, floating `nightly` with `miri,rust-src`, segregated `Swatinem/rust-cache` via `shared-key: dynamic-<phase>`): `miri` (`timeout-minutes: 45`), `asan` (`timeout-minutes: 45`, with `xvfb`), `tsan` (`timeout-minutes: 45`, with `xvfb`), and `fuzz` (`--only fuzz --fuzz-seconds 60`, `timeout-minutes: 30`, installing `cargo-fuzz` `0.13.2` via `cargo install --locked`). Each leg publishes `qa-summary` and uploads `target/logs/**` (`dynamic-audit-logs-<phase>`); on failure, `fuzz` also uploads `fuzz/artifacts/**` (`if-no-files-found: ignore`).
- **Fidelity & Parity Ownership:** `docs/quality-contract_x86_zen3_laptop.json` and `utils/quality-dashboard.sh` live in the upstream engine repository (`NeuralAmpModeler-rs`), not in `NAM-Plug`. Downstream fidelity is proven by the parity suites executed in `utils/tests-long.sh` (`catch-all` and `artifact` phases), which compare `f32` against the in-process `f64` oracle and, when `NAM_CORE_RENDER_BIN` is provisioned, against the C++ `NAMCore` oracle. `--strict` (which promotes GAPs to failures) is reserved for the operator's calibrated host; on the hosted runner the PGO/BOLT build remains the canonical artifact, while timing-sensitive phases stay typed GAPs rather than false failures.

### 5.4 Release Architecture & Verification Gates (`build-release.sh` & `plug_long_receipt certify`)

Production builds compile the **`dist`** profile (inherits `release`, PGO + optional BOLT, stripped, `panic = "unwind"`) into the canonical artifact directory `target/dist/nam_plug.clap`. Certification is decoupled from compilation and enforced via strongly typed receipts verified by the `plug_long_receipt certify` Rust binary.

#### The Three-Step Decoupled Release Chain

The canonical release workflow strictly decouples artifact compilation, long-audit stress testing, and final certification:

```text
[Step 0: Ceremony] utils/ab-opt-ceremony.sh --runs 3
                   -> target/logs/ab-opt-ceremony-receipt.json (empirical PGO / BOLT / PLAIN verdict)

[Step 1: Build]    utils/build-release.sh --strict [--package]
                   -> target/dist/nam_plug.clap (.sha256)
                   -> target/dist/build-receipt.json (preliminary build provenance)

[Step 2: Audit]    utils/tests-long.sh --strict --artifact
                   -> target/logs/long-audit-receipt.jsonl (stamps target/dist/nam_plug.clap SHA)

[Step 3: Certify]  utils/build-release.sh --strict --certify [--install]
                   -> Invokes plug_long_receipt certify (no artifact recompilation)
                   -> target/dist/release-receipt.json (authoritative CERTIFIED status)
                   -> with --install, only after CERTIFIED: plug_long_receipt verify-release,
                      atomic copy to ~/.clap/nam_plug.clap, Flatpak bundle if declared
```

| Step / Action                | Script & Command                                        | Role & Guarantees                                                                                                                                                                                                                                                                                                                                                              |
|:---------------------------- |:------------------------------------------------------- |:------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **0. A/B Ceremony**          | `utils/ab-opt-ceremony.sh --runs 3`                     | Benchmarks `plain`, `pgo`, and `pgo+bolt` across `wavenet_a1`, `wavenet_a2`, and `lstm` on an isolated core, emitting `target/logs/ab-opt-ceremony-receipt.json`.                                                                                                                                                                                                              |
| **1. Canonical Build**       | `utils/build-release.sh --strict [--package]`           | Compiles `target/dist/nam_plug.clap` according to the ceremony verdict (`PGO+BOLT`, `PGO-ONLY`, or `UNOPTIMIZED` → `fallback_plain`). `--package` generates the distribution tarball and dual-stack Flatpak bundles (`26.08` canonical + `25.08` compatibility, tracked via `flatpak_path` and `flatpak_compat_path`). Emits `target/dist/build-receipt.json`. Never installs. |
| **2. Artifact Stress Audit** | `utils/tests-long.sh --strict --artifact`               | Executes the pre-release stress suite across all six phases; the `artifact` phase loads `target/dist/nam_plug.clap` via `dlopen` and the `perf` phase certifies it (the other phases exercise the library/harness). Records results in `target/logs/long-audit-receipt.jsonl`. During `build-release.sh`, `deliver_artifact` verifies log writability up front, snapshots both prior `nam_plug.clap` and `nam_plug.clap.sha256`, verifies both promoted files, and rolls back both on normal failure (two renames are not a single crash-atomic transaction).                                                                                                 |
| **3. Final Certification**   | `utils/build-release.sh --strict --certify [--install]` | Validates cryptographic identity and release gates across receipts without recompilation. Emits final `target/dist/release-receipt.json`. `--install` (valid only with `--certify`) installs the verified artifact to `~/.clap/` and declared dual-stack Flatpak bundles after `certify PASS`, emitting `PHASE: install_artifact PASS`.                                        |

#### Five Mandatory Release Gates

1. **Symbol & SONAME Validation:** Verifies export table hygiene.
2. **External `clap-validator`:** Validates protocol conformance against the distributed binary.
3. **NAMCore Float Parity:** Selected multi-rate and oversampling comparisons use the C++ Core oracle; the CabSim convolution comparison uses an independent direct FIR, not the C++ plugin.
4. **CabSim IR Artifact Test:** Confirms impulse responses alter output audio as expected.
5. **Performance Certification:** Invokes `nam_perf_guard certify` with affinity applied and verified in-process, a paired reference series, and no `environment_degraded` reason; p99 execution must stay below **85% of the audio block budget**.

- **`build-receipt.json` Schema, Audited Environment & Gap Reconciliation:** Before compiling any artifact, `utils/build-release.sh` runs `plug_long_receipt build-env-audit` to reject conflicting `CARGO_ENCODED_RUSTFLAGS`, unprovable compiler/cache wrappers (`RUSTC_WRAPPER`, `RUSTC_WORKSPACE_WRAPPER`, `CARGO_BUILD_RUSTC_*WRAPPER`, config `rustc-wrapper`/`rustc-workspace-wrapper`), `CARGO_TARGET_*_{RUSTFLAGS,LINKER}`, `RUSTC_BOOTSTRAP`, unexpected `CARGO_PROFILE_{DIST,RELEASE}_*` overrides (only `CARGO_PROFILE_DIST_STRIP=false` is permitted), and unparseable/external Cargo configuration overrides, while resolving the effective compiler (`RUSTC` > `CARGO_BUILD_RUSTC` > config `build.rustc` > `PATH`) and target (`CARGO_BUILD_TARGET` > config `build.target` > compiler `host:`). The `compile_clap` phase runs through `plug_long_receipt capture-compile`, which wraps workspace `rustc` invocations and parses Cargo's `--message-format=json` `compiler-artifact` event to record the exact compiler path (`rustc_path`), `rustc -Vv`, `cargo -Vv`, target, profile, features, non-volatile `-C` flags, and pre-BOLT `.so` SHA-256 (`rustc_invocation_observed: true`). Cache reuse (`fresh: true`) or any unobserved/mismatched invocation leaves toolchain fields unrecorded and emits `provenance_unverified:*` (failing under `--strict`, and blocking `COMPARABLE` in `nam_perf_guard compare`). `build-release.sh` uses `plug_long_receipt build-status --receipt target/dist/build-receipt.json --run-id $NAM_RUN_ID` to strictly validate schema conformance (`serde(deny_unknown_fields)`), verify `run_id` matching, and reconcile any multiline gaps into the build carrier fail-closed. Associating a receipt with artifact hashes detects accidental drift and legacy gaps; it is not cryptographic attestation or tamper-proofing.
- **Certified Artifact Identity:** The certification process (`build-release.sh --certify`) never recompiles after the long audit. The typed Rust certifier (`plug_long_receipt certify`) strictly enforces cryptographic parity across the artifact chain:

```text
sha256(long-audit receipt) == sha256(build receipt) == sha256(target/dist/nam_plug.clap)
```

Any divergence aborts immediately with a diagnostic error instead of rebuilding silently. The reused codegen/PGO evidence must match the preliminary `target/dist/build-receipt.json`: the PGO log and workload receipt are bound by SHA, and the source must match the certified checkout (`provenance.git_commit == HEAD`, `git_dirty == false`, plus `Cargo.lock`, `rustc` and engine provenance), ensuring that an artifact built from commit A or a dirty tree cannot be certified as commit B.

#### 5.4.2 A/B Optimization Ceremony & LLVM-BOLT Promotion Policy

The A/B optimization ceremony (`utils/ab-opt-ceremony.sh` and `plug_ab_opt compare`) evaluates DSP cycles across canonical topologies (`wavenet_a1`, `wavenet_a2`, `lstm`) over at least 3 measured runs. The promotion rule operates on median `p99` cycles per topology with an explicit 1.0% margin (`PROMOTION_MARGIN_PCT = 1.0%`):

- **`PGO-ONLY`**: Satisfied when **at least one** topology $t$ meets the margin with no regression beyond tolerance on the remaining topologies (implemented in `src/receipt/ab_opt/decision.rs`):
  $$\text{median}(p99_{\text{pgo}}[t]) \le \text{median}(p99_{\text{plain}}[t]) \times (1 - 0.010)$$
- **`PGO+BOLT`**: Satisfied when `PGO-ONLY` holds **and at least one** topology $t$ meets the BOLT margin with no regression beyond tolerance on the remaining topologies:
  $$\text{median}(p99_{\text{bolt}}[t]) \le \text{median}(p99_{\text{pgo}}[t]) \times (1 - 0.010)$$

##### Hardware LBR Requirements and Profiling Integrity

LLVM BOLT requires hardware branch sampling via Intel Last Branch Records (LBR, `perf record -j any,u` or `-b`).

- **Intel Hardware**: LBR captures exact basic-block branch transitions, enabling accurate profile-guided basic block layout.
- **AMD Hardware (Zen 1–4) & Virtualization**: Hardware LBR is unavailable (`perf record -j any,u` fails with `not supported`). In fallback sampling mode (`cycles:u`), perf cannot trace branch history, causing LLVM BOLT to operate with control-flow graph (CFG) discontinuity.
- **Automated Guard**: `ab-opt-ceremony.sh` actively probes for LBR support (`perf record -e cycles:u -j any,u -F 99 -o /dev/null -- true`). When hardware LBR is unavailable or capture fails, the ceremony falls back to `llvm-bolt -instrument` with `merge-fdata` when available; when `merge-fdata` is also unavailable it bypasses BOLT and emits gap `bolt_lbr_unsupported` (or `bolt_skipped` when `llvm-bolt` itself is missing).

##### Promotion Fallback Invariants & Measured Ceremony Baseline

1. `build-release.sh` detects `PGO+BOLT`, `PGO-ONLY`, or `UNOPTIMIZED` automatically via `plug_long_receipt ceremony-proof`.
2. **`PGO-ONLY` Fallback**: When `PGO-ONLY` is proven ($\ge 1.0\%$ win across all topologies) but BOLT does not beat PGO by $\ge 1.0\%$ (`verdict_reason=bolt_margin_not_met`) or LBR is absent: `build-release.sh` sets `bolt_status=not_proven` and `bolt_proof=fallback_pgo_only` in the build receipt, promoting the PGO-optimized binary.
3. **`PLAIN-ONLY` Fallback (`UNOPTIMIZED`)**: When PGO does not beat the plain release build by $\ge 1.0\%$ across all three topologies (`verdict=UNOPTIMIZED`, `verdict_reason=pgo_margin_not_met`), `build-release.sh` skips PGO/BOLT and promotes the deterministic plain release artifact (`bolt_status=not_proven`, `bolt_proof=fallback_plain`, `pgo_status=skipped_unproven`, `unproven_claims=["pgo_win", "bolt_win"]`).
4. **Fail-Closed BOLT Policy**: An applied BOLT binary (`bolt_status == "applied"`) without a valid ceremony receipt records a typed GAP (`bolt_not_proven`) and is strictly rejected under `--strict`. `release-ceremony` (`evaluate_certification`) strictly rejects `unverified` BOLT builds and dirty checkouts.

Measured A/B optimization ceremony baseline on isolated core 8 (AMD Ryzen 7 5700U, `performance` governor, 64-sample block @ 48 kHz, 3 runs):

| Topology     | Plain Median `p99` (cycles / µs) | PGO Median `p99` (cycles / µs) | $\Delta$ PGO vs. Plain | Promotion Gate ($\le -1.0\%$) |
|:------------ |:-------------------------------- |:------------------------------ |:---------------------- |:----------------------------- |
| `wavenet_a1` | 315,900 cyc (~175.9 µs)          | 315,162 cyc (~175.5 µs)        | `-0.23%`               | Not met (within 1.0% margin)  |
| `wavenet_a2` | 191,700 cyc (~106.7 µs)          | 190,764 cyc (~106.1 µs)        | `-0.49%`               | Not met (within 1.0% margin)  |
| `lstm`       | 50,130 cyc (~27.9 µs)            | 47,052 cyc (~26.2 µs)          | `-6.14%`               | Met ($\ge 1.0\%$ improvement) |

Because `wavenet_a1` and `wavenet_a2` are compute-bound inside hand-unrolled AVX2/FMA SIMD kernels (`sum0..sum3`), PGO yields `< 0.5%` delta and hardware LBR is unavailable on AMD Zen (falling back to instrumentation when `merge-fdata` is present, otherwise `bolt_lbr_unsupported`), resulting in `VERDICT: UNOPTIMIZED` (`fallback_plain`).

#### 5.4.3 Measurement Host vs. Measurement Noise

`nam_perf_guard` applies in-process real-time hardening (`mlockall(MCL_CURRENT | MCL_FUTURE)`, 64 KiB stack prefaulting, `SCHED_FIFO` priority 80 promotion, and `sched_setaffinity` to the isolated benchmark core) before sampling, and reports two independent properties of a run:

| Field                                                   | Meaning                                                                                                                                                                                                                                                                                            | Effect on the gate                                                                                                                                                                                                                                                                                                                        |
|:------------------------------------------------------- |:-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |:----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `environment_stable`                                    | Coefficient of variation ≤ 1.2 across the sampled series (noise/thermal).                                                                                                                                                                                                                          | `false` ⇒ `INCONCLUSIVE` (exit `2`).                                                                                                                                                                                                                                                                                                      |
| `environment_degraded` + `environment_degraded_reasons` | The host was not the isolated-core policy (no `isolcpus`/`nohz_full`, shared effective IRQ affinity, non-RT scheduling, non-`performance` governor, affinity not applied/observed on the selected core).                                                                                           | `true` ⇒ `INCONCLUSIVE` (exit `2`); certification is blocked.                                                                                                                                                                                                                                                                             |
| paired reference series                                 | `--reference` report supplied to `nam_perf_guard certify` (must carry `clap_artifact_sha256 == artifact_sha256`). Validates p99 latency against `--p99-ratio-max` (default 1.25) or within `--p99-noise-floor-us` (default 25.0 µs) to prevent false positives from microsecond-level host jitter. | Absent ⇒ `INCONCLUSIVE` (exit `2`); missing/mismatched SHA-256 ⇒ fatal error (`reference_identity_missing`/`reference_identity_mismatch`, exit `1`). `tests-long.sh` promotes matching `perf-certification-report.json` or captures a paired series on first run for that SHA-256, emitting `perf:reference_missing` GAP if still absent. |

The receipt mirrors both fields under `performance_certification`, and the pipeline prints `[DEGRADED HOST]` with the typed reasons. Reasons are stable tokens such as `bench_core_not_isolated:<N>`, `irq_isolation_shared:<N>:<count>` (evaluated against kernel `effective_affinity_list` so managed multi-queue PCI-MSIX masks that route away from the isolated core do not false-positive), `sched_policy_not_realtime:SCHED_OTHER`, `governor_not_performance:powersave`, `governor_unknown`, `affinity_apply_failed:<detail>`, `affinity_observed_mismatch:<requested>:<observed>`. Fail-closed scenario/reference abort tokens are `fixture_missing`, `fixture_hash_failed`, `state_extension_missing`, `state_load_failed`, `process_error`, `status_rejected`, `probe_non_finite_output`, `probe_passthrough_mismatch`, `probe_activation_failed`, `probe_stereo_collapse`, `model_swap_identity_unchanged_at_<idx>`, `reference_identity_missing`, and `reference_identity_mismatch`. A degraded host blocks certification instead of promoting the run to `PASS`.

`perf-certification-report.json` is written to `target/logs/` and uses `schema_version: "1.5"` with the optional `run_id`, the requested/applied/observed affinity fields and an ISO-8601 `timestamp_utc` (`YYYY-MM-DDTHH:MM:SSZ`), like the release receipt, so reports sort chronologically as text.

#### 5.4.4 External `clap-validator` Skips

Gate 2 runs `clap-validator validate --json` during the `artifact` phase (`phase3`) of `utils/tests-long.sh` and, when `clap-validator` is installed locally (no download; otherwise records typed GAP `clap_validator:missing`), during the `clap-validator` phase of `utils/tests-quick.sh`. Execution unsets `CLAP_VALIDATOR_CONFIG`, isolates `HOME` and working directory inside a temporary directory (preventing ancestral `clap-validator.toml` overrides), and passes the absolute artifact path. Version output (`--version`), test catalog (`list tests --json`), and validation report (`validate --json`) are stored in `target/logs/{long-artifact,quick}-clap-validator*` and judged by `plug_long_receipt validate-clap-validator` (typed parse, fail-closed), which logs the version and artifact SHA-256.

Policy (`src/receipt/clap_validator.rs`):

- `--version` output must match `CLAP_VALIDATOR_VERSION` from `variables.env` exactly;
- every `(category, test_id)` reported by `list tests --json` from the same binary must appear exactly once (missing, duplicate, or unknown entries reject the run — no hardcoded total count);
- every case must reference the exact absolute artifact path exercised;
- `failed`, `crashed` or `warning` case ⇒ rejected (`warnings == 0`, `failed == 0`);
- `skipped` case only when its `(category, test_id)` is in `CLAP_VALIDATOR_SKIP_ALLOWLIST`; any other skip ⇒ rejected;
- malformed JSON, an unknown category, a case without exactly one test reference, an empty catalog, or an empty report ⇒ rejected.

Note: `clap-validator validate` exercises the default instance (no model loaded) for most audio/parameter/state cases; it validates CLAP protocol conformance and ABI hygiene, not neural inference accuracy.

Intentional skips are explicit evidence, not silence. The reference artifact with `clap-validator 0.4.1` executes 44 tests (`39 passed, 0 failed, 0 warnings, 5 skipped`): 2 64-bit float audio skips (`process-audio-double-out-of-place`, `process-audio-double-in-place`) and 3 `note-ports` skips (`process-note-out-of-place-basic`, `process-note-inconsistent`, `process-note-wildcard`). A green run with skips is never presented as a zero-skip run.

#### 5.4.5 Long-Audit Artifact Exercise Coverage

`utils/tests-long.sh` stamps every receipt line with `artifact_exercised`. With `--artifact`, the `artifact` phase (`phase3`) loads `target/dist/nam_plug.clap` via `dlopen` and the `perf` phase (`phase4`) certifies that same file, so both record `true`; `catch-all` (`phase1`), `gui` (`phase2`), `heap-audit` (`phase5`) and `rt-heap` (`phase6`) run library/harness tests and record `false`. Without `--artifact`, `phase3` builds and loads a neutral `--lib` release `.so` (`target/neutral-artifact/release/libnam_plug.so`), stamping that binary's path/SHA-256 and `artifact_exercised=true` when the phase passes (while `perf` records `SKIP_CAPABILITY` with GAP `perf:requires_artifact`). The certifier summarizes `--artifact` coverage in the release receipt:

```json
"artifacts": {
  "long_audit_artifact_exercised": true,
  "long_audit_phases_exercising_artifact": ["phase3", "phase4"],
  "long_audit_phases_not_exercising_artifact": ["phase1", "phase2", "phase5", "phase6"]
}
```

This prevents "15 tests passed" from being read as "15 tests ran against the shipped shared object". Expanding dlopen coverage is a future epic, not a certificate requirement.

---

### 5.5 Deterministic Benchmark Execution & CPU Core Isolation (`NAM_BENCH_CORE`)

Criterion measurements are developer diagnostics; scheduler activity, frequency scaling, and interrupts can distort local comparisons. Functional smoke checks can run under memory-containment cgroups, whereas performance comparisons must run directly on the operator's isolated CPU without memory-throttling wrappers.

```bash
: "${NAM_BENCH_CORE:?Set this to an operator-selected isolated CPU ID}"
taskset -c "$NAM_BENCH_CORE" cargo bench --locked --features testing --bench clap_bench
```

The CPU ID is selected for the current machine and is not hard-coded in repository commands. The official `nam_perf_guard certify` gate resolves and applies its own affinity policy; plain Criterion does not consume `NAM_BENCH_CORE` or pin itself.

---

### 5.6 GUI Testing & Headless Verification (`xvfb-run`)

`NAM-Plug` tests the CLAP GUI extension (`PluginGui`), including embedded X11 window negotiation:

- **Interactive Desktop:** Tests run directly against the active X11 display (`DISPLAY=:0`), asserting strict XEmbed parentage.

- **Headless CI:** When `DISPLAY` is unset, GUI tests verify that `create(X11 embedded)` fails closed honestly without leaking resources.

- **Virtual Framebuffer:** The six GUI tests are executed individually in the long suite's `gui` phase with `--exact` via `run_named` under `env -u WAYLAND_DISPLAY xvfb-run -a -e "$LOG_DIR/long-gui-xvfb.log" --server-args="-screen 0 1280x800x24"` (isolating X11 from Wayland sessions and capturing Xvfb diagnostics), verifying `ran_tests` on each per-invocation log `long-gui-<name>.log`:

  ```bash
  env -u WAYLAND_DISPLAY xvfb-run -a -e target/logs/long-gui-xvfb.log --server-args="-screen 0 1280x800x24" \
    cargo test --features testing,gui-x11 --profile release-nolto --lib <exact_test_id> -- --ignored --exact
  ```

  The tests are `gui_x11_embedded_open_close_cycles_no_leak`, `gui_x11_lifecycle_embedded_set_parent_honest`, `gui_x11_lifecycle_hide_after_show_with_real_window`, `gui_x11_two_instances_open_and_close_independently`, `gui_x11_headless_clipboard_works` and `gui_x11_headless_floating_window_lifecycle`. The two processor-owned filters use `clap::processor::tests::processor_gui_test::tests` after the test-module move. The phase runs each with `--nocapture` and fails closed on any `TEST_RESULT[...]=GAP:` line: a GAP is recorded as an explicit gap and never counted as a pass.

### 5.7 GUI Open Latency & Platform Pre-Warming

The process-shared GUI worker (`src/clap/gui/worker.rs` and its `worker/{thread,jobs,lifecycle}.rs` submodules) pre-warms the Slint/winit platform on its own thread upon `gui.create()` (`warm_up` in `worker/thread.rs`). This ensures the host main thread avoids winit and OpenGL initialization latency during the first `set_parent`/`show` call.

- **Criterion:** With pre-warming active, the p95 of host-main-thread block time during `open_window` must stay **< 50 ms**.
- **Verification:** Run the plugin under a real host, collect `NAM-Plug: GUI open_window completed in <N> ms` logs, and verify p95 latency.

### 5.8 Host Memory Guards (OOM Containment)

Development systems with 16 GiB RAM can experience compiler-induced OOM crashes when running fat-LTO release test suites alongside IDE language servers (`rust-analyzer`). Protection is enforced via:

1. **Parallelism Cap:** Controlled via host environment (e.g., `CARGO_BUILD_JOBS` in `~/.bashrc` on memory-constrained systems).
2. **Cgroup Scope Containment:** Heavy out-of-band builds can be wrapped with host-level cgroup containment provided by the operator host tooling (transient systemd user scope).
3. **Bench Profile Tuning:** `[profile.bench]` uses thin LTO and a single codegen unit (`codegen-units = 1`) to prevent memory spikes.
4. **IDE Process Protection:** Lowers the IDE's `oom_score_adj` to protect development environments.

### 5.9 Adaptive Rebuild Offload & Two-Phase NaN Containment

- **Offloaded Structural Refreshes:** Memory-intensive model reloading and oversampling filter reallocation run on the background `nam-model-loader` worker thread (`main_thread/model_loader.rs`), communicating with the main thread via lock-free atomic slots.
- **Two-Phase NaN Containment:** If non-finite audio samples are detected, the processor latches containment, emits a held dry block to prevent loudspeaker damage, resets state safely, and resumes clean wet processing.

### 5.10 Dense Automation Mitigation (Piecewise Gain Fusion)

When a host streams dense parameter automation (up to 1 event per sample), splitting the audio buffer at every event boundary destroys SIMD vectorization and increases CPU usage by >2×.

#### Solution: Piecewise Gain Fusion

- Smoothed gain parameters (`PARAM_INPUT_GAIN`, `PARAM_OUTPUT_GAIN`, and live calibration smoothers `smoother_cal_in` / `smoother_cal_out` driven by `PARAM_CALIBRATE_INPUT`, `PARAM_INPUT_CALIBRATION_LEVEL`, `PARAM_OUTPUT_MODE`) no longer fragment inference sub-blocks. Only state-discontinuous events (noise gate threshold, bypass, oversampling, model swaps) create sub-block splits.
- End-to-end calibration parity across `Raw` / `Normalized` / `Calibrated`, extreme dBu ranges, pre-nonlinearity saturation, gate/CabSim isolation, multi-instance independence, and `v0`/`v1`/`v2` state migration is verified in `tests/calibration_modes_test.rs`.
- Optional `Musical` noise gate parity against the C++ `AudioDSPTools/dsp/NoiseGate` reference across `44.1 / 48 / 96 kHz`, pre-calibration detector placement, post-model / pre-CabSim IR natural decay, stereo channel independence, `StateEnvelope` migration, envelope-ceiling boundary (`1000.0`, as `NoiseGate.cpp`, with a negative control against a `1e12` ceiling), and RT zero-allocation (`heap-audit`) is verified in `tests/musical_gate_parity_test.rs`.
- Single exclusive cabinet slot (`.wav` UPOLS IR and `1→1`/`1→2` `.nam`/`.namb` neural cabinet models, including well-formed WaveNet post-stack `head` models, with fail-closed rejection of unbuildable head weights and topologies outside `1→1`/`1→2` (for example MIMO) leaving amp/cabinet intact), amp calibration / `IrLevelPolicy` isolation, C++/`f64` oracle parity (`Linear`, `Sequential`), `PARAM_CAB_BYPASS` latency-aligned 64-sample crossfade and steady bypass across `44.1 / 48 / 96 kHz` + unaligned blocks, `v0`/`v1`/`v2` state roundtrip, and zero RT heap allocations (`heap-audit`) are verified in `tests/cabinet_slot_and_bypass_test.rs`; the allocation assertion is compiled only under `--features heap-audit` and is exercised by the quick and long `heap-audit` phases via `t08_3_cab_bypass_constant_latency_phase_crossfade_and_heap_audit`.
- Gain targets are replayed at their exact sample offsets through an analytic IIR ramp (`apply_gain_ramp_with_steps`). The gain stage is bit-identical to legacy splitting (ESR = 0), while keeping neural model inference fully vectorized.

#### Empirical Benchmark Comparison

| Model Fixture | Block Size | Event Density    | Baseline Ratio (Unmitigated) | Optimized Ratio (Fused Ramps) |
|:------------- |:---------- |:---------------- |:---------------------------- |:----------------------------- |
| WaveNet A1    | 64 samples | 64 events        | 2.57×                        | **1.57×**                     |
| WaveNet A1    | 64 samples | 1 event / sample | 2.52×                        | **1.55×**                     |
| LSTM          | 64 samples | 64 events        | 3.20×                        | **2.07×**                     |
| LSTM          | 512 sample | 1 event / sample | 3.22×                        | **2.00×**                     |

---

## 6. Quality Gates & Baseline Standards

| Metric / Test Gate            | Threshold / Constraint                               | Enforced In                                                                     |
|:----------------------------- |:---------------------------------------------------- |:------------------------------------------------------------------------------- |
| **CLAP vs. NAMCore Parity**   | ESR < 1e-8, SNR > 80 dB; 4 fixtures × 44.1/48/96 kHz | `clap_parity_multi_sr.rs` (`artifact` phase of `tests-long.sh`, release Gate 3) |
| **Artifact OS/CabSim Parity** | ESR < 1e-8, SNR > 80 dB @ 2×/4× and CabSim           | `test_clap_parity_oversample`, `test_clap_parity_cabsim` (`artifact` phase)     |
| **Bypass Transparency**       | Phase cancellation < −120 dBFS                       | `processor_bypass_test.rs`                                                      |
| **RT Allocation Budget**      | Exactly 0 heap allocations during `process()`        | `verify_no_rt_alloc.sh` (static) & `alloc_audit.rs` (dynamic)                   |
| **RT Codegen Invariants**     | 0 heap allocs, 0 core-loop divs, 0 core-loop TLS     | `verify_rt_codegen.sh` (static disassembly analysis)                            |
| **CLAP Event Handling**       | 0 panics or unhandled boundary conditions            | `clap_e2_proptest.rs`                                                           |
| **CPU Baseline (`x86_64`)**   | `x86-64-v3` (AVX2, FMA, BMI2) across Linux & Win11   | [`.cargo/config.toml`](../.cargo/config.toml) (`entry.rs` init gate)            |

### 6.0.1 Minimum CPU Architecture Requirement (`x86-64-v3`)

On all `x86_64` targets — both the Linux reference target (`x86_64-unknown-linux-gnu`) and Windows 11 (`x86_64-pc-windows-msvc`, inherited from `[target.'cfg(target_arch = "x86_64")']` in the engine's `.cargo/config.toml` and mirrored in [`NAM-Plug/.cargo/config.toml`](../.cargo/config.toml)) — binaries are compiled unconditionally with `-Ctarget-cpu=x86-64-v3` (requiring **AVX2**, **FMA**, and **BMI2**).

- **No runtime dispatch in RT kernels:** Hot-path SIMD helpers such as `sanitize_copy_peak_sum_sq` in [`src/clap/processor/dsp/orchestrator/audio_loop/output.rs`](../src/clap/processor/dsp/orchestrator/audio_loop/output.rs) invoke `#[target_feature(enable = "avx2", enable = "fma")]` kernels directly on `x86_64` without `is_x86_feature_detected!` branches; non-`x86_64` targets (`aarch64`) select the portable/NEON branch via `#[cfg(not(target_arch = "x86_64"))]`.
- **Behavior on incompatible CPUs (pre-load requirement):** `x86-64-v3` is a **pre-load requirement** for the `x86_64` artifact. Because the entire crate and its dependencies are compiled with `-Ctarget-cpu=x86-64-v3`, incompatible CPUs may fault with `SIGILL` during dynamic loading or before `clap_entry.init` executes, and `std::is_x86_feature_detected!` may constant-fold `true` for compile-time-enabled features. `check_cpu_requirements()` ([`src/clap/entry.rs`](../src/clap/entry.rs)) remains a best-effort defense-in-depth check rather than a guaranteed pre-`SIGILL` rejection gate (a guaranteed rejection would require a separate baseline-compiled trampoline). Direct execution outside the CLAP entry gate likewise terminates with `SIGILL` on CPUs lacking `x86-64-v3`.

### 6.1 Reference Performance Baseline (Criterion Benchmark Matrix)

Historical pre-contract sweeps measured on an isolated CPU core (`x86-64-v3` AVX2/FMA baseline, `performance` governor, operator-pinned host). Active regression gates use the versioned hardware-class contracts in [§6.1.1](#611-versioned-performance-contracts-docsperf-contract_json).

#### Neural Architecture Inference (Live Mode, Native 48 kHz, Stereo)

| Topology Family          | Model Fixture             | Block 32 | Block 64 | Block 128 | Block 256 | Block 512 | Block 1024 | Steady ns/sample   |
|:------------------------ |:------------------------- |:-------- |:-------- |:--------- |:--------- |:--------- |:---------- |:------------------ |
| **WaveNet A1 Standard**  | `wavenet_a1_standard.nam` | 21.8 µs  | 42.3 µs  | 83.9 µs   | 167.8 µs  | 335.7 µs  | 671.6 µs   | **~655 ns/sample** |
| **WaveNet A2 Slimmable** | `a2_example.nam`          | 18.4 µs  | 34.4 µs  | 70.2 µs   | 138.6 µs  | 276.7 µs  | 553.4 µs   | **~540 ns/sample** |
| **LSTM 1×3**             | `lstm.nam`                | 2.6 µs   | 4.8 µs   | 9.2 µs    | 17.9 µs   | 35.4 µs   | 70.1 µs    | **~69 ns/sample**  |

#### CLAP Infrastructure & Host Processing Overhead

| Execution Group                         | Block 32 | Block 64 | Block 128 | Block 256 | Block 512 | Block 1024 | Unit Cost      |
|:--------------------------------------- |:-------- |:-------- |:--------- |:--------- |:--------- |:---------- |:-------------- |
| **Passthrough (Zero-Inference)**        | 474 ns   | 576 ns   | 841 ns    | 1.21 µs   | 2.01 µs   | 3.83 µs    | ~3.7 ns/sample |
| **ParamModulation (Active Automation)** | 690 ns   | 890 ns   | 1.23 µs   | 1.90 µs   | 3.17 µs   | 3.85 µs    | ~3.8 ns/sample |
| **Bypass (Latency-Compensated)**        | —        | 463 ns   | —         | —         | —         | —          | ~7.2 ns/sample |

#### Quality Modes, Sample Rates & CabSim Convolution (WaveNet A1, Block Size 64)

| Configuration / Mode                   | Mean Latency / Duration | Incremental Cost vs. Live Native 48k | Notes                                                               |
|:-------------------------------------- |:----------------------- |:------------------------------------ |:------------------------------------------------------------------- |
| **Native 48 kHz (Live, OS Off)**       | 41.9 µs                 | Baseline (1.00×)                     | Zero added latency                                                  |
| **Resample 44.1 kHz (Live, OS Off)**   | 52.5 µs                 | +10.6 µs (+25.3%)                    | Polyphase minimum-phase bandlimited FIR                             |
| **Downsample 96.0 kHz (Live, OS Off)** | 23.7 µs                 | -18.2 µs (-43.4%)                    | 64 input samples = 32 internal DSP samples                          |
| **Oversample 2× (Live)**               | 84.7 µs                 | +42.8 µs (+102%)                     | 2× internal neural iterations                                       |
| **Oversample 4× (Live)**               | 167.3 µs                | +125.4 µs (+299%)                    | 4× internal neural iterations                                       |
| **RenderMode Offline (4×)**            | 168.0 µs                | +126.1 µs (+301%)                    | Offline render detection (Standard precision, adaptive compute off) |
| **CabSim IR Convolution (512-sample)** | 42.6 µs                 | +1.2 µs (+2.8%)                      | Partitioned time-domain / SIMD FIR convolution                      |

#### 6.1.1 Versioned Performance Contracts (`docs/perf-contract_*.json`)

Three 24-target `clap_bench` contracts (`schema_version: 1`, `[profile.bench]`, clean commit `e001418`, `rustc 1.101.0`, `avx512_feature_active: false`, envelope `max(base × 1.1, base + 0.05 µs / batch_factor)`) are committed as hardware-class baselines for `utils/perf-contract.sh --check`:

| Contract File                                                                             | `hardware_class`       | CPU Model          | `engine_backend`               | `frequency_governor` |
|:----------------------------------------------------------------------------------------- |:---------------------- |:------------------ |:------------------------------ |:-------------------- |
| [`docs/perf-contract_x86_zen3_laptop.json`](perf-contract_x86_zen3_laptop.json)           | `x86_zen3_laptop`      | AMD Ryzen 7 5700U  | `AVX2`                         | `performance`        |
| [`docs/perf-contract_x86_avx2_c8i.json`](perf-contract_x86_avx2_c8i.json)                 | `x86_avx2_c8i`         | Intel Xeon 6975P-C | `AVX2`                         | `unknown`            |
| [`docs/perf-contract_aarch64_linux_server.json`](perf-contract_aarch64_linux_server.json) | `aarch64_linux_server` | ARM Neoverse-V2    | `NEON (AVX2-compatible layer)` | `unknown`            |

Representative median per-invocation latencies (percentage of the `1333.3 µs` block budget at 48 kHz / 64 samples shown for the two anchors):

| Target (`batch_factor`)                                  | `x86_zen3_laptop` | `x86_avx2_c8i`   | `aarch64_linux_server` |
|:-------------------------------------------------------- | -----------------:| ----------------:| ----------------------:|
| `CLAP_Overhead/Passthrough/64_samp` (`64`)               | 0.462 µs          | 0.334 µs         | 0.548 µs               |
| `CLAP_Events/Passthrough/64_samp_1024ev` (`1`)           | 26.46 µs          | 19.00 µs         | 29.74 µs               |
| `CLAP_PluginPaths/SpscCommandDrain_64_samp` (`1`)        | 2.39 µs           | 2.40 µs          | 3.22 µs                |
| `CLAP_PluginPaths/RingOut_GateClosed_IR_64_samp` (`1`)   | 96.63 µs          | 109.26 µs        | 108.97 µs              |
| `CLAP_PluginPaths/PrewarmOrNanContainment_64_samp` (`1`) | 83.25 µs          | 95.73 µs         | 79.26 µs               |
| `CLAP_Anchor/LSTM_TrueDualMono_64_samp` (`1`)            | 8.61 µs (0.65%)   | 9.42 µs (0.71%)  | 9.35 µs (0.70%)        |
| `CLAP_Anchor/WaveNet_A1_TrueDualMono_64_samp` (`1`)      | 85.83 µs (6.44%)  | 68.64 µs (5.15%) | 133.96 µs (10.05%)     |

> [!NOTE]
> Both server captures (`x86_avx2_c8i` and `aarch64_linux_server`) record `frequency_governor: "unknown"`, so sub-microsecond targets (for example `CLAP_Overhead/CopyAndMeter_Current/*` at `0.026–0.035 µs` on `c8i`) carry higher cloud-host variance than the `performance`-pinned `x86_zen3_laptop` reference. Treat them as relative regression anchors on matching hardware rather than cross-host speed certifications.

---

## 7. Script Contract & Automation Disciplines

All automation scripts in `utils/` adhere to a lean, predictable execution contract designed for deterministic automation, reproducible continuous integration, and transparent developer workflows.

### 7.1 Script Classes & Error Handling Policies

Each script strictly adheres to one of four architectural classes:

| Class                         | Typical Scripts                                                                                            | Error Handling Policy                                                                                                                     | Architectural Rationale                                                                         |
|:----------------------------- |:---------------------------------------------------------------------------------------------------------- |:----------------------------------------------------------------------------------------------------------------------------------------- |:----------------------------------------------------------------------------------------------- |
| **Class A — Interactive**     | `lints.sh`, `tests-quick.sh`, `perf-contract.sh`                                                           | `set -euo pipefail`; aborts on first failure; `ERR` trap emits `RESULT: FAIL`                                                             | Real-time developer loops. Immediate failure surfaces bugs fast and conserves developer cycles. |
| **Class B — Decoupled Audit** | `tests-long.sh`                                                                                            | `set -o pipefail` (no `-e`, no `-u`); each phase records status independently; collects all failures; exit `1` at end if any phase failed | Nightly and pre-release audits. Collects all phase evidence without aborting prematurely.       |
| **Class C — Build**           | `build-release.sh`                                                                                         | `set -euo pipefail`; aborts on first failure                                                                                              | Build pipelines where intermediate failure invalidates downstream artifacts.                    |
| **Class D — Manual Tool**     | `ab-opt-ceremony.sh`, `dynamic-audit.sh`, `mod-update.sh`, `verify_no_rt_alloc.sh`, `verify_rt_codegen.sh` | `set -euo pipefail`                                                                                                                       | Targeted utilities executed under direct operator supervision.                                  |

### 7.2 Output Protocol & Exit Codes

Script output follows a structured stream suitable for automated parsing:

1. **Phase Announcement:**

   ```text
   PHASE: <phase_name>
   ```

2. **Phase Completion:**

   ```text
   PHASE: <phase_name> PASS log=<path>
   PHASE: <phase_name> FAIL rc=<exit_code> log=<path>
   PHASE: <phase_name> GAP <technical_reason>
   ```

3. **Unified Final Result Line:**
   Every script terminates by emitting exactly one final summary line:

   ```text
   RESULT: PASS|PASS_WITH_GAPS|FAIL (<seconds>s) fails=<list|none> gaps=<list|none> scope=<full|partial>
   ```

4. **Exit Codes:**

   - `0`: Complete success (`PASS`), or success with documented gaps (`PASS_WITH_GAPS`) when not in strict mode.
   - `1`: Execution failure (`FAIL`), or unfulfilled `GAP` when invoked with `--strict`.
   - `2`: Syntax error, unknown option, or missing precondition.

Detailed execution logs are written to `target/logs/<script>-<phase>.log` via `tee`. The long suite uses the canonical `target/logs/long-<name>.log` names listed in [§5.1.2](#512-long-audit-lifecycle-utilstests-longsh). The canonical `PHASE:`/`RESULT:` lines are also appended to `target/logs/summary.txt` and published by the local `.github/actions/qa-summary` composite action; both `x86_64` and `aarch64` CI jobs invoke `utils/lints.sh` and `utils/tests-quick.sh` directly.

### 7.2.1 Evidence Lifecycle (`utils/_lib.sh`)

`utils/_lib.sh` is a pure definition file: sourcing it has no side effects. Every script parses `-h`/`--help` and rejects unknown flags **before** calling `lib_init`, so help never destroys evidence. `tests-long.sh` likewise defers its optional `kernel.perf_event_paranoid` elevation and restore trap until after argument and artifact validation, keeping `--help` and invalid invocations free of privileged side effects. `lib_init` is the single point that creates `target/logs`, resolves `NAM_RUN_ID` (honoring a pre-exported value, as CI does per run/attempt), truncates `target/logs/summary.txt` only when a pre-exported run id differs from `target/logs/.summary-run` (a locally generated id never truncates: it accumulates and prints a `RUN: <id>` marker line before the phases), and removes the script's own stale carrier. `utils/build-release.sh` writes `target/logs/build-run-id` after a successful build; `utils/tests-long.sh` reuses it when `NAM_RUN_ID` is not pre-exported, so the three local release commands reconcile. A discipline invoked as a child inside another discipline's phase sets `lib_quiet=1`, which suppresses its writes to `summary.txt`: the parent's verdict can never be replaced by a child's `PASS`.

- **One RESULT per invocation.** Every path through a script — success, phase failure, unexpected error (`ERR` trap → `trap_fail`), or usage error — terminates with exactly one `RESULT:` line and exit codes `0`/`1`/`2` as above.
- **Typed status carrier.** Each `finish` writes `target/logs/<script>-status.tsv`: one line, five TAB-separated columns — `<discipline>\t<PASS|PASS_WITH_GAPS|FAIL>\t<gaps|none>\t<fails|none>\t<scope=full|scope=partial>` (lists comma-separated). A partial selection (`--only`) records `scope=partial` without counting as a GAP; certification (`utils/build-release.sh --certify`) strictly rejects partial scope. A carrier write failure forces `FAIL` and appends `carrier` to the fails list; a missing or invalid carrier is never treated as success. `summary.txt` remains the human/AI-readable record, not the decision source.
- **GAP grammar.** Gap markers follow `PHASE: <phase_name> GAP <technical_reason>`, emitted by the `gap` helper with the current `PHASE_NAME`.
- **Write failures are failures.** `emit` records a failed `summary.txt` append in `EMIT_RC` without returning error (a `return 1` would escape the ERR trap under `set -e` and abort with neither `RESULT` nor carrier); `finish` then downgrades the verdict to `FAIL`, rewrites the carrier with `fails=emit` and prints a single `RESULT: FAIL`. `run_step` captures both `PIPESTATUS[0]` (the producer) and the `tee` status. Neither path can silently report `PASS`.

### 7.3 Core Automation Principles

- **No Tests of Test Tooling:** Test suites validate CLAP plugin interfaces, DSP kernels, neural inference, and GUI event loops. Meta-tests that verify auxiliary scripts, receipt JSON schemas, or internal QA tools are forbidden. Tooling integrity is guaranteed by strict typing, minimal surface area, and routine execution.
- **Quick Never Provisions Infrastructure:** `utils/tests-quick.sh` operates entirely on already-available fixtures and pre-built tooling. It never provisions external dependencies or triggers out-of-band builds. Missing optional tooling or fixtures gracefully emits a typed `GAP`.
- **Long Collects All Failures:** `utils/tests-long.sh` executes all configured preflights and stress phases to completion, aggregating passes, gaps, and failures into a final diagnostic summary without early termination.
- **Convention Over Parameterization:** All scripts default to host capabilities (all online cores, zero artificial thermal cooldown, unpinned execution). Environment variables only exist to override defaults when explicitly required.

### 7.4 Canonical Command-Line Flags

Only canonical flags are supported across scripts (no legacy aliases):

| Script                 | Supported Flags                                                                               | Notes                                                                                                                                                                                                                                                                                                                                        |
|:---------------------- |:--------------------------------------------------------------------------------------------- |:-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **All scripts**        | `-h`, `--help`                                                                                | Displays concise usage and exits 0.                                                                                                                                                                                                                                                                                                          |
| `lints.sh`             | None                                                                                          | Strict zero-flag policy; formatting is applied in-place during local development and verified via `CI=true` on CI.                                                                                                                                                                                                                           |
| `tests-quick.sh`       | None                                                                                          | Fast first-line discipline; no allow-gaps switch and no simulation mode.                                                                                                                                                                                                                                                                     |
| `tests-long.sh`        | `--strict`, `--only <name>[,<name>]`, `--artifact`                                            | `--strict` promotes any `GAP` to `FAIL` (exit 1); `--only` runs only the named canonical phases, records the others as `NOT_RUN` (typed GAP), and preserves `target/long`; `--artifact` tests canonical `target/dist/nam_plug.clap`.                                                                                                         |
| `build-release.sh`     | `--strict`, `--package`, `--certify`, `--install`                                             | Derives `ARCHIVE_NAME` dynamically from `uname -m` (`linux-x86_64` / `linux-aarch64`, exit `2` otherwise). `--package` builds tarball and dual-stack Flatpak bundles; `--certify` validates receipts without recompiling; `--install` (only with `--certify`) installs the verified artifact to `~/.clap/` and the declared Flatpak bundles. |
| `ab-opt-ceremony.sh`   | `--runs N`, `--blocks N`, `--no-pgo`, `--no-bolt`, `--bench-extra 'ARGS'`                     | Evaluates `plain`, `pgo`, and `pgo+bolt` DSP cycles across canonical topologies (`--runs >= 3`, `--blocks >= 1`).                                                                                                                                                                                                                            |
| `perf-contract.sh`     | `--check [<contract>]`, `--save [<contract>]`                                                 | Verifies or saves `docs/perf-contract_<hardware_class>.json` (`clap_bench`); `--check` maps exit `3` (`NOT_VERIFIED`: hardware class, CPU model, `avx512`, backend, or dirty-baseline mismatch) to the `hardware_class_mismatch` GAP (exit `0`).                                                                                             |
| `verify_rt_codegen.sh` | `--build-if-missing`, `--phase-name`, `--profile`, `--json-out`, `--test-synthetic-violation` | Class D codegen guard; `--phase-name` labels the `PHASE:`/log pair used by the pre/post-BOLT release ceremony.                                                                                                                                                                                                                               |
| `dynamic-audit.sh`     | `--only <phase[,...]>`, `--fuzz-seconds <n>`                                                  | Optional Class D nightly dynamic audit (`miri`, `asan`, `tsan`, `fuzz`). `--only` sets `scope=partial`; `--fuzz-seconds` sets libFuzzer seconds per target (integer $\ge 1$, default `30`).                                                                                                                                                  |
| `mod-update.sh`        | None                                                                                          | Manual fail-fast toolchain and Cargo dependency update utility (`rustup update`, optional external `cargo upgrade`, `cargo update`); stops before subsequent mutating steps if a present tool fails, records `rustup-missing`/`cargo-upgrade-missing` GAPs when absent, and does not roll back prior edits.                                  |

### 7.5 Canonical Environment Variables

#### Interface Variables (User & CI Control)

| Variable                 | Default                                           | Scope                    | Purpose & Semantics                                                                                      |
|:------------------------ |:------------------------------------------------- |:------------------------ |:-------------------------------------------------------------------------------------------------------- |
| `CARGO_BUILD_JOBS`       | Unset (all cores)                                 | Host Profile             | Optional parallelism cap configured in `~/.bashrc` only; repository scripts never define or override it. |
| `CI`                     | Unset                                             | CI Runner                | When `true`, instructs `lints.sh` to execute `cargo fmt --check` instead of modifying files in-place.    |
| `NAM_THERMAL_COOLDOWN_S` | `0`                                               | `ab-opt-ceremony.sh`     | Optional thermal cooldown (integer seconds ≥ 0) between ceremony variants.                               |
| `NAM_BENCH_CORE`         | `auto`                                            | `nam_perf_guard certify` | Core pinning: explicit CPU ID, isolated core if online, first allowed CPU, or unpinned fallback (`GAP`). |
| `NAM_PHASE_TIMEOUT_S`    | Per-phase default                                 | `tests-long.sh`          | Overrides timeout duration across all audit phases for emergency debugging.                              |
| `NAM_GUI_TIMEOUT_MS`     | `15000` in `tests-long.sh`; `4000` in the harness | GUI Testing              | Timeout in milliseconds for headless Xvfb window and lifecycle assertions.                               |

#### Harness Variables (Internal Script → Rust Communication)

| Variable                 | Configured By                              | Read By              | Purpose                                                                  |
|:------------------------ |:------------------------------------------ |:-------------------- |:------------------------------------------------------------------------ |
| `NAM_RUN_ID`             | `utils/_lib.sh`                            | Test harnesses       | Unique timestamped run identifier for logging and receipt isolation.     |
| `NAM_REQUIRE_CPP_ORACLE` | `tests-long.sh --strict`                   | Parity suites        | Enforces hard failure if the C++ reference render binary is unavailable. |
| `NAM_RT_STRICT`          | `tests-long.sh --strict`                   | RT deadline tests    | Rejects latency outliers and deadline budget misses fail-closed.         |
| `CLAP_PLUGIN_UNDER_TEST` | `tests-long.sh --artifact`                 | Long audit harnesses | Specifies path to the canonical compiled `.clap` binary under test.      |
| `NAM_GUI_DEDICATED_X11`  | `tests-long.sh` (`gui` phase)              | GUI lifecycle tests  | Requests a dedicated X11 display path for the headless GUI tests.        |
| `NAM_CORE_RENDER_BIN`    | `tests-long.sh` discovery / operator or CI | C++ Parity tests     | Absolute path to the compiled upstream C++ `render` CLI binary.          |
| `NAM_FIXTURES_DIR`       | Operator / test helpers / benches          | Model loaders        | Explicit path to test model fixtures directory.                          |

### 7.6 Measured Durations & Budgets

Execution times measured on standard development hardware (16-core, SSD):

| Discipline / Script      | Measured Duration                      | Budget Ceiling | Notes                                                                                                                                                                                                                                                                                                                                                |
|:------------------------ |:-------------------------------------- |:-------------- |:---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `utils/lints.sh`         | ~8s (warm cache) to ~45s (clean build) | $\le 2$ min    | Covers fmt, check (3 permutations), clippy (`-D warnings`: all-features, default features without `testing`, no-default-features), bidirectional cross-target clippy (`x86_64` ↔ `aarch64-unknown-linux-gnu` with `PKG_CONFIG_ALLOW_CROSS=1`), doc, SPDX, policies, RT allocation verification, AppStream `--strict` validation, and script budgets. |
| `utils/tests-quick.sh`   | ~36s (warm cache) to ~90s              | $\le 5$ min    | Covers structural unit/integration tests, RT-safety heap audit, and isolated `clap-validator validate` when installed (otherwise records typed GAP `clap_validator:missing`). C++ NAMCore parity, oversampling, CabSim, and codegen run in Long (`artifact`) and build.                                                                                                                                                                                         |
| `utils/tests-long.sh`    | ~19.7 min (measured baseline)          | $\le 25$ min   | Catch-all, headless Xvfb GUI, neutral artifact / C++ NAMCore parity, oversampling, CabSim IR, perf certification, and heap-audit soak.                                                                                                                                                                                                               |
| `utils/build-release.sh` | ~11.8 min (measured baseline)          | $\le 15$ min   | PGO profiling workload, optional BOLT optimization, and canonical packaging.                                                                                                                                                                                                                                                                         |

#### Automated QA Footprint

The verification suite maintains a compact footprint across shell scripts (~2,800 lines across `utils/*.sh`), AWK/Python filters (~1,175 lines), and Rust test/receipt/benchmark drivers in `src/bin/` (~10,700 lines). The quick suite preserves the deterministic `heap-audit` allocation check in its fast-feedback gate while deferring compute-heavy parity checks to the artifact audit.

---

## 8. Coverage Matrix (Test Suite Hygiene)

Following the *"no tests for tests"* policy, the `NAM-Plug` suite retains only tests covering product behavior, CLAP integration, DSP, `heap-audit`, fixtures, and GUI:

- **Removed (internal QA/receipts, 7 files):** `src/bin/plug_long_receipt_test.rs`, `src/bin/nam_perf_guard_test.rs`, `src/bin/nam_perf_guard_contract_test.rs`, and `src/receipt/{ab_opt,build,release,clap_validator}_test.rs`.
- **Protected (retained):** RT/CLAP processing, `heap-audit`, calibration/gate/CabSim, fixture integrity (`tests/fixtures_freshness.rs`), and Slint GUI.

### 8.1 QA Exceptions

Exceptions to the policy of not keeping permanent tests targeting QA infrastructure or receipts:

- **Typed reference selection (`nam_perf_guard select-reference`):** implemented by `parse_and_validate_reference_identity` and `validate_selectable_reference` in `src/bin/nam_perf_guard/reference.rs`, enforcing typed validation by exact `clap_artifact_sha256`, `overall_status != "FAIL"`, non-empty scenarios, and finite positive `p99_ns`, and rejecting (exit `3`) reports with a mismatched SHA even when the target SHA appears elsewhere in the JSON.
