# Reference Parity Harness

This document specifies how NAM-Plug is compared against the C++ `NeuralAmpModelerPlugin` reference. It defines the scenarios, the pairing rules, the operator contract for reference renders, the metrics, and the known divergences. It does not contain measurements; results are produced by running the harness described in `docs/testing.md`.

## 1. Reference Provenance

| Item | Value |
| --- | --- |
| Reference plugin version | `NeuralAmpModelerPlugin` v0.8.1 (official), commit `635c4ad3a88d4542fcecdc7b82707f68af49b126` |
| NAMCore gitlink declared by v0.8.1 | `91d7a1391d01f7081c055560393658828ba825ce` (NAMCore v0.6.1) |
| Local source | Vendored copy in the engine repository, pinned at the same commit |

The transcriptions in `tests/reference_stages_f64_test.rs` were taken from this v0.8.1 source. Every reported comparison must state the reference plugin commit and the SHA-256 of the binary that produced the reference renders.

The reference is a separate binary built from source. Section 5.1 explains how its renders reach the harness. Provisioning is an operator step (section 9).

## 2. Pairing Rules

A cell is only comparable when both sides use the settings below. Any unpaired setting is reported as a divergence, never as a silent failure.

| Setting | NAM-Plug side | Reference side |
| --- | --- | --- |
| Noise gate off | `GateMode::Musical`, `PARAM_GATE_ACTIVE = 0` | Noise gate inactive (`NoiseGateActive = false`) |
| Noise gate on, -70 dB | `GateMode::Musical`, `PARAM_GATE_ACTIVE = 1`, `gate_threshold_db = -70.0` | Noise gate active, threshold `-70.0` |
| Calibration off | `CalibrateInput = false`, `OutputMode::Raw` | `CalibrateInput = false`, output mode `Raw` (reference default is `Normalized`) |
| Calibration +12 dBu | `CalibrateInput = true`, `InputCalibrationLevel = 12.0`, `OutputMode::Raw` | Same values |
| Cabinet IR | `cabsim_ir_pgo.wav`, `IrLevelPolicy::LegacyNamPlugin` | Same WAV loaded as the cabinet, cabinet enabled |
| Oversampling | `Off` | Not applicable (no oversampling stage in the reference) |
| Tone stack | Not applicable (no tone stack in NAM-Plug) | Disabled (`ToneStack` parameter off) |
| Routing | Mono cell | Mono input |
| DC blocker | On (`PARAM_DC_BLOCKER = 1`). Test builds default it to off, so the harness sets it explicitly | Always applied (high-pass at `kDCBlockerFrequency`, no switch) |
| Output clamp | Not applicable | Reference must be the VST3 build (`VST3_API`). The standalone defines `APP_API` and clamps output to `[-1, 1]` |

Notes:

- The reference's gate and output-level defaults differ from NAM-Plug (see section 8). Pairing overrides them explicitly.
- `IrLevelPolicy::LegacyNamPlugin` is documented in the engine as the legacy `NeuralAmpModelerPlugin` scaling. Whether it matches the reference's WAV cabinet scaling is measured by cells P01 to P04, not assumed.

## 3. Scenario Matrix

Each cell fixes its model, sample rate and block size. Both signals of section 4 are rendered for every runnable cell, with the pairing rules of section 2.

| ID | Rate | Block | Model | Gate | Calibration | IR | Oversampling | Tone stack | Routing | Harness status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| P01 | 48 kHz | 64 | WaveNet Standard (`wavenet_a1_standard.nam`) | off | off | legacy | off | off | mono | Runnable |
| P02 | 48 kHz | 64 | WaveNet Standard (`wavenet_a1_standard.nam`) | on, -70 dB | off | legacy | off | off | mono | Runnable |
| P03 | 48 kHz | 64 | LSTM (`lstm.nam`) | on, -70 dB | +12 dBu | legacy | off | off | mono | Runnable |
| P04 | 44.1 kHz | 128 | LSTM (`lstm.nam`) | off | off | legacy | off | off | mono | Runnable |
| P05 | 96 kHz | 64 | ConvNet | off | off | legacy | off | off | mono | GAP: no ConvNet model in `tests/fixtures/models` |
| P06 | 48 kHz | 64 | WaveNet Standard | off | off | legacy | off | off | stereo | Not a DSP parity cell (see below) |

P06 compares dual-mono processing in NAM-Plug against the reference's stereo-to-mono average (divergence D1). It is a product difference. Its output is not a DSP parity result and is excluded from the harness.

P05 is reported as GAP until a ConvNet model is provisioned in `tests/fixtures/models`. The engine's ConvNet goldens are not reachable from this repository without a sibling path, which is not permitted.

P03 uses `lstm.nam` because `wavenet_a1_standard.nam` carries no calibration metadata. `CalibrateInput` is a no-op for a model without `input_level_dbu`, in both NAM-Plug and the reference. This was observed: with the WaveNet fixture, P02 and P03 rendered identical output. `lstm.nam` carries `input_level_dbu` 18.3, `output_level_dbu` 12.3 and `loudness` -37.84.

"Legacy" in the IR column means the cabinet IR `cabsim_ir_pgo.wav` with `IrLevelPolicy::LegacyNamPlugin`.

## 4. Signals

Both signals are generated deterministically by the harness at the cell's sample rate, one second long, and written to `CARGO_TARGET_TMPDIR/reference-parity/stimuli/` as `<signal>_<sample rate>.wav` (for example `sweep_48000.wav`). Cells at the same rate share the stimulus file.

- `sweep`: logarithmic sine sweep from 20 Hz to 20 kHz, amplitude 0.25.
- `burst`: seeded pseudo-random noise (xorshift32) in 100 ms segments at levels cycling through -70, -60, -50, -40, -30, -20, -12 and -6 dBFS, separated by the same pattern in silence at -90 dBFS. It exercises the gate thresholds in P02 and P03.

The engine's `stress_v2` material is not used. It exists only in the engine's fixtures, and this repository must not reference sibling paths. `burst` is a synthetic stand-in, not DI material. Results from it must not be presented as musical evidence.

## 5. Operator Render Contract

For each runnable cell and signal, the operator renders the stimulus through the reference plugin and stores the result as:

```text
<NAM_REFERENCE_RENDER_DIR>/<cell>__<signal>.wav
```

Requirements:

- Mono, 32-bit float PCM WAV.
- Sample rate equal to the cell's rate.
- Number of samples equal to the stimulus file. Shorter or longer renders are structural failures, not partial comparisons.
- Rendered with the pairing rules of section 2 and the reference binary recorded in section 1.

The harness reads `NAM_REFERENCE_RENDER_DIR` from the environment. The variable is required for the external comparison. A missing directory or a missing file is reported as GAP, and the external test does not pass while any GAP remains.

### 5.1 How Reference Renders Are Produced

`NAM_REFERENCE_RENDER_DIR` is the only supported input. The harness does not run the reference. The operator renders the stimuli with a reference build and stores the WAV files (section 9).

NAM-Plug supports CLAP only, and it does not host or render any other format. A harness mode that runs the reference binary (`NAM_REFERENCE_PLUGIN_BIN`) is not planned and is not read by the code.

The operator-side render is needed because the official v0.8.1 reference offers no headless render path in this tree:

- the project files cover Windows VST3 and standalone builds, macOS Xcode projects and a WAM build. There is no Linux project;
- the standalone defines `APP_API`, which clamps the output to `[-1, 1]` (divergence D7). The reference renders must therefore come from the VST3 build, which defines `VST3_API`;
- the NAMCore `render` tool runs the model alone, without gate, calibration, tone stack or cabinet, so it is not an oracle for the plugin stages.

## 6. Metrics and Status

For each compared cell and signal, the harness computes on the best-aligned overlap:

- ESR: `Σ(r - t)² / Σ r²`.
- SNR in dB.
- RMS of the reference and of the test in dBFS, and their difference in dB. This exposes level differences that ESR alone normalises away.
- The integer lag in `[-64, 64]` samples that minimises ESR. A non-zero lag is reported, not silently applied.

Each comparison is appended to `NAM_METRICS_JSONL` (when exported) as one JSON object with `"kind":"fidelity"` and `"suite":"reference_parity"`.

The external comparison is report-only in this specification. No numeric pass threshold is defined here. Thresholds for reference parity must be fixed from measured evidence in a separate evaluation before they are used.

The self-reference control (section 7) is the only pass/fail metric of the harness. It requires ESR below `1e-12`, the level at which two identical deterministic renders must agree.

## 7. Self-Reference Control

Before any external comparison is trusted, the harness runs a control. The reference is replaced by a second in-process NAM-Plug instance configured identically to the test instance. Renders are written to a temporary directory and read back through the same path as an operator render.

The control validates the harness plumbing: WAV writing and reading, length and rate checks, lag search, metric computation and JSONL output. It must return ESR below `1e-12` for every runnable cell. If it does not, the harness is wrong and must be fixed before any reference comparison is interpreted.

## 8. Known Divergences

These are product or reference behaviours. They are listed so that no result is attributed to the wrong cause.

| ID | Reference (v0.8.1 source, `NeuralAmpModeler.cpp`) | NAM-Plug | Effect on comparison |
| --- | --- | --- | --- |
| D1 | `_ProcessInput` (line 877) divides the input gain by the input channel count (line 886), so stereo input is averaged | Dual-mono processing of stereo input | Affects P06 only, by construction; P06 is not compared |
| D2 | Gains are recomputed on parameter change (lines 677-678) and applied as a constant over each block (`_ProcessInput` line 877, `_ProcessOutput` line 898), with no per-sample ramp | Gain changes are ramped per sample | Only during parameter transitions; the cells do not change parameters during a render |
| D3 | The gate detector consumes `modelInput` after `_ProcessInput` (call site line 369), so after input calibration | `GateMode::Musical` detects before calibration (see `musical_gate_parity_test.rs`, t02) | Under calibration, decisions near the threshold can differ by the calibration gain in dB. P03 exercises this. |
| D4 | Gate active by default with threshold -80 dB (lines 90-91) | Gate threshold default -70 dB (`ProcessingParams`); default gate mode is the legacy `Silence` gate | Pairing overrides both; default-state comparison is not claimed |
| D5 | `BasicNamToneStack` applied by default (`kEQActive` true, lines 92 and 875) | No tone stack in `src/` | Disabled on the reference side |
| D6 | Cabinet WAV scaling `-18 + 20·log10(48000 / irSampleRate)` (lines 751-755) | `IrLevelPolicy::LegacyNamPlugin` | Equivalence is measured by P01 to P04, which enable a WAV cabinet |
| D7 | Output clamp to `[-1, 1]` only under `APP_API` (line 908) | `OutputLimiter` on the cabinet output path (`audio_loop/cabinet.rs`), default policy `Off` (pass-through) | The harness uses the default policy. The reference must be the VST3 build, not the standalone. |
| D8 | No `stress_v2` in this repository | `burst` is synthetic | Musical representativeness is not established |

Both sides default the output mode to `Normalized`. The cells pair it explicitly to `Raw` only in calibration-off rows. The calibration equations are not a divergence: `tests/reference_stages_f64_test.rs` transcribes them and checks them against NAM-Plug over a grid.

## 9. Operator Runbook

Status: not executed. This runbook is needed only to measure parity against the official reference (v0.8.1). It does not gate the harness, whose control and GAP behaviour are verified independently. Without it, the external test reports GAP and fails.

Prerequisites: a Windows 11 x64 machine with Visual Studio (C++ desktop workload), MSBuild and Git; network access for the submodules; this workspace.

### 9.1 Verify the vendored reference (Linux, read-only)

```bash
REF=/home/fabio/NAM/NeuralAmpModeler-rs/third-party/NeuralAmpModelerPlugin
git -C "$REF" describe --tags --exact-match        # expected: v0.8.1
git -C "$REF" rev-parse HEAD                        # expected: 635c4ad3a88d4542fcecdc7b82707f68af49b126
git -C "$REF" ls-tree HEAD NeuralAmpModelerCore     # expected gitlink: 91d7a1391d01f7081c055560393658828ba825ce
git -C "$REF" status --short                        # expected: no output
```

In this checkout the `iPlug2`, `eigen` and `NeuralAmpModelerCore` submodules are empty. The tree cannot be built as it is.

### 9.2 Clone outside the workspace and initialise submodules (network)

```bash
mkdir -p /home/fabio/refs
git clone --no-local --branch v0.8.1 "$REF" /home/fabio/refs/NeuralAmpModelerPlugin-0.8.1
cd /home/fabio/refs/NeuralAmpModelerPlugin-0.8.1
git submodule update --init --recursive
git submodule status
```

Expected pins: `iPlug2` `de5a4fb1…`, `eigen` `bc3b3987…`, `NeuralAmpModelerCore` `91d7a139…`, `AudioDSPTools` `95cd88d5…`. Any other SHA means the reference is not v0.8.1: stop and record it.

### 9.3 Build the VST3 (Windows, Developer PowerShell)

```powershell
cd C:\refs\NeuralAmpModelerPlugin-0.8.1
msbuild NeuralAmpModeler\projects\NeuralAmpModeler-vst3.vcxproj /p:Configuration=Release /p:Platform=x64 /m
```

Do not build `NeuralAmpModeler-app` for this purpose: it defines `APP_API` and clamps the output. Read `NeuralAmpModeler\scripts\prebuild-win.bat` before running it, and record the `.vst3` path that the build log reports. Record its hash:

```powershell
Get-FileHash -Algorithm SHA256 <path-to-the-built.vst3>
```

### 9.4 Render each cell

Use any VST3 host that can set plugin parameters, load a model and a WAV cabinet, and render a file of known length offline. The harness does not depend on the host, only on the audio contract below.

Audio contract:

- Input: the stimulus on the left and right channels, identical. Identical channels make the input average of divergence D1 a no-op.
- Output: the left channel only, mono, IEEE float 32-bit, at the cell's sample rate, exactly the stimulus length in samples.
- No dither, normalisation, master limiter, tail or trimming of leading silence. The harness searches alignment within ±64 samples only. Disable latency compensation if the host applies it.
- Load the models and the cabinet from the NAM-Plug fixtures, `tests/fixtures/models/`. Copy them; do not reference the path from the reference tree.

Pairing per cell (set every row; each cell is rendered with both stimuli):

| Cell | Model | Host rate | Block | Noise gate | Threshold | CalibrateInput | InputCalibrationLevel | OutputMode | Cabinet | ToneStack | Output files |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| P01 | `wavenet_a1_standard.nam` | 48000 | 64 | off | — | off | — | Raw | `cabsim_ir_pgo.wav`, on | off | `P01__sweep.wav`, `P01__burst.wav` |
| P02 | `wavenet_a1_standard.nam` | 48000 | 64 | on | -70 | off | — | Raw | same | off | `P02__sweep.wav`, `P02__burst.wav` |
| P03 | `lstm.nam` | 48000 | 64 | on | -70 | on | 12 | Raw | same | off | `P03__sweep.wav`, `P03__burst.wav` |
| P04 | `lstm.nam` | 44100 | 128 | off | — | off | — | Raw | same | off | `P04__sweep.wav`, `P04__burst.wav` |

Inputs are the stimuli written by the harness. Generate them once by running the external test without the variable (it fails with GAP and writes the files):

```bash
cd /home/fabio/NAM/NAM-Plug
/home/fabio/NAM/.agents/scripts/mem-guard.sh cargo test --locked --features testing --test reference_parity_harness_test external_reference_parity -- --ignored
ls target/tmp/reference-parity/stimuli/
```

The four files are `sweep_48000.wav`, `burst_48000.wav`, `sweep_44100.wav` and `burst_44100.wav`. Each is one second long. Store the renders in `/home/fabio/refs/renders-0.8.1/`.

### 9.5 Check the renders (Linux)

```bash
REFDIR=/home/fabio/refs/renders-0.8.1
ls -l "$REFDIR"
for f in "$REFDIR"/*.wav; do echo "$f"; xxd -l 44 "$f"; done
```

Expected: format tag `0300` (IEEE float), channels `0100` (mono), and sample rate `80bb0000` (48000) or `44ac0000` (44100). The harness checks the sample count and fails on a mismatch.

### 9.6 Run the control, then the external comparison

```bash
cd /home/fabio/NAM/NAM-Plug
/home/fabio/NAM/.agents/scripts/mem-guard.sh cargo test --locked --features testing --test reference_parity_harness_test self_reference_control -- --ignored --nocapture

export NAM_REFERENCE_RENDER_DIR=/home/fabio/refs/renders-0.8.1
export NAM_METRICS_JSONL=/home/fabio/refs/reference-parity-0.8.1.jsonl
/home/fabio/NAM/.agents/scripts/mem-guard.sh cargo test --locked --features testing --test reference_parity_harness_test external_reference_parity -- --ignored --nocapture
```

Expected: the control passes. The external run prints and records metrics for P01 to P04 and then fails with `gaps=["P05: ..."]`, because there is no ConvNet fixture. That failure is the current harness contract, not a comparison failure. The JSONL file contains the metrics.

### 9.7 Report

Record: the reference commit and submodule pins; the SHA-256 of the `.vst3`; the Visual Studio and MSBuild versions; the host name and version; the pairing table actually used; the JSONL path; the GAP list; and the limitations of section 10. Do not state pass or fail for the external comparison, because this document defines no thresholds.

## 10. Declared Limitations

Every report must state:

- The comparison covers scenarios P01 to P04 with the synthetic `sweep` and `burst` signals. P05 is GAP and P06 is not a DSP parity cell.
- The signals are not DI recordings. Neither the tone stack, the graphical interface, nor session state is covered.
- The reference used is the one whose commit and binary hash are reported. Reports must use the official v0.8.1 reference (`635c4ad3`), not another release.
