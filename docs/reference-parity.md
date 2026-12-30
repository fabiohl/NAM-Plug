<!--
SPDX-License-Identifier: GPL-3.0-or-later
Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
-->

# Reference Parity Harness

This document specifies how NAM-Plug is compared against the C++ `NeuralAmpModelerPlugin` reference. It defines the scenarios, the pairing rules, the operator contract for reference renders, the metrics, and the known divergences. It does not contain measurements; results are produced by running the harness described in `docs/testing.md`.

## 1. Reference Provenance

| Item                               | Value                                                                                         |
| ---------------------------------- | --------------------------------------------------------------------------------------------- |
| Reference plugin version           | `NeuralAmpModelerPlugin` v0.8.2 (official), commit `698c4e2f8ebb20da65229d3ebdcbd54efb4e6561` |
| NAMCore gitlink declared by v0.8.2 | `c52bc01c510fefeb466b674a6f4441719f690177` (NAMCore v0.6.2)                                   |
| Local source                       | Vendored copy in the engine repository, pinned at the same commit                             |

The transcriptions in `tests/reference_stages_f64_test.rs` were taken from this v0.8.2 source. Every reported comparison must state the reference plugin commit and the SHA-256 of the binary that produced the reference renders.

The reference is a separate binary built from source. Section 5.1 explains how its renders reach the harness. Provisioning is an operator step (section 9).

## 2. Pairing Rules

A cell is only comparable when both sides use the settings below. Any unpaired setting is reported as a divergence, never as a silent failure.

| Setting               | NAM-Plug side                                                                                 | Reference side                                                                                                 |
| --------------------- | --------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| Noise gate off        | `GateMode::Musical`, `PARAM_GATE_ACTIVE = 0`                                                  | Noise gate inactive (`NoiseGateActive = false`)                                                                |
| Noise gate on, -70 dB | `GateMode::Musical`, `PARAM_GATE_ACTIVE = 1`, `gate_threshold_db = -70.0`                     | Noise gate active, threshold `-70.0`                                                                           |
| Calibration off       | `CalibrateInput = false`, `OutputMode::Raw`                                                   | `CalibrateInput = false`, output mode `Raw` (reference default is `Normalized`)                                |
| Calibration +12 dBu   | `CalibrateInput = true`, `InputCalibrationLevel = 12.0`, `OutputMode::Raw`                    | Same values                                                                                                    |
| Cabinet IR            | `cabsim_ir_pgo.wav`, `IrLevelPolicy::LegacyNamPlugin`                                         | Same WAV loaded as the cabinet, cabinet enabled                                                                |
| Oversampling          | `Off`                                                                                         | Not applicable (no oversampling stage in the reference)                                                        |
| Tone stack            | Not applicable (no tone stack in NAM-Plug)                                                    | Disabled (`ToneStack` parameter off)                                                                           |
| Routing               | Mono cell                                                                                     | Mono input                                                                                                     |
| DC blocker            | On (`PARAM_DC_BLOCKER = 1`). Test builds default it to off, so the harness sets it explicitly | Always applied (high-pass at `kDCBlockerFrequency`, no switch)                                                 |
| Output clamp          | Not applicable                                                                                | Reference must be the VST3 build (`VST3_API`). The standalone defines `APP_API` and clamps output to `[-1, 1]` |

Notes:

- The reference's gate and output-level defaults differ from NAM-Plug (see section 8). Pairing overrides them explicitly.
- `IrLevelPolicy::LegacyNamPlugin` is documented in the engine as the legacy `NeuralAmpModelerPlugin` scaling. Whether it matches the reference's WAV cabinet scaling is measured by cells P01 to P05, not assumed.

### 2.1 NAM-Plug new-instance defaults (production build)

Pairing overrides the values below explicitly, so the harness never relies on them. They are listed because a new instance in a DAW starts with them, and because test builds use different values.

| Control                              | New instance                                              | Where it is defined                                                   |
| ------------------------------------ | --------------------------------------------------------- | --------------------------------------------------------------------- |
| Noise gate topology                  | `Musical` (engine quadratic expander, `MusicalNoiseGate`) | `src/clap/plugin/shared/state_blocks/telemetry.rs`, `UiToRt::default` |
| Gate Active                          | Off                                                       | `UiToRt::default` (`param_gate_active`)                               |
| Gate threshold                       | −70 dB                                                    | `UiToRt::default` (`param_gate_thresh`)                               |
| Input calibration (`CalibrateInput`) | Off; level 12.0 dBu when enabled                          | `UiToRt::default`; `DEFAULT_CALIBRATION_DBU` in the engine            |
| Output mode                          | `Normalized`                                              | `UiToRt::default`                                                     |
| IR level policy                      | `LoudnessNormalized`                                      | `UiToRt::default`; `IrLevelPolicy::default()` in the engine           |
| DC blocker                           | On                                                        | `UiToRt::default` (`param_dc_blocker`)                                |
| Oversampling                         | Off                                                       | `UiToRt::default`                                                     |
| Activation precision                 | Standard                                                  | `UiToRt::default`                                                     |
| Output limiter                       | Off (pass-through)                                        | `UiToRt::default` (`param_output_limit`)                              |
| Tone stack                           | None, by design                                           | Section 8.1                                                           |

Test builds (`cfg(test)`) differ on purpose: gate threshold −90 dB, gate mode `Silence`, gate active on, `PeakNormalized` IR policy and DC blocker off. Unit and golden tests depend on those values. They do not describe production behaviour, and they must not be used to infer it.

How the gate controls relate:

- **Gate Active** switches the gate on or off. **Musical** and **Silence** choose only the algorithm. Selecting `Musical` does not enable the gate.
- **Threshold** is the level below which the gate attenuates. A lower threshold (−80 dB instead of −70 dB) reacts to weaker signals: it attenuates less of the quiet tail, and lets more residual noise through. Attack, release and the algorithm also shape the result.
- **Musical** is a smooth expander. It does not guarantee the absence of artefacts on every material.
- The detector runs after the input trim and before input calibration. Calibration changes the level seen by the model but not the level the gate measures, so near the threshold a decision can differ from a detector placed after calibration (D3).

## 3. Scenario Matrix

Each cell fixes its model, sample rate and block size. Both signals of section 4 are rendered for every runnable cell, with the pairing rules of section 2.

| ID  | Rate     | Block | Model                                        | Gate       | Calibration | IR     | Oversampling | Tone stack | Routing | Harness status                    |
| --- | -------- | ----- | -------------------------------------------- | ---------- | ----------- | ------ | ------------ | ---------- | ------- | --------------------------------- |
| P01 | 48 kHz   | 64    | WaveNet Standard (`wavenet_a1_standard.nam`) | off        | off         | legacy | off          | off        | mono    | Runnable                          |
| P02 | 48 kHz   | 64    | WaveNet Standard (`wavenet_a1_standard.nam`) | on, -70 dB | off         | legacy | off          | off        | mono    | Runnable                          |
| P03 | 48 kHz   | 64    | LSTM (`lstm.nam`)                            | on, -70 dB | +12 dBu     | legacy | off          | off        | mono    | Runnable                          |
| P04 | 44.1 kHz | 128   | LSTM (`lstm.nam`)                            | off        | off         | legacy | off          | off        | mono    | Runnable                          |
| P05 | 96 kHz   | 64    | ConvNet (`convnet_test.nam`)                 | off        | off         | legacy | off          | off        | mono    | Runnable                          |
| P06 | 48 kHz   | 64    | WaveNet Standard                             | off        | off         | legacy | off          | off        | stereo  | Not a DSP parity cell (see below) |

P06 compares dual-mono processing in NAM-Plug against the reference's stereo-to-mono average (divergence D1). It is a product difference. Its output is not a DSP parity result and is excluded from the harness.

P05 uses `convnet_test.nam` (compact Apache-2.0 synthetic ConvNet fixture provisioned in `tests/fixtures/models`, registered in `.manifest.sha256`).

P03 uses `lstm.nam` because `wavenet_a1_standard.nam` carries no calibration metadata. `CalibrateInput` is a no-op for a model without `input_level_dbu`, in both NAM-Plug and the reference. This was observed: with the WaveNet fixture, P02 and P03 rendered identical output. `lstm.nam` carries `input_level_dbu` 18.3, `output_level_dbu` 12.3 and `loudness` -37.84.

"Legacy" in the IR column means the cabinet IR `cabsim_ir_pgo.wav` with `IrLevelPolicy::LegacyNamPlugin`.

## 4. Signals

Both signals are generated deterministically by the harness at the cell's sample rate, one second long, and written to `CARGO_TARGET_TMPDIR/reference-parity/stimuli/` as `<signal>_<sample rate>.wav`. Cells at the same rate share the stimulus file. The file names carry the contract version: `sweep_48000.wav`, `burst_v2_48000.wav`, `sweep_44100.wav`, `burst_v2_44100.wav`.

- `sweep`: logarithmic sine sweep from 20 Hz to 20 kHz, amplitude 0.25.
- `burst_v2`: seeded pseudo-random noise (xorshift32, fixed seed). The one-second signal is split into 20 segments of 50 ms (`sample rate / 20` samples). Even segments carry the levels -70, -60, -50, -40, -30, -20, -12 and -6 dBFS in order, so all eight levels occur within the first 15 segments. Odd segments are silence at -90 dBFS. The declared dBFS is the nominal peak amplitude of the uniform noise; its RMS is 4.77 dB lower. It exercises the gate thresholds in P02 and P03.

`burst_v2` replaces the earlier `burst`, which used 100 ms segments and therefore reached only five of its eight declared levels in one second (-20, -12 and -6 dBFS never occurred). Renders of `burst` must not be reused for `burst_v2`; the file names differ on purpose.

Stimuli are frozen. The harness writes each stimulus once and, if a file already exists, requires it to match the generator byte for byte. A mismatch fails the run and means the contract changed without a new signal name.

The engine's `stress_v2` material is not used. It exists only in the engine's fixtures, and this repository must not reference sibling paths. `burst_v2` is a synthetic stand-in, not DI material. Results from it must not be presented as musical evidence.

## 5. Operator Render Contract

For each runnable cell and signal, the operator renders the stimulus through the reference plugin and stores the result as:

```text
<NAM_REFERENCE_RENDER_DIR>/<cell>__<signal>.wav
```

where `<signal>` is `sweep` or `burst_v2`, for example `P01__burst_v2.wav`.

Requirements, enforced by the reader in `nam_plug::testing::reference_parity`:

- RIFF/WAVE with a `fmt` chunk, format tag 3 (IEEE float), one channel, 32 bits per sample, block align 4 and byte rate equal to sample rate times 4. Any other layout, including `WAVE_FORMAT_EXTENSIBLE` and 16-bit PCM, is rejected.
- Sample rate equal to the cell's rate.
- The `data` chunk must lie within the file, have a size that is a multiple of 4, and contain only finite samples.
- Number of samples equal to the stimulus file. Shorter or longer renders are structural failures, not partial comparisons.
- Not silent: a render with zero energy is rejected.
- Rendered with the pairing rules of section 2 and the reference binary recorded in section 1.

The harness reads `NAM_REFERENCE_RENDER_DIR` from the environment. The variable is required for the external comparison. A missing directory or a missing file is reported as GAP, and the external test does not pass while any GAP remains. `utils/tests-long.sh --artifact` runs `external_reference_parity` only when `NAM_REFERENCE_RENDER_DIR` is set; otherwise the artifact phase records the typed GAP `artifact:external_reference_renders_absent`, so the phase is never reported as a complete external comparison.

### 5.1 How Reference Renders Are Produced

`NAM_REFERENCE_RENDER_DIR` is the only supported input. The harness does not run the reference. The operator renders the stimuli with a reference build and stores the WAV files (section 9).

NAM-Plug supports CLAP only, and it does not host or render any other format. A harness mode that runs the reference binary (`NAM_REFERENCE_PLUGIN_BIN`) is not planned and is not read by the code.

The operator-side render is needed because the official v0.8.2 reference offers no headless render path in this tree:

- the project files cover Windows VST3 and standalone builds, macOS Xcode projects and a WAM build. There is no Linux project;
- the standalone defines `APP_API`, which clamps the output to `[-1, 1]` (divergence D7). The reference renders must therefore come from the VST3 build, which defines `VST3_API`;
- the NAMCore `render` tool runs the model alone, without gate, calibration, tone stack or cabinet, so it is not an oracle for the plugin stages.

### 5.2 Cell selection and scope

Each cell has its own test, so a subset can be measured without the others:

```bash
cargo test --locked --features testing --test reference_parity_harness_test external_cell_p01 -- --ignored --nocapture
cargo test --locked --features testing --test reference_parity_harness_test external_cell_p02 -- --ignored --nocapture
```

A single-cell run has `scope=partial`. It requires renders only for its cell and passes only if that cell is clean. It never reports the matrix as complete: every other cell, including P05, is listed as omitted, which means GAP. Every JSONL record carries its `scope`. `external_reference_parity` has `scope=full` and fails while any cell is missing, failed or GAP.

## 6. Metrics and Status

For each compared cell and signal, the harness computes on the best-aligned overlap:

- ESR: `Σ(r - t)² / Σ r²`.
- SNR in dB.
- RMS of the reference and of the test in dBFS, and their difference in dB. This exposes level differences that ESR alone normalises away.
- The integer lag in ±512 samples that minimises ESR, and whether it lies inside the ±64 alignment window (section 6, Alignment). A non-zero lag is reported, not silently applied.

Additional fields:

- MR-STFT: `nam_plug::testing::reference_parity` calls the engine's `compute_mr_stft` (windows 256, 1024 and 4096, hop a quarter window) on the best-aligned overlap. It is informative and not thresholded.
- Alignment: the lag search covers ±512 samples. The alignment window is ±64 samples. A best lag at or beyond ±64 is reported as `aligned: false` and fails the cell, because the comparison then does not measure the same instant. A delay outside the window is therefore an explicit failure, never a silent miss.
- Rejections: a non-finite sample in either signal, a silent test render, a zero-energy reference, a length mismatch, or a signal shorter than 4096 samples is an error for that cell. A metric that is NaN is never recorded as valid.

Each comparison is appended to `NAM_METRICS_JSONL` (when exported) as one JSON object with `"kind":"fidelity"`, `"suite":"reference_parity"`, `scope` (`full` or `partial`), `stimulus_sha256`, `reference_sha256`, a `config` object (model, gate, calibration, IR policy and the other pairing settings), and `aligned`. If the file cannot be opened or written, the test fails; a missing record is never silent.

The external comparison is report-only in this specification. No numeric pass threshold is defined here. Thresholds for reference parity must be fixed from measured evidence in a separate evaluation before they are used.

The self-reference control (section 7) is the only pass/fail metric of the harness. It requires ESR below `1e-12` at lag zero within the alignment window, the level at which two identical deterministic renders must agree.

## 7. Self-Reference Control

Before any external comparison is trusted, the harness runs a control. The reference is replaced by a second in-process NAM-Plug instance configured identically to the test instance. Renders are written to a temporary directory and read back through the same path as an operator render.

The control validates the harness plumbing: WAV writing and reading, length and rate checks, lag search, metric computation and JSONL output. It must return ESR below `1e-12`, lag zero and `aligned` for every runnable cell and both signals. If it does not, the harness is wrong and must be fixed before any reference comparison is interpreted.

The negative control renders P02 and P01 with `burst_v2` and requires their ESR to exceed `1e-12`, showing that the gate is visible to the harness. Measured in this revision: ESR `3.753e-2`, delta RMS `0.300 dB`. The earlier value of `7.593e-2` belongs to the retired `burst` signal and is not comparable.

Helper contracts are covered by unit tests in `src/testing/reference_parity_test.rs`: analytic gain perturbation (ESR 0.25, SNR 6.02 dB, delta RMS -6.02 dB), delay recovery inside the window, delay outside the window, silent output, zero reference energy, non-finite samples, length and minimum-length rejection, strict WAV rejection, JSONL write failure, and the `burst_v2` level layout.

## 8. Known Divergences

These are product or reference behaviours. They are listed so that no result is attributed to the wrong cause.

| ID  | Reference (v0.8.2 source, `NeuralAmpModeler.cpp`)                                                                                                                                      | NAM-Plug                                                                                                                                                                                                                                      | Effect on comparison                                                                                                                                         |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| D1  | `_ProcessInput` (line 877) divides the input gain by the input channel count (line 891), so stereo input is averaged                                                                   | Dual-mono processing of stereo input                                                                                                                                                                                                          | Affects P06 only, by construction; P06 is not compared                                                                                                       |
| D2  | Gains are recomputed on parameter change (lines 677-678) and applied as a constant over each block (`_ProcessInput` line 877, `_ProcessOutput` line 900), with no per-sample ramp      | Gain changes are ramped per sample                                                                                                                                                                                                            | Only during parameter transitions; the cells do not change parameters during a render                                                                        |
| D3  | The gate detector consumes `modelInput` after `_ProcessInput` (call site line 369), so after input calibration                                                                         | `GateMode::Musical` detects before calibration (see `musical_gate_parity_test.rs`, t02)                                                                                                                                                       | Under calibration, decisions near the threshold can differ by the calibration gain in dB. P03 exercises this.                                                |
| D4  | Gate active by default with threshold -80 dB (lines 90-91)                                                                                                                             | New instances: gate inactive, -70 dB, `Musical` (section 2.1). `Silence` is the fallback for older sessions saved without `gate_mode` and the test-build value, not the new-instance default                                                  | Pairing overrides both; default-state comparison is not claimed                                                                                              |
| D5  | `BasicNamToneStack` applied by default (`kEQActive` true, lines 92 and 875)                                                                                                            | No tone stack in `src/`                                                                                                                                                                                                                       | Disabled on the reference side                                                                                                                               |
| D6  | Cabinet WAV scaling `-18 + 20·log10(48000 / irSampleRate)` (lines 751-755), combined with NAMCore's `irRate / hostRate` compensation on resample. Net gain `-18 dB · 48000 / hostRate` | `IrLevelPolicy::LegacyNamPlugin` applied at the host rate after a resample without amplitude compensation. Same net gain (section 8.2)                                                                                                        | P04 (44.1 kHz host) and P05 (96 kHz host) exercise the rate term (IR 48 kHz). The net gain is covered by a unit test; the response is measured by P01 to P05 |
| D7  | Output clamp to `[-1, 1]` only under `APP_API` (line 910)                                                                                                                              | `OutputLimiter` on the cabinet output path (`audio_loop/cabinet.rs`), default policy `Off` (pass-through)                                                                                                                                     | The harness uses the default policy. The reference must be the VST3 build, not the standalone.                                                               |
| D8  | No `stress_v2` in this repository                                                                                                                                                      | `burst_v2` is synthetic                                                                                                                                                                                                                       | Musical representativeness is not established                                                                                                                |
| D9  | Gate algorithm is the reference expander with its own detector placement (D3)                                                                                                          | `Musical` in NAM-Plug is the engine quadratic `MusicalNoiseGate`; the `musical` mode of NAM-Audio-Pipe is the log-domain `ModernMusical`; the Pipe `legacy` mode is the quadratic expander. The names are not interchangeable across products | Not compared by this harness. Pipe defaults its gate to on at -70 dB; NAM-Plug defaults it to off                                                            |
| D10 | Input routing for mono models averages the input channels (D1)                                                                                                                         | NAM-Plug keeps dual-mono for 1→1 models and averages `0.5·(L+R)` only for 1→2 amplifiers before the input stage. Routing depends on the topology                                                                                              | Not every topology is dual-mono. Only P01 to P05 are mono cells; P06 is excluded                                                                             |

Both sides default the output mode to `Normalized`. The cells pair it explicitly to `Raw` in all rows. The calibration equations are not a divergence: `tests/reference_stages_f64_test.rs` transcribes them and checks them against NAM-Plug over a grid.

### 8.1 Implemented behaviour and pending decisions

Implemented behaviour, documented as fact. These are product choices, not parity defects, unless a comparison shows otherwise:

1. New-instance gate defaults as in section 2.1: `Musical`, gate inactive, −70 dB. The value is not changed globally.
2. The `Musical` detector runs before input calibration (D3). Calibration does not move the gate threshold.
3. The IR level policy is the one the user selects. The plugin does not force `LegacyNamPlugin`; changing the policy can change the output level.
4. Routing follows the topology (D1 and D10). Stereo input to a 1→1 model keeps independent channels; a 1→2 amplifier receives the average of L and R.
5. Saved sessions restore their stored values. Older state formats without `gate_mode` fall back to `Silence`; the v3 envelope uses `Musical` when that field is absent.
6. There is no tone stack. Its absence is a design decision, not a missing feature.

The gate-only profile `Gate Profile -80 dB` (parameter 18, default `Off`) is opt-in. When on, and only in `Musical` mode, the musical gate runs at −80 dB and ignores the saved threshold and the threshold modulation, without changing those saved values. Switching the profile crossfades the gain over 10 ms, between the previous gain and the profile gain. In `Silence` mode the profile is inoperative and the saved mode is unchanged. It does not force an IR policy or L/R downmix, and does not move the detector after calibration. Sessions saved before state v4 restore with the profile off. Gain-domain measurements are in `NeuralAmpModeler-rs/tests/musical_gate_transition_probe.rs`, ignored by default.

Comparison status: no external comparison is reported in this document. Parity against the reference is measured only by the runbook in section 9 and is pending its renders. Measurement contracts are verified by the helper unit tests and by the self-reference control; neither is a comparison with the reference.

### 8.2 Rate term of the legacy cabinet policy

This section documents the check made for `IrLevelPolicy::LegacyNamPlugin` when the cabinet IR's native rate differs from the host rate. It changes no code.

Reference (v0.8.2 `NeuralAmpModeler.cpp`, lines 751-755): the cabinet output gain is `-18 dB + 20·log10(48000 / irRate)`. NAMCore's `Linear` resampling (`NeuralAmpModelerCore/NAM/linear.cpp`, `_resample_impulse_response`) multiplies the impulse response by `irRate / effective_rate` (`effective_rate` being the target/host rate when resampled, or `irRate` when not resampled). The net gain is therefore `10^(-18/20) · 48000 / effective_rate`.

NAM-Plug: `resolve_leveled_kernel` (`src/clap/extensions/ir_level_policy.rs`) resamples with the polyphase resampler, which has unit DC gain and no amplitude compensation, and then applies `LegacyNamPlugin` at `hostRate`. The net gain is `10^(-18/20) · 48000 / hostRate`, the same as the reference.

Evidence: unit test `legacy_gain_resolves_at_host_rate_and_matches_reference_net_gain` checks, for IR/host pairs 44.1/48, 96/48, 48/96 and 48/48, that the policy gain equals the host-rate formula, that the resampler DC factor is 1 within 2e-3, and that the net kernel gain matches an independent transcription of the reference chain. Replacing the policy rate with the IR rate makes it fail. The unit test `legacy_nam_plugin_matches_cpp_formula_across_sample_rates` calls the policy with the IR rate; that is a different convention and is not what production does.

Resolution notes (no code change):

- R1. Aligned: engine `CabSimLoadedIr::load_from_memory` (`NeuralAmpModeler-rs/src/dsp/cabsim/loader.rs`) resamples with `resample_ir_aligned`, which preserves the `irRate / target` scaling when resampling, and applies the policy at `effective_rate`. Both paths therefore follow the `10^(-18/20) · 48000 / effective_rate` contract. NAM-Plug uses `resolve_leveled_kernel` (unit-DC polyphase resample + policy at `hostRate`, identical net gain).

The current cabinet fixture `cabsim_ir_pgo.wav` is 16-bit PCM at 48 kHz, so P01 to P03 (48 kHz host) do not exercise the rate term. P04 (44.1 kHz host) and P05 (96 kHz host) do.

## 9. Operator Runbook

Status: no external comparison is reported here. Without reference renders the external test reports GAP and fails. The self-reference control verifies harness plumbing, not external parity.

Prerequisites: Linux with this workspace; Windows x64 with Visual Studio (C++ desktop workload), MSBuild and Git; network access for reference submodules; and a suitable VST3 host.

### 9.0 Scope and frozen inputs

The minimum scope is P01 and P02: mono, 48 kHz, block 64, the same WaveNet model and cabinet IR, `Raw` output, calibration off, oversampling off and DC blocker on. P03, P04 and P05 are optional for this scope. P05 is runnable with `convnet_test.nam`, but it still requires operator-provided external renders like every other cell and has no parity claim until those renders are compared; P06 is not comparable.

Generate stimuli with the harness on Linux as described in section 4. Running the external test without `NAM_REFERENCE_RENDER_DIR` generates or verifies the stimuli but reports GAP; this is not an external comparison. Freeze copies of the mono files and create stereo IEEE float 32-bit host inputs with both channels sample-identical to each mono stimulus, at the same rate and length. Record SHA-256 hashes for both versions. Do not let the host convert mono to stereo: pan law can change the level. Never overwrite frozen inputs; a changed input requires a new contract and new renders. Do not reuse renders of the retired `burst` signal.

Copy fixtures from `tests/fixtures/models/` and verify these hashes on both machines:

| File                      | SHA-256                                                            | Used by    |
| ------------------------- | ------------------------------------------------------------------ | ---------- |
| `wavenet_a1_standard.nam` | `ceb53469a19ce278e2235da982ae676cb8d5451a8de22a7ecc7a2617d07224d1` | P01, P02   |
| `cabsim_ir_pgo.wav`       | `422bf2dae9d72a1dd0ae6bbbfe8739fc12086193c09ef5a0936b8db4d531b90c` | P01 to P05 |
| `lstm.nam`                | `df9f78c49f49c2bb32411df47e3f53746075adb206b92d017e06379d1e56234a` | P03, P04   |
| `convnet_test.nam`        | `af46f05270ffac608b47707d89e059bb380aff675ecef8ad2093a909ae6b1221` | P05        |

### 9.1 Provision the reference

Verify the vendored source's tag, commit, NAMCore gitlink and clean status against section 1. Clone the reference outside the workspace and initialise its submodules recursively. Verify the pins: `iPlug2` `de5a4fb1…`, `eigen` `bc3b3987…`, `NeuralAmpModelerCore` `c52bc01c…`, `AudioDSPTools` `95cd88d5…`. Stop and record any mismatch. Ensure the complete clone and submodules reach Windows; verify their commits there before building.

On Windows, inspect `NeuralAmpModeler\scripts\prebuild-win.bat` (v0.8.2 contains only comments), then build `NeuralAmpModeler\projects\NeuralAmpModeler-vst3.vcxproj` with MSBuild, Release x64. Do not use the standalone: it clamps output. The post-build step copies the bundle into `VST3_64_PATH` whenever that directory exists (default `C:\Program Files\Common Files\VST3`), which would replace an installed plugin. Pass a private directory that does not exist, for example `/p:VST3_64_PATH=C:\NAM-ref\no-deploy-<stamp>` and `/p:VST3_32_PATH=` the same path, and compare the global VST3 directory before and after the build. Locate the resulting `.vst3` bundle from the build log. Record SHA-256 for every bundle file, including the binary under `Contents\x86_64-win\`, and retain the listing as evidence.

### 9.2 Transfer and render

For each round, choose a new empty directory on each machine and a new JSONL path on Linux. Transfer the frozen mono and stereo stimuli, fixtures and their hash manifest from Linux to Windows. Verify every received SHA-256 before rendering, and retain the manifest on both machines. Preserve previous rounds and their evidence; do not overwrite files or reuse a round directory.

Use a VST3 host that can set the paired parameters and render offline. Render both stimuli for each selected cell:

| Cell | Model                     | Host rate | Block | Noise gate | Threshold | CalibrateInput | InputCalibrationLevel | OutputMode | Cabinet                 | ToneStack | Output files                          |
| ---- | ------------------------- | --------- | ----- | ---------- | --------- | -------------- | --------------------- | ---------- | ----------------------- | --------- | ------------------------------------- |
| P01  | `wavenet_a1_standard.nam` | 48000     | 64    | off        | —         | off            | —                     | Raw        | `cabsim_ir_pgo.wav`, on | off       | `P01__sweep.wav`, `P01__burst_v2.wav` |
| P02  | `wavenet_a1_standard.nam` | 48000     | 64    | on         | -70       | off            | —                     | Raw        | same                    | off       | `P02__sweep.wav`, `P02__burst_v2.wav` |
| P03  | `lstm.nam`                | 48000     | 64    | on         | -70       | on             | 12                    | Raw        | same                    | off       | `P03__sweep.wav`, `P03__burst_v2.wav` |
| P04  | `lstm.nam`                | 44100     | 128   | off        | —         | off            | —                     | Raw        | same                    | off       | `P04__sweep.wav`, `P04__burst_v2.wav` |
| P05  | `convnet_test.nam`        | 96000     | 64    | off        | —         | off            | —                     | Raw        | same                    | off       | `P05__sweep.wav`, `P05__burst_v2.wav` |

Use the frozen stereo input with identical channels, so the reference's input average is a no-op. Record the host-reported block size and sample rate during each render; if either cannot be confirmed, the cell is awaiting the operator. Export only the left channel as mono IEEE float 32-bit at the cell rate and exact stimulus length. Disable dither, normalisation, master limiting, tails, trimming and latency compensation. The reader enforces section 5; alignment is checked as in section 6. P04 and P05 exercise the cabinet rate term.

Hash each render on Windows and retain a manifest along with the input, fixture and reference binary hashes. Transfer the renders and manifest to the new Linux round directory and verify every hash there before comparison. Preserve the Windows originals and manifests as well as the Linux copies.

### 9.3 Compare and report

From the NAM-Plug directory, run the `self_reference_control` ignored test before interpreting external results. It must meet section 7. Set `NAM_REFERENCE_RENDER_DIR` to the new Linux render directory and `NAM_METRICS_JSONL` to the new, previously nonexistent JSONL path for this round. Run the relevant ignored `external_cell_p01` and `external_cell_p02` tests as in section 5.2; run `external_reference_parity` only when attempting the full matrix. The harness appends records to JSONL: keep the same file for that round's tests, never truncate it, and use a new path for the next round. Retain logs and all records, including failures.

Partial tests cover only their selected cells. A full run requires every cell (P01 to P05); each cell fails closed as GAP while its operator-provided renders are missing, including P05, and structural errors are also reported, not assumed successful. Exercising P05 on the fixture does not establish external parity. Metrics are report-only; no numeric external parity thresholds are defined.

Record the reference commit and submodule pins, binary and bundle file hashes, build tools and host versions, reported block sizes and rates, both transfer manifests, input and fixture hashes, actual pairing settings, render hashes, JSONL path, logs, GAPs and section 10 limitations. Do not claim an external parity pass.

## 10. Declared Limitations

Every report must state:

- State which of P01 to P05 were actually compared with the synthetic `sweep` and `burst_v2` signals. P05 is a runnable ConvNet cell whose missing operator renders are a GAP, and P06 is not a DSP parity cell.
- The signals are not DI recordings. Neither the tone stack, the graphical interface, nor session state is covered.
- The reference used is the one whose commit and binary hash are reported. Reports must use the official v0.8.2 reference (`698c4e2f`), not another release.
