<!--
SPDX-License-Identifier: GPL-3.0-or-later
Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
-->

# NAM-Plug

![License](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg) ![Rust](https://img.shields.io/badge/Rust-1.99%2B-orange.svg) ![Format](https://img.shields.io/badge/Format-CLAP%201.2%2B-brightgreen.svg) ![Version](https://img.shields.io/badge/Version-1.3.0-informational.svg) ![GUI](https://img.shields.io/badge/GUI-Slint%201.19%20%7C%20FemtoVG%20%7C%20X11%20Embedded%20%2F%20Floating-blueviolet.svg) ![Latency](https://img.shields.io/badge/Latency-Zero--Added%20%2F%20Sub--ms-red.svg) ![RT-Safe](https://img.shields.io/badge/RT--Safe-Zero--Alloc%20%7C%20Zero--Locks-brightgreen.svg) ![SIMD](https://img.shields.io/badge/SIMD-AVX2%20x86--64--v3-blueviolet.svg) ![Models](https://img.shields.io/badge/Models-WaveNet%20A1%20A2%20%7C%20LSTM%20%7C%20ConvNet-success.svg) ![Parity](https://img.shields.io/badge/Parity-Dual--Oracle%20110--150dB%20SNR-success.svg)

**NAM-Plug** is a high-performance, ultra-low latency CLAP (CLever Audio Plug-in) audio plugin for real-time [Neural Amp Modeler (NAM)](https://www.neuralampmodeler.com/) simulation on Linux DAWs (Bitwig Studio, REAPER, Fender Studio Pro, etc.).

Powered directly by the [`NeuralAmpModeler-rs`](https://github.com/fabiohl/NeuralAmpModeler-rs) neural DSP engine, NAM-Plug brings world-class guitar amplifier and pedal modeling into modern Linux music production—combining **strict zero-allocation real-time safety**, SIMD AVX2/FMA vectorization, sub-millisecond audio determinism, and near-bit-exact dual-oracle numerical fidelity on covered models.

Whether tracking live guitar with sub-millisecond roundtrip latency or producing dense, multi-track studio sessions, NAM-Plug delivers uncompromising sonic accuracy and rock-solid stability.

## 🌟 Why Choose NAM-Plug?

* **Pristine Tone & Proven Parity:** Validated in the core engine against canonical C++ NAMCore (`v0.6.0`) and double-precision $f64$ oracles on covered fixtures ($136.4\text{ dB}$ SNR for WaveNet Standard, $150.3\text{ dB}$ for ConvNet ReLU, $110.0\text{–}121.0\text{ dB}$ for covered LSTM captures; see the engine [`cpp_parity_map.md`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/cpp_parity_map.md) for scope and exclusions such as LSTM 192 kHz; the current Core pin is `v0.6.2` and historical results do not themselves certify it).
* **Hard Real-Time Determinism:** Zero heap allocations, zero locks, and zero blocking syscalls on the audio thread. Designed to avoid dropouts; no universal guarantee of glitch-free or xrun-free operation.
* **Modern Linux DAW Native:** Native CLAP 1.2+ implementation featuring a hardware-accelerated Slint GUI with **native X11 XEmbed host panel embedding**, sample-accurate automation, dynamic latency compensation (PDC), and zero-friction Flatpak extension support.

---

## 🎨 Visual Overview & Interface

![NAM-Plug GUI](docs/gui_main.png)

*The hardware-accelerated Slint interface running inside a Linux DAW. Organized into five ergonomic zones:*

1. **Asset Selection & Identity (Left Panel):** Load `.nam` / `.namb` neural amp models in the **AMP MODEL** card and either `.wav` speaker cabinet impulse responses (IRs) or 1-in/1-out or 1-in/2-out `.nam` / `.namb` neural cabinet models in the exclusive **CABINET** card (with selectable `Loudness` / `RMS` / `Preserved` / `Peak` / `Legacy` IR level policy and independent `ON` / `BYP` cabinet bypass), accompanied by the SIMD badge (`AVX2+FMA`) and version info.
2. **Analog Gain, Gate, Calibration & Quality Stages (Center Panel):** Input trim ($-24\text{ to }+24\text{ dB}$), Output level ($-48\text{ to }+24\text{ dB}$), integrated noise gate ($-90\text{ to }0\text{ dB}$, `"OFF"` at `-90.0 dB`) with a dedicated `Gate Active` ON/OFF enable (independent from the attenuation LED and keyboard reachable), selectable topology (`Sil` block-RMS silence gate or `Mus` C++-reference quadratic downward expander) and dynamic LED indicator, anti-aliasing oversampling (`Off`, `2×`, `4×`), activation precision (`Std` vs `Fast`), Input Calibration (`CAL IN` toggle + `-60.0 to +60.0 dBu` stepper), and Output Mode (`Raw` / `Norm` / `Cal`).
3. **Dual-Stage Precision Metering:** Dual stereo/mono input (post-trim, pre-model) and output (post-gain) level meters with simultaneous IEC 60268-10 Type I quasi-peak ballistics, solid inner EWMA RMS cores ($\tau = 300\text{ ms}$), 2-second peak-hold bars, and independent latching IN CLIP / OUT CLIP indicators with click-to-reset.
4. **Master Bypass:** Hardware toggle switch transitioning cleanly between `DSP ACTIVE` and `BYPASS` via a 64-sample click-free crossfade.
5. **Real-Time Telemetry Bar (Footer):** Live status reporting sample rate (`SR`), buffer size (`BUF`), latency (`LAT`), channel layout (`CH`), DSP load percentage (`% DSP` with overload/XRUN alert LED and tooltip), contextual alert pill, and window backend.

---

## ⚡ Key Architectural Highlights

* **Pure Rust & Strict Real-Time Determinism:** Inherits the hard real-time safety guarantees of `NeuralAmpModeler-rs`. The audio processing callback performs zero heap allocations, zero heap deallocations, and zero mutex locks (audited via `CountingAllocator`). Dropped models, IRs, and oversampling buffers retire asynchronously through a 3-tier lock-free SPSC garbage-collection cascade (*SPSC queue → 16-slot parking lot → overflow ring buffer*) with rollback guards.
* **SIMD AVX2 Vectorization & Zero-Vtable Dispatch:** Enforces the `x86-64-v3` (AVX2/FMA/BMI2) instruction set baseline. Compute kernels employ tap-major memory layouts and `sum0..sum3` instruction-level parallelism unrolling. Static monomorphization via `dispatch_simd!` eliminates virtual function tables (vtables) and indirect function pointers from the audio path.
* **Dual-Oracle Numerical Parity:** Formally validated in the core engine against canonical C++ NAMCore (`v0.6.0`, $f32$) and double-precision ($f64$) mathematical oracles across 35 fidelity baselines (defined in the core engine's [`docs/quality-contract_x86_zen3_laptop.json`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/quality-contract_x86_zen3_laptop.json)). Representative covered fixtures include `BossWN-standard` (ESR $2.31 \times 10^{-14}$, SNR $136.4\text{ dB}$, MR-STFT $6.46 \times 10^{-6}$), `convnet_relu` (ESR $9.33 \times 10^{-16}$, SNR $150.3\text{ dB}$), and `BossLSTM-1×16` (ESR $8.51 \times 10^{-12}$, SNR $110.7\text{ dB}$). Engine baselines are distinct from host CLAP integration tests (`tests/clap/clap_parity_multi_sr.rs`).
* **Native CLAP 1.2+ Standard Integration:** Built directly upon the `clack` framework, exposing a clean, translation-free CLAP implementation. Fully supports sample-accurate parameter automation across 19 host parameters, project state persistence (`StateEnvelope` v4 JSON serialization with SHA-256 asset verification), host latency reporting with dynamic PDC (`clap_plugin_latency`), 17 host extensions (`audio-ports`, `audio-ports-config`, `audio-ports-config-info`, `audio-ports-activation`, `configurable-audio-ports`, `params`, `state`, `state-context`, `latency`, `track-info`, `remote-controls`, `param-indication`, `preset-load`, `render`, `tail`, `timer-support`, `gui`), and a CLAP Preset Discovery factory supporting both `Location::File` and `Location::Plugin`.
* **Hardware-Accelerated Slint GUI with Native X11 Embedding:** Declarative user interface rendered via FemtoVG / OpenGL with **native X11 XEmbed host panel embedding** into Bitwig Studio and REAPER, plus X11 floating and experimental Wayland floating window support. A single process-shared event-loop thread polls lock-free atomic view models at 60 Hz (relaxing to 30 Hz in silence) with 0% audio thread overhead.
* **Complete Integrated Tone Pipeline:** Includes a native 256-phase minimum-phase Kaiser sinc resampler ($0.7\text{–}1.3\text{ µs}$ execution, design target $>105\text{ dB}$ stopband above the transition band, 0 pre-ringing) adapting any model sample rate to host rates (44.1, 48, 96, 192 kHz), an exclusive cabinet slot supporting Uniform-Partitioned Overlap-Save (UPOLS) FFT `.wav` IR convolution ($1.3\text{ µs}$ for 512-sample IRs) or 1-in/1-out or 1-in/2-out `.nam`/`.namb` neural cabinet models with independent latency-aligned bypass, selectable `Silence`/`Musical` noise gate, input calibration/output normalization modes, a 5 Hz post-IR DC blocker, a zero-latency output safety limiter (`Off`/`Clamp`/`SoftClip`), polyphase half-band oversampling (2×/4×), and branchless crossfaded master bypass (64-sample ramp, about 1.3 ms at 48 kHz).
* **Binary `.namb` v2 Container Support:** Loads pre-transposed binary models (Gate-Major LSTM, Interleaved-4 WaveNet) with IEEE 802.3 CRC32 integrity validation, slashing model loading and hot-swap times from $\sim 50\text{ ms}$ to $< 1\text{ ms}$.
* **Sandbox-Ready Dual-Stack Flatpak Extension:** Distributed as an official Flatpak extension (`org.freedesktop.LinuxAudio.Plugins.NAMPlug`) targeting both `26.08` (canonical) and `25.08` (compatibility) `org.freedesktop.LinuxAudio.BaseExtension` branches simultaneously, providing automatic discovery in sandboxed DAWs (Fender Studio Pro, Bitwig Studio, REAPER) without compromising filesystem security.

---

## 🥊 Feature Showcase

| Feature / Attribute            | Technical Implementation                                                                                                                         | Benefit & Impact                                                                                                                                                                                |
|:------------------------------ |:------------------------------------------------------------------------------------------------------------------------------------------------ |:----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Inference Topologies**       | WaveNet (A1/A2), LSTM (1- & 2-layer), ConvNet, Linear FIR/FFT, Sequential                                                                        | Native Rust speed for `1→1` and `1→2` external amp/cabinet routes (`Sequential 1→2→1` accepted; multi-input, `>2`-out, and inconsistent-container MIMO rejected off-RT)                         |
| **Plugin Standard**            | Native CLAP 1.2+ via `clack-plugin` & `clack-extensions`                                                                                         | Zero translation layer; sample-accurate automation, dynamic PDC, and full state saving                                                                                                          |
| **RT Determinism**             | Zero heap alloc/free, zero mutex locks, 3-tier lock-free GC cascade                                                                              | Designed for dropout-free audio under sub-millisecond buffer sizes (32–64 samples); see the measured evidence in the engine docs                                                                |
| **SIMD Acceleration**          | Mandatory `x86-64-v3` (AVX2/FMA) baseline; static `dispatch_simd!` dispatch                                                                      | WaveNet Standard ≈ 41.8 µs / LSTM 1×16 ≈ 6.8 µs per 64-sample block (Ryzen 7 5700U)                                                                                                             |
| **Dual-Oracle Parity**         | Core engine validated against C++ NAMCore `v0.6.0` ($f32$) and $f64$ on covered fixtures                                                         | Near-bit-exact fidelity ($110\text{–}150\text{ dB}$ SNR across covered LSTM/WaveNet/ConvNet fixtures; non-zero ESR)                                                                             |
| **Native Polyphase Resampler** | 256 phases × 64 taps Kaiser sinc resampler (minimum-phase cepstrum)                                                                              | Multi-rate conversion; design target >105 dB stopband above the transition band, measured roundtrip ripple 0.042–0.048 dB over 20 Hz–16 kHz (engine `docs/audio_fidelity_map.md`) in 0.7–1.3 µs |
| **Exclusive Cabinet Slot**     | UPOLS FFT convolution (`.wav` IR) or `1→1`/`1→2` neural cabinet (`.nam`/`.namb`, including post-stack head); `IrLevelPolicy`; `PARAM_CAB_BYPASS` | Ultra-low-overhead cabinet simulation ($1.3\text{ µs}$ for 512-sample IRs) with latency-aligned bypass                                                                                          |
| **Anti-Aliasing Oversampling** | Sample-Rate-Independent (SRI) polyphase banks + half-band FIR filters (`Off`, `2×`, `4×`, >100 dB stopband)                                      | Suppresses high-gain foldover aliasing ("digital fizz") while preserving native amp tone and level (`Linear` auto-bypasses at 0 latency)                                                        |
| **Activation Precision**       | `Standard` (exact Taylor minimax) vs `Fast` (Padé polynomial approximations)                                                                     | User-selectable balance between floating-point precision (+89.5 dB SNR) and CPU cycles                                                                                                          |
| **Signal Conditioning**        | Loudness-normalized IR policy; 5 Hz `f64` DC blocker; `Off`/`Clamp`/`SoftClip` output limiter; smoothed gains                                    | Musical, click-free chain with explicit DC removal and safe output headroom                                                                                                                     |
| **Graphical User Interface**   | Slint 1.19 declarative UI (FemtoVG/OpenGL via `winit`)                                                                                           | Native X11 XEmbed embedding, X11/Wayland floating fallback (Wayland experimental), 60/30 Hz dual IN/OUT VU metering                                                                             |
| **Denormal Armor**             | Symmetric −220 dBFS dither injection + hardware MXCSR FTZ/DAZ                                                                                    | Eliminates 10–100× CPU microcode penalties during digital silence with zero net DC drift                                                                                                        |
| **Bypass Crossfader**          | 64-sample crossfade ramp (about 1.3 ms at 48 kHz) with branchless FMA loop & phase compensation                                                  | Smooth, pop-free transitions with zero phase cancellation                                                                                                                                       |
| **Dynamic Latency (PDC)**      | Cold-path cached effective latency with dynamic `clap_plugin_latency`                                                                            | Instant host Plugin Delay Compensation with 0 per-block audio thread overhead                                                                                                                   |
| **Binary `.namb` v2 Format**   | Pre-transposed memory layout (Gate-Major LSTM, Interleaved-4 WaveNet) with CRC32                                                                 | Reduces model loading and DAW track hot-swap time from ~50 ms to $< 1\text{ ms}$                                                                                                                |
| **Flatpak Extension**          | `org.freedesktop.LinuxAudio.Plugins.NAMPlug` (dual-stack `26.08` & `25.08`)                                                                      | Seamless loading in sandboxed Flatpak DAWs without host filesystem holes                                                                                                                        |
| **Release Optimization**       | A/B ceremony (`ab-opt-ceremony.sh`) gating PGO / optional BOLT, codegen guard & receipt chain                                                    | Empirical optimization promotion, zero-alloc/div codegen checks, and cryptographic SHA-256 certification                                                                                        |

---

## 🧠 Supported Neural Architectures

| Architecture   | Supported Configurations                                  | Dynamic Fallback  | Notes                                                                                   |
|:-------------- |:--------------------------------------------------------- |:----------------- |:--------------------------------------------------------------------------------------- |
| **WaveNet A1** | Standard (CH=16), Lite (12), Feather (8), Nano (4)        | `WaveNetModelDyn` | Dilated causal 1D convs, gated tanh/sigmoid                                             |
| **WaveNet A2** | Full (CH=8), Lite (CH=3), Cascade                         | `WaveNetA2Dyn`    | Headroom-optimized modern NAM architecture                                              |
| **LSTM**       | 10 profiles: 1-layer (hidden 3–40), 2-layer (hidden 8–24) | `LstmModelDyn`    | Pre-transposed gate-major SIMD GEMV kernels; multi-I/O                                  |
| **ConvNet**    | Causal Conv1D + BatchNorm1D + activation                  | —                 | Fast feed-forward models; grouped conv & multi-I/O                                      |
| **Linear**     | Direct FIR or Partitioned FFT convolution                 | —                 | Clean tone equalization & linear filters (`1→1`/`1→2` host routes)                      |
| **Sequential** | Composite multi-stage pipeline                            | —                 | Serial composition with `1→1` or `1→2` external I/O (including `1→2→1` interior stages) |
| **Slimmable**  | Multi-submodel bundles with runtime quality transitions   | —                 | Adaptive compute bundles with dynamic crossfading                                       |

---

## 🏆 Measured Audio Fidelity & Real-Time Performance

### Dual-Oracle Parity & Perceptual Validation

Accuracy is tracked in the core engine against two co-equal reference oracles across 35 fidelity baselines (defined in [`quality-contract_x86_zen3_laptop.json`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/quality-contract_x86_zen3_laptop.json)), separate from host CLAP integration checks (`tests/clap/clap_parity_multi_sr.rs`):

1. **Canonical C++ NAMCore Reference (`v0.6.0`, $f32$):** Verifies tolerance-bounded behavioral parity (non-zero ESR) on covered WaveNet, LSTM, ConvNet, and Linear fixtures. The historical baseline excludes LSTM at 192 kHz; it does not by itself certify the current Core `v0.6.2` pin or plugin behavior.
2. **Double-Precision Reference ($f64$):** Quantifies numerical ideality and isolates floating-point rounding divergence where supported by the `f64` oracle.

| Covered Baseline Fixture   | Error-to-Signal Ratio (ESR) | Signal-to-Noise Ratio (SNR) | Multi-Resolution STFT |
|:-------------------------- |:--------------------------- |:--------------------------- |:--------------------- |
| **`BossWN-standard`**      | $2.31 \times 10^{-14}$      | $136.4\text{ dB}$           | $6.46 \times 10^{-6}$ |
| **`WaveNet A2-FiLM-Full`** | $1.20 \times 10^{-14}$      | $139.2\text{ dB}$           | $7.13 \times 10^{-6}$ |
| **`convnet_relu`**         | $9.33 \times 10^{-16}$      | $150.3\text{ dB}$           | $8.14 \times 10^{-7}$ |
| **`lstm` (Official 1×3)**  | $7.86 \times 10^{-13}$      | $121.0\text{ dB}$           | $3.08 \times 10^{-5}$ |
| **`BossLSTM-1×16`**        | $8.51 \times 10^{-12}$      | $110.7\text{ dB}$           | $2.82 \times 10^{-5}$ |

*Covered baseline fixtures satisfy spectral convergence and LUFS loudness constancy tolerances within floating-point precision; this does not establish zero-ESR bit identity, universal parity across community topologies, or equivalence to Core `v0.6.2` or the complete reference plugin.*

### 1. Isolated DSP Engine Microbenchmarks (`NeuralAmpModeler-rs`)

Execution times measured per **64-sample block at 48 kHz** ($1.33\text{ ms}$ real-time deadline budget) on an AMD Ryzen 7 5700U (`x86-64-v3` AVX2 baseline, `rustc 1.99.0`):

| Component / Profile                           | Execution Time | RT Budget Used | Theoretical Tracks per Core |
|:--------------------------------------------- |:-------------- |:-------------- |:--------------------------- |
| **WaveNet Standard (CH=16)**                  | **41.8 µs**    | 3.1%           | ~31 tracks                  |
| **WaveNet Lite (CH=12)**                      | **57.2 µs**    | 4.3%           | ~23 tracks                  |
| **WaveNet Feather (CH=8)**                    | **20.1 µs**    | 1.5%           | ~66 tracks                  |
| **WaveNet Nano (CH=4)**                       | **18.3 µs**    | 1.4%           | ~72 tracks                  |
| **WaveNet A2 Full (CH=8)**                    | **19.8 µs**    | 1.5%           | ~67 tracks                  |
| **WaveNet A2 Lite (CH=3)**                    | **14.0 µs**    | 1.1%           | ~95 tracks                  |
| **LSTM 1-Layer (Hidden=16)**                  | **6.8 µs**     | 0.5%           | ~195 tracks                 |
| **LSTM 2-Layer (Hidden=8)**                   | **7.6 µs**     | 0.6%           | ~175 tracks                 |
| **ConvNet**                                   | **9.5 µs**     | 0.7%           | ~140 tracks                 |
| **Linear FIR (RF=4 Direct)**                  | **0.13 µs**    | 0.01%          | >1,000 tracks               |
| **DSP Resampler (44.1 → 48 kHz)**             | **1.3 µs**     | 0.10%          | >1,000 tracks               |
| **Cabinet IR Convolver (UPOLS 512)**          | **1.3 µs**     | 0.10%          | >1,000 tracks               |
| **Full Pipeline Base (Model + CabSim)**       | **42.8 µs**    | 3.2%           | ~31 tracks                  |
| **Full Pipeline HQ (Model + CabSim + 4× OS)** | **174.4 µs**   | 13.1%          | ~7 tracks                   |

### 2. End-to-End CLAP Plugin Binary Certification (`nam_plug.clap`)

In addition to core DSP benchmarks, the distributed release artifact (`~/.clap/nam_plug.clap`) undergoes automated real-time certification via `nam_perf_guard certify` under realistic DAW host conditions (event queues, parameter smoothing, crossfading, buffer routing) using the build selected by the empirical A/B optimization ceremony (`utils/ab-opt-ceremony.sh`, promoting PGO / optional LLVM-BOLT only when proven):

| Host Scenario / Topology        | Block Size  | p50 Latency  | p99 Latency  | Deadline Budget | Budget Used (p50 / p99) | Headroom  | Certification Status |
|:------------------------------- |:----------- |:------------ |:------------ |:--------------- |:----------------------- |:--------- |:-------------------- |
| **WaveNet A1 Standard**         | 64 samples  | **102.2 µs** | **111.8 µs** | 1.33 ms         | 7.7% / 8.4%             | **90.1%** | ✅ PASS (Certified)  |
| **WaveNet A1 Standard**         | 128 samples | **201.4 µs** | **219.5 µs** | 2.67 ms         | 7.6% / 8.2%             | **90.3%** | ✅ PASS (Certified)  |
| **WaveNet A2 Slimmable**        | 64 samples  | **49.9 µs**  | **60.1 µs**  | 1.33 ms         | 3.7% / 4.5%             | **94.7%** | ✅ PASS (Certified)  |
| **LSTM 1×3**                    | 64 samples  | **12.4 µs**  | **19.9 µs**  | 1.33 ms         | 0.9% / 1.5%             | **98.2%** | ✅ PASS (Certified)  |
| **CLAP Passthrough (No Model)** | 64 samples  | **2.3 µs**   | **2.4 µs**   | 1.33 ms         | 0.17% / 0.18%           | **99.8%** | ✅ PASS (Certified)  |

> [!TIP]
> **What This Means In Your DAW:**
> Even under worst-case p99 spikes with a heavy WaveNet A1 amplifier model, NAM-Plug consumes less than **8.4%** of a 64-sample buffer deadline ($1.33\text{ ms}$ at 48 kHz). The CLAP plugin wrapper overhead is only **2.3 µs**, leaving over **90% of your CPU budget** free for synths, mixing consoles, and complex FX chains.

**Functional CI smoke:** the hosted `long.yml` workflow builds the distributed `target/dist/nam_plug.clap` and then runs `nam_perf_guard smoke --clap target/dist/nam_plug.clap` alongside `cargo bench --bench clap_bench -- --test` and `cargo bench --bench multichannel_clap -- --test` (building `nam_perf_guard` first in release mode). `smoke` loads the shipped artifact and exercises every canonical scenario with short warmup/measurement windows, failing closed on load/process/probe errors while making **no** latency or deadline assertion (those remain operator-only on an isolated core).

---

## 🎛️ Beginner's Guide & DAW Workflow

New to Neural Amp Modeler or guitar amp simulation? Here is everything you need to get up and running in minutes.

### 1. Understanding the Guitar Tone Signal Chain

In guitar production, an authentic recorded amp tone consists of two distinct components:

1. **The Amplifier Head (`.nam` / `.namb` file):** Captures the nonlinear tube saturation, distortion harmonics, EQ tone stack, and compression of the physical guitar amp or overdrive pedal.
2. **The Speaker Cabinet (`.wav` Impulse Response or 1×1/1×2 `.nam` / `.namb` Neural Cabinet):** Captures the acoustic frequency curve, cone resonance, microphone type, and placement of the physical speaker cabinet.

> [!IMPORTANT]
> **Pair Your Amp Model with a Cab IR!**
> An amp model without a speaker cabinet IR will sound harsh and fizzy (like plugging an amp head directly into a PA mixer). Unless your `.nam` file is labeled as a *"Full Rig"* (which bundles both amp and cabinet), **always load both a Model and a Cabinet IR**.

### 2. Where to Find Free Community Models & IRs

* **[TONE3000](https://tone3000.com/):** Thousands of curated community captures of boutique tube amps, vintage heads, bass rigs, and overdrive pedals.
* **[NeuralAmpModeler.com](https://www.neuralampmodeler.com/):** The official home and model repository for the NAM ecosystem.
* **Cabinet Stage (Single Exclusive Slot):** Accepts either a standard PCM or 32-bit float mono `.wav` speaker impulse response (44.1 kHz, 48 kHz, or 96 kHz) via UPOLS convolution **or** a 1-in/1-out or 1-in/2-out neural cabinet model (`.nam` / `.namb`, at unity gain, keeping a dedicated independent bypass toggle).

### 3. Quick-Start Step-by-Step

```text
[Dry Guitar DI] ➔ [INPUT Gain] ➔ [GATE] ➔ [Neural Model (.nam)] ➔ [Cab Slot (.wav | .nam/.namb)] ➔ [OUTPUT Gain] ➔ [DAW Track]
```

1. **Insert NAM-Plug:** Add NAM-Plug as an audio effect on your dry guitar or bass track. Set your audio interface gain so your guitar's strongest picking hits around **-18 to -12 dBFS**.
2. **Load an Amp Model:** Click **`LOAD .NAM`** in the AMP MODEL card and select your `.nam` or `.namb` file.
3. **Load a Cabinet (.wav or .nam/.namb):** Click **`LOAD CAB`** in the CABINET card and select either a `.wav` speaker impulse response or a 1-in/1-out or 1-in/2-out neural cabinet model (`.nam` / `.namb`) in the single exclusive slot (loading one asset atomically replaces any active cabinet asset, showing a `WAV`, `NAM`, or `NAMB` format badge and disambiguated `parent/file.ext` label, while preserving the previous cabinet on failure).
   * For `.wav` IRs, use the **IR level policy** control to select loudness normalization (production default), RMS or peak normalization, preserved WAV amplitude, or legacy C++ plugin level scaling (`legacy-nam-plugin`, $10^{-18/20} \times 48000 / f_s$). Neural cabinet models (`.nam`/`.namb`) ignore amp calibration and `IrLevelPolicy`, always running at unity gain (and add neural inference CPU/latency when active).
   * Click the cabinet **`ON` / `BYP`** toggle (`PARAM_CAB_BYPASS`) at any time to bypass only the cabinet stage with click-free 64-sample cosine crossfading and constant PDC latency.
4. **Dial in Gain Staging & Calibration:**
   * Adjust **`INPUT`** ($-24\text{ to }+24\text{ dB}$, default `0.0 dB`) to feed the model the right amount of drive.
   * Adjust **`OUTPUT`** ($-48\text{ to }+24\text{ dB}$, default `0.0 dB`) to balance levels with your overall mix.
   * Hold **`Shift`** while dragging or scrolling any knob for `0.1×` fine-tuning, and double-click a knob to reset it to its default.
   * Toggle **`CAL IN`** and step the **`dBu`** reference (`-60.0` to `+60.0 dBu`, default `12.0 dBu`) to align your audio interface's 0 dBFS headroom with model metadata, and choose **`Out`** (`Raw`, `Norm` default, or `Cal`).
   * Watch the dual IN/OUT tricolor meters and click either **`IN CLIP`** or **`OUT CLIP`** indicator to reset it if digital clipping occurs.
5. **Set the Noise Gate:** New instances start with the gate inactive, threshold `-70 dB`, and **Musical** mode selected. Enable **`Gate Active`** in the GUI or through the host's parameter controls or automation, then adjust the threshold to reduce pickup hum or high-gain hiss. Toggle **`Gate Profile`** (`PARAM_GATE_PROFILE`, id `18`) to apply the `-80 dB` profile without overwriting your saved base threshold or enable state. The gate indicator reports attenuation rather than the enable state. Musical mode applies continuous downward expansion post-model / pre-CabSim IR; Silence mode provides CPU-skipping shutoff.
6. **Choose Oversampling (`Off` / `2×` / `4×` SRI):**
   * **Why it matters musically:** Nonlinear amp saturation generates harmonics above the 24 kHz Nyquist limit (at 48 kHz) that fold back as inharmonic "digital fizz," metallic harshness, or downward-pitching artifacts during high-gain leads and bends. Oversampling raises the ceiling to 96 kHz (`2×`) or 192 kHz (`4×`) and attenuates >100 dB above the audible band before downsampling. With **Sample-Rate-Independent (SRI)** polyphase banks, `(1,1)` and Dual-Mono models keep their exact native tone and output level (no +1/+2 octave shift).
   * **`Off` (Default / Live Mode):** Zero added latency (`0` samples); ideal for cleans, light crunch, and ultra-low-latency tracking.
   * **`2×` (`+12` native samples):** Cleans up most high-gain fizz and upper-fret harshness at moderate CPU cost.
   * **`4×` (`+18` native samples):** Maximum smoothness for screaming high-gain leads and dense mixes (`Linear` models bypass automatically at `0` latency; coupled `(1,2)` models are supported directly by SRI polyphase banks, while multi-input `(2,1)`/`(2,2)` topologies fall back to `Off` without rate-shift).
7. **Select Activation Math Mode:**
   * **`Std` (Standard / Default):** Exact precision Taylor minimax math (+89.5 dB SNR).
   * **`Fast`:** Padé polynomial approximation, reducing CPU consumption on dense sessions.
8. **Bypass / Active:** Toggle the **Bypass** switch at any time to audition your raw tone. Transitions use a 64-sample crossfade ramp (about 1.3 ms at 48 kHz) with no clicks or pops.

### 4. Reading the Real-Time Telemetry Bar (Footer)

The footer displays instantaneous DSP telemetry polled at 60 Hz (relaxing to 30 Hz in silence):

| Readout       | What It Means                        | Ideal Value / Behavior                                                           |
|:------------- |:------------------------------------ |:-------------------------------------------------------------------------------- |
| **`SR`**      | Current host sample rate             | `44100 Hz`, `48000 Hz`, `96000 Hz`                                               |
| **`BUF`**     | Quantum block size received from DAW | `64 spl`, `128 spl`, `256 spl`                                                   |
| **`LAT`**     | Latency added by the plugin          | `0 spl (0.0 ms)` in live mode (no IR/resampling/OS); updates dynamically for PDC |
| **`CH`**      | Negotiated audio channel layout      | `Mono` (Config 0) or `Stereo` (Config 1)                                         |
| **`% DSP`**   | % of audio deadline budget consumed  | Typically `3% – 12%`; red LED lights up if XRUN occurs                           |
| **`ALERT`**   | Contextual diagnostic status pill    | Blank in normal operation; displays fault/warning text                           |
| **`BACKEND`** | Active window display backend        | `X11 (Embedded)`, `X11 (Floating)`, `Wayland (Floating)`                         |

### 5. Metering Architecture & Ballistics

NAM-Plug features a dual-stage input and output metering system designed for precise gain-staging:

* **Input Metering (IN):** Tapped **post-trim / pre-model** (immediately after the input gain knob and smoother, before entering the noise gate and neural model). This allows the performer to gauge the actual drive level fed into the neural network, matching the canonical C++ reference input pointer (`mInputPointers`).
* **Output Metering (OUT):** Tapped **post-gain / post-cabsim** at the final stage before passing audio to the DAW host.
* **Ballistics & Visual Representation:**
  * **Peak Bar:** Quasi-peak level with responsive exponential release (`BALLISTICS_DECAY_RATE = 0.962` at 60 Hz, ≈ 20 dB decay in ~1.0 s, tuned from IEC 60268-10 Type I ballistics), rendered as a semi-transparent outer bar.
  * **RMS Core:** Continuous energy level smoothed via a single-pole leaky EWMA integrator with $\tau = 300\text{ ms}$ (matching `IPeakAvgSender` ballistics), rendered as a solid high-contrast inner bar.
  * **Peak Hold:** 2-second (120 frames at 60 Hz) floating marker with instant attack and smooth linear drop.
  * **Digital Clip Indicators:** Separate, latching `IN CLIP` and `OUT CLIP` warning buttons with touch/click reset. Both detect magnitudes strictly above 1.0 (0 dBFS): an exact ±1.0 does not trigger either indicator; the next representable `f32` above 1.0 does. `IN CLIP` taps the post-trim input (pre-model); `OUT CLIP` taps the post-gain output peak.

---

## 🎛️ DSP Design Boundaries & Deliberate Architectural Decisions

To maintain real-time determinism, modularity, and zero-allocation execution, certain features found in other guitar plugins are deliberately omitted while targeted zero-latency conditioning stages are built in:

1. **Omitted — Integrated Tone Stack (EQ):**
   Unlike all-in-one plugin suites, NAM-Plug deliberately omits an internal 3-band post-model tone stack (Bass/Mid/Treble). In professional digital audio workstation (DAW) workflows, tone shaping, parametric equalization, and dynamic notch filtering are best handled by dedicated, high-resolution EQ plugins (e.g., FabFilter Pro-Q, ReaEQ, or Bitwig EQ+) placed before or after NAM-Plug. Neural models captured from physical amplifiers already embody the exact tone stack settings dialed in during the capture session.
2. **Omitted — True-Peak Look-Ahead Limiter:**
   True-peak look-ahead limiting remains a standalone-pipeline-only feature so the plugin never introduces hidden Plugin Delay Compensation (PDC). Instead, `Output Limit` (default `Off`) offers zero-latency `Clamp` and `SoftClip` safety policies.
3. **Included — Post-Cabinet DC Blocker:**
   Starting with 1.3.0 (introduced in `StateEnvelope` v3, persisted in the current v4), NAM-Plug inserts a transparent 5 Hz `f64` TDF-II DC blocker after the cabinet and before output calibration, enabled by default and exposed as the `DC Blocker` CLAP parameter. It removes speaker/room DC without audible bass loss and without adding host PDC.

---

## 🛠️ System Prerequisites

| Requirement          | Specification                                                                     | Verification Command |
|:-------------------- |:--------------------------------------------------------------------------------- |:-------------------- |
| **Operating System** | Linux (Kernel $\ge 6.3$ or backport with `MFD_NOEXEC_SEAL`)                        | `uname -r`           |
| **CPU Architecture** | `x86_64` with AVX2/FMA/BMI2 (`x86-64-v3` baseline); `aarch64` (NEON) CI-validated | `lscpu`              |
| **Rust Toolchain**   | $\ge 1.99.0$ (Edition 2024)                                                       | `rustc --version`    |
| **CLAP Host / DAW**  | Bitwig Studio, REAPER, Fender Studio Pro, etc.                                    | Host application     |
| **System Libraries** | Build tools, CMake, X11, OpenGL development headers                               | See command below    |

> **MSRV Policy:** `rust-version = "1.99.0"` in `Cargo.toml` is the guaranteed public MSRV promise. The project builds and validates on stable Rust.

### Install System Dependencies (Debian / Ubuntu / Pop!_OS)

```bash
sudo apt update && sudo apt install -y build-essential pkg-config cmake libgl1-mesa-dev libx11-dev libxcursor-dev libxcb1-dev libxkbcommon-dev
```

For running the full local lint, AppStream metadata, and headless GUI test suites (`utils/lints.sh` and `utils/tests-long.sh`), also install:

```bash
sudo apt install -y libxkbcommon-x11-dev libfontconfig1-dev binutils appstream xvfb
```

---

## 🚀 Installation & Setup

### Method 1: Flatpak Plugin Extension (Recommended for Flatpak DAWs)

NAM-Plug supports a **dual-stack** packaging architecture targeting both `26.08` and `25.08` runtime branches simultaneously:

```bash
# For modern DAWs on runtime 26.08 (e.g., Fender Studio Pro 8):
flatpak install --user --reinstall target/dist/nam-plug-1.3.0-linux-x86_64.flatpak

# For stable DAWs on runtime 25.08 (e.g., Bitwig Studio, REAPER):
flatpak install --user --reinstall target/dist/nam-plug-1.3.0-linux-x86_64-25.08.flatpak
```

Both branches can coexist side by side without conflicts:

```bash
flatpak list --runtime | grep NAMPlug
```

Compatible DAWs automatically mount the matching branch at `/app/extensions/Plugins/clap/nam_plug.clap` on startup — no manual filesystem permissions or sandbox holes required.

To inspect the installed files per branch:

```bash
ls -la ~/.local/share/flatpak/runtime/org.freedesktop.LinuxAudio.Plugins.NAMPlug/x86_64/26.08/active/files/clap/
ls -la ~/.local/share/flatpak/runtime/org.freedesktop.LinuxAudio.Plugins.NAMPlug/x86_64/25.08/active/files/clap/
```

To uninstall:

```bash
flatpak uninstall --user org.freedesktop.LinuxAudio.Plugins.NAMPlug
```

### Method 2: Direct Build from Source (`cargo build`)

> [!NOTE]
> **Host Memory Management:**
> On systems with constrained RAM, configure `CARGO_BUILD_JOBS` in your host shell profile (e.g. `~/.bashrc`) to prevent memory exhaustion during parallel codegen.
>
> [!NOTE]
> **Engine Dependency & C++ Parity Checkout:** `Cargo.toml` resolves `NeuralAmpModeler-rs = "5.0.0"` from crates.io, so standard builds do not require a sibling engine checkout. A sibling checkout at `../NeuralAmpModeler-rs` is still used by `fuzz/Cargo.toml` (which patches crates.io locally) and for optional local C++ parity oracle provisioning. The engine revision expected by release tooling is pinned in `variables.env` (`ENGINE_COMMIT`):
>
> ```bash
> git clone https://github.com/fabiohl/NeuralAmpModeler-rs ../NeuralAmpModeler-rs
> git -C ../NeuralAmpModeler-rs checkout "$(sed -n 's/^ENGINE_COMMIT="\(.*\)"/\1/p' variables.env)"
> ```

For native DAWs installed directly on your system:

```bash
# 1. Build the release shared library
cargo build --release

# 2. Install to your local user CLAP directory
mkdir -p ~/.clap
cp target/release/libnam_plug.so ~/.clap/nam_plug.clap
```

To preview the GUI standalone without opening a DAW:

```bash
cargo run --bin ui_preview
```

### Method 3: Hyper-Optimized Build (`./utils/build-release.sh`)

For maximum performance in live and studio environments, compile using the automated release pipeline, which follows the empirical A/B optimization ceremony (`utils/ab-opt-ceremony.sh`, applying PGO and optional LLVM-BOLT only when proven) and delivers canonical artifacts into `target/dist/`:

```bash
./utils/build-release.sh
```

| Canonical Option | Purpose                                                                                                 |
|:---------------- |:------------------------------------------------------------------------------------------------------- |
| `--package`      | Generates distribution archive (`.tar.zst`) and dual-stack Flatpak bundles (`26.08` & `25.08`)          |
| `--install`      | Only with `--certify`: installs the verified `nam_plug.clap` to `~/.clap/` and declared Flatpak bundles |
| `--strict`       | Enforces fail-closed mode: any optimization or verification gap aborts with exit code 1                 |
| `--certify`      | Does not compile; strictly validates and certifies canonical artifacts via receipts                     |
| `-h, --help`     | Displays command-line help screen and exits                                                             |

---

## 🎚️ Host Compatibility & DAW Notes

The table below summarizes verified GUI presentation and host integration behavior across Linux host environments:

| Host / Session                                | Plugin GUI Support                  | Notes & Operational Behavior                                                                                                                                                                                                                                                                                                                   |
|:--------------------------------------------- |:----------------------------------- |:---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Bitwig Studio** (X11)                       | ✅ Embedded (XEmbed)                | Native X11 embedded GUI panel (default), sample-accurate automation, state save/restore, and offline bouncing.                                                                                                                                                                                                                                 |
| **REAPER** (Native Linux, X11)                | ✅ Embedded (XEmbed)                | Native X11 embedded GUI panel (default), parameter automation, dynamic PDC, and ultra-low latency playback.                                                                                                                                                                                                                                    |
| **X11 Hosts in General**                      | ✅ Embedded / Floating              | Embedded via XEmbed or floating window, depending on host window negotiation (`is_floating`).                                                                                                                                                                                                                                                  |
| **Fender Studio Pro 8.2** (Linux, Wayland)    | ⚠️ Generic Host Controls            | **Plugin GUI not available (host design decision)**: the host exclusively requests embedded Wayland (`is_floating = false`), does not negotiate floating windows for CLAP plugins, and uses its native generic parameter editor. Model selection and state restore work natively via `CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN` and `clap.state`. |
| **Wayland Hosts Requesting Floating Windows** | 🧪 Floating Window (*Experimental*) | Standalone floating window supported by the plugin code (`is_floating = true`), but classified as **experimental** due to the absence of a verified test host negotiating floating windows under Wayland.                                                                                                                                      |

### Using Without a Graphical Interface

When running in a host or display server environment where the custom graphical interface is not displayed (such as Fender Studio Pro under native Wayland), NAM-Plug remains fully operational via the host's generic parameter controls and CLAP preset discovery:

* **DSP Parameter Control (19 Parameters):** All continuous, discrete, and bypass parameters are exposed to the host and can be automated, adjusted, or modulated directly from the generic parameter panel:
  * **Core Gain, Gate & Routing:** `Input Gain` (`-24…+24 dB`), `Output Gain` (`-48…+24 dB`), `Gate Active`, `Gate Threshold` (`-70 dB` default), `Gate Mode` (`Musical` default), `Gate Profile` (`-80 dB` profile override), `Bypass`, and `Active Model` (read-only indicator).
  * **Quality & Adaptive Compute:** `Adaptive Compute`, `Slim Override`, `Oversampling`, `Activation Precision`, `DC Blocker` (default on) and `Output Limit` (default off).
  * **Calibration & Cabinet Control:** `Calibrate Input`, `Input Cal Level` (0.1 dBu resolution), `Output Mode`, `IR Level Policy` (`LoudnessNormalized` default), and `Cabinet Bypass`.
* **Remote-Control Pages:** Hosts without the GUI get three eight-slot pages — *Gain & Gate*, *Calibration & Cabinet* and *Quality & Protection*.
* **Model Selection in Generic Hosts:**
  * Place `.nam` or `.namb` model files (or symlinks) inside `~/.nam/models`.
  * NAM-Plug's CLAP preset discovery provider automatically adapts to the host indexer: hosts identifying as PreSonus/Fender receive `CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN` entries (recursively scanned up to depth 8 with symlink-cycle protection) with per-file `load_key` metadata, whereas Bitwig Studio and other standard hosts receive `CLAP_PRESET_DISCOVERY_LOCATION_FILE` (host-driven directory crawling). Both location kinds are supported identically by `clap_plugin_preset_load`.
  * In **Fender Studio Pro 8.2**, all models in `~/.nam/models` appear in the FX Browser (`Effects > Fabio Lima > NAM-Plug`) and in the generic editor's preset selector, and load asynchronously on selection. Adding new `.nam`/`.namb` files to `~/.nam/models` is picked up automatically when reopening the host (or immediately via **Plug-in Manager → Update Plug-in List**).
* **Session Persistence & State Restores:**
  * When a DAW project (`.song`), track template, or host preset (`.clappreset`) is saved, the host serializes the full plugin state (`StateEnvelope` v4, including the active amp model path, basename, and 64-character SHA-256 hash).
  * Upon reloading the session or track, NAM-Plug restores the exact model instance and parameters: it first checks the recorded absolute path, and if relocated, automatically searches `~/.nam/models` for a matching filename and SHA-256 checksum.
  * Full model-bearing session persistence (`.song` save, close, reopen, and embedded `.clappreset` state with populated `model_path`, `model_basename`, and `model_hash`) is verified in both X11 hosts and Fender Studio Pro 8.2.
* **Important Operational Boundaries:**
  * **No Cross-DAW State Transfer (GAP-13):** Serialized device presets or saved session chunks should not be expected to transfer seamlessly across different DAW hosts.
  * **Cabinet Slot Requires GUI (GAP-10):** Selecting or swapping the file inside the exclusive Cabinet slot (a speaker cabinet `.wav` impulse response or a 1-in/1-out or 1-in/2-out `.nam`/`.namb` neural cabinet model) still requires the custom graphical interface, because CLAP Preset Discovery selects the primary amp model. Sessions loaded without GUI preserve any previously serialized cabinet asset, and the independent **`Cabinet Bypass`** parameter remains fully controllable and automatable from the generic host panel.
  * **Model Directory Convention (`~/.nam/models`):** The `~/.nam/models` directory is a local user storage and symlink location for model files; the plugin does not crawl arbitrary directories on the host filesystem.
  * **Flatpak Environments:** When running sandboxed Flatpak DAWs, ensure models and cabinet assets are stored in directories accessible within the DAW's sandbox boundary (such as the user's home directory or `~/.nam/models`).

---

## 🧪 CI & QA Automation Suite (`./utils/`)

The `./utils/` suite automates formatting, static analysis, parity verification, and release certification:

| Script                                                     | Purpose & Scope                                                                                                                                                                                                   |
|:---------------------------------------------------------- |:----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [`utils/lints.sh`](utils/lints.sh)                         | **Static Analysis Gate:** Runs `cargo fmt`, `cargo check` matrix, strict `clippy`, bidirectional cross-target clippy, doc, SPDX headers, RT allocation scan, AppStream validation, and script budgets (~8s warm). |
| [`utils/tests-quick.sh`](utils/tests-quick.sh)             | **Agile QA Suite:** Fast test run (≤ 5 min budget) covering unit/integration tests and real-time allocation heap audit (`heap-audit`).                                                                            |
| [`utils/tests-long.sh`](utils/tests-long.sh)               | **Pre-Release Audit:** Heavy stress testing (GC model swaps, off-RT drain, RT priority/latency, artifact C++ parity, perf certification, Xvfb GUI). Supports `--strict`, `--artifact`, and `--only`.              |
| [`utils/perf-contract.sh`](utils/perf-contract.sh)         | **Performance Contract Gate:** Checks or saves versioned 24-target `clap_bench` baselines in `docs/perf-contract_<hardware_class>.json` (`--check`/`--save`).                                                     |
| [`utils/ab-opt-ceremony.sh`](utils/ab-opt-ceremony.sh)     | **A/B Optimization Ceremony:** Empirical performance comparison (`plain` vs. `pgo` vs. `pgo+bolt`) on an isolated core prior to canonical build.                                                                  |
| [`utils/build-release.sh`](utils/build-release.sh)         | **Release Pipeline & Certification:** Compiles release artifacts (`target/dist/`), packages bundles, and certifies canonical receipts (`--certify`).                                                              |
| [`utils/verify_rt_codegen.sh`](utils/verify_rt_codegen.sh) | **Static Codegen Guard:** Disassembles the CLAP `.so` and asserts zero `malloc`/`free`, zero `div`/`idiv`, and bounded TLS access.                                                                                |
| [`utils/dynamic-audit.sh`](utils/dynamic-audit.sh)         | **Dynamic Safety Audit (opt-in, nightly):** Runs Miri, ASan, TSan, and `cargo-fuzz` libFuzzer targets (`--only`, `--fuzz-seconds`).                                                                               |
| [`utils/mod-update.sh`](utils/mod-update.sh)               | **Dependency Maintenance:** Manual toolchain and Cargo dependency upgrade utility.                                                                                                                                |

### Script Contract & Release Chain

All automation scripts adhere to a unified execution contract (Class A interactive, Class B decoupled audit, Class C build, Class D manual tool) with deterministic `PHASE:` and `RESULT:` output streams.

The official release sequence strictly decouples compilation from certification:

```bash
# 1. Run the A/B optimization ceremony (Plain vs. PGO vs. PGO+BOLT)
./utils/ab-opt-ceremony.sh --runs 3

# 2. Build canonical release artifact (nam_plug.clap) and packages into target/dist/
./utils/build-release.sh --strict --package

# 3. Audit the canonical artifact under heavy stress
./utils/tests-long.sh --strict --artifact

# 4. Certify release evidence atomically without recompilation and install
./utils/build-release.sh --strict --certify --install
```

For full details on script classes, exit codes, interface variables, and measured execution budgets, see [`docs/testing.md`](docs/testing.md).

---

## 📚 Architectural & Technical Documentation

For in-depth architectural specifications and engineering guides, consult the [`docs/`](docs/) directory and core engine references:

| Document                                                                                                                                                                   | Description                                                                                                                                                                          |
|:-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |:------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [`CHANGELOG.md`](CHANGELOG.md)                                                                                                                                             | Release history, version notes, and architectural milestones                                                                                                                         |
| [`docs/architecture.md`](docs/architecture.md)                                                                                                                             | Full CLAP architecture, SPSC GC thread model, Slint GUI lifecycle, and lock-free state synchronization                                                                               |
| [`docs/architecture.md#21-link-time-symbol-hardening--elf-interposition-defense`](docs/architecture.md#21-link-time-symbol-hardening--elf-interposition-defense)           | Link-time ELF symbol hardening and dynamic linker interposition defense (`.cargo/hide-libm-shadow.map`)                                                                              |
| [`docs/architecture.md#12-host-vs-plugin-real-time-boundary--rt-hardening-delegation`](docs/architecture.md#12-host-vs-plugin-real-time-boundary--rt-hardening-delegation) | Real-time boundary demarcation: process-level hardening delegation vs. local plugin safety                                                                                           |
| [`docs/architecture.md#105-appstream-catalog-dynamics--bundle-semantics`](docs/architecture.md#105-appstream-catalog-dynamics--bundle-semantics)                           | AppStream catalog indexing, Flatpak bundle semantics, and diagnostic invariants                                                                                                      |
| [`docs/testing.md`](docs/testing.md)                                                                                                                                       | Test suite structure, host-harness verification phases, and CLAP test policies                                                                                                       |
| [`docs/reference-parity.md`](docs/reference-parity.md)                                                                                                                     | C++ `NeuralAmpModelerPlugin` v0.8.2 parity specification, pairing rules, and operator render runbook                                                                                 |
| [`docs/functional-tests.md`](docs/functional-tests.md)                                                                                                                     | Functional test matrix, DAW verification procedures, and release certification checklists                                                                                            |
| [`docs/perf-contract_x86_zen3_laptop.json`](docs/perf-contract_x86_zen3_laptop.json)                                                                                       | Versioned `clap_bench` contracts (`x86_zen3_laptop`, [`x86_avx2_c8i`](docs/perf-contract_x86_avx2_c8i.json), [`aarch64_linux_server`](docs/perf-contract_aarch64_linux_server.json)) |
| [`NeuralAmpModeler-rs: Architecture`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/architecture.md)                                                       | Core engine DSP architecture, SIMD kernels, memory layout, and resampler design                                                                                                      |
| [`NeuralAmpModeler-rs: Audio Fidelity Map`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/audio_fidelity_map.md)                                           | DSP decision matrix, frequency response analysis, and quality modes (Live vs HQ)                                                                                                     |
| [`NeuralAmpModeler-rs: Libm Postmortem`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/postmortem-libm-symbol-interposition.md)                            | In-depth postmortem on ELF `libm` symbol interposition hang investigation                                                                                                            |

---

## 🤝 Contributing

We welcome community contributions, bug reports, and feedback!

* **Test in Your DAW:** Try NAM-Plug in your favorite Linux DAW (Bitwig Studio, REAPER, Fender Studio Pro, etc.) with different buffer sizes (32, 64, 128, 256) and sample rates.
* **Model & IR Compatibility:** Test your favorite `.nam` models and speaker IRs, and share your experience or benchmarks.
* **Issue Reporting:** Submit detailed bug reports, questions, or feature requests via [GitHub Issues](https://github.com/fabiohl/NAM-Plug/issues).

---

## 🙏 Credits & Acknowledgments

* **Steven Atkinson** — Creator of [Neural Amp Modeler (NAM)](https://github.com/sdatkinson/neural-amp-modeler) for pioneering deep learning guitar amplifier modeling and generously open-sourcing the ecosystem.
* **Clack Framework & CLAP Community** — For providing the Rust `clack` library and spearheading the open, modern CLever Audio Plug-in standard.
* **Slint Team & Community** — For the declarative GUI framework and high-performance FemtoVG/OpenGL renderer.

---

## ⚖️ License & AI Transparency

### AI Transparency Note

The system architecture, real-time safety guarantees, CLAP state management, DSP pipeline design, and GUI implementation represent the creative and technical direction of the author (**Fábio Henrique de Lima Silva**). Implementation and iterative development were accelerated through human-directed AI pair programming within Google Antigravity IDE.

### License

This project is licensed under the **GNU General Public License v3.0 or later** (**GPL-3.0-or-later**). See [LICENSE.txt](LICENSE.txt) for details. Third-party attribution for the Apache-2.0 `NeuralAmpModeler-rs` engine is in [NOTICE](NOTICE), which is included in the distributed tarball and Flatpak bundle.
