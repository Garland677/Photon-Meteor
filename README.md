<div align="center">
  <img src="docs/assets/icon.png" alt="Photon Meteor Icon" width="96" />
  <h1>Photon Meteor (光子流星)</h1>
  <p><strong>Forward Physical-Spectral Photo Grading Pipeline for Android &amp; Windows</strong></p>
  <p>
    <img alt="Version" src="https://img.shields.io/badge/version-1.0.0-blue.svg" />
    <img alt="License" src="https://img.shields.io/badge/License-CC%20BY--NC--SA%204.0-lightgrey.svg" />
    <img alt="Platforms" src="https://img.shields.io/badge/Platforms-Android%20(arm64)%20%7C%20Windows%20(x64)-success.svg" />
  </p>
  <p>
    <strong>English</strong> | <a href="README_ZH.md">简体中文</a>
  </p>
</div>

---
<img width="3840" height="2112" alt="2026-12-07_00-20-41" src="https://github.com/user-attachments/assets/723b9f36-af3e-4667-81fa-bbc685bb4765" />

## 1. Design Philosophy & Lightplate Pipeline

### Acknowledgments & Spectral Upsampling Foundation
Photon Meteor gratefully acknowledges **SpektraFilm** for inspiring its RGB-to-spectrum upsampling approach. In the **Restore** stage, input images (RAW/DNG or SDR) are decoded and linearized into wide-gamut Linear Rec.2020. Each pixel is then upsampled into a continuous 32-band physical spectrum spanning **380–780 nm** (via Mallett–Yuksel smooth partition-of-unity basis functions combined with non-negative wide-gamut Rec.2020 convex blending under CIE D65).

### The Lightplate Paradigm: Virtual Laser → Virtual Ideal Sensor
Unlike conventional film-emulation tools, **Photon Meteor is NOT a film stock simulator**:
- It does **not** rely on real film stock densitometry measurements, silver-halide **grain**, **negatives**, **enlargers**, **photographic paper**, or **scanner** emulation.
- Instead, its core **Lightplate (光片层)** performs forward photochemical spectral propagation directly in the digital domain:
  1. **Top-Down Spectral Penetration**: Incident 32-band light enters from the top of the user-assembled layer stack and passes sequentially through **Filter Layers** and **Chromogenic Layers**.
  2. **Absorption, Stray-Light Screening & Inhibition**: Each layer absorbs energy within its configured source bands, screens out-of-band stray light, and triggers intra-layer / inter-layer photochemical inhibition (including **V-DIR** chromatic directional inhibition).
  3. **Virtual Laser Emission → Virtual Sensor Capture**: Rather than forming negative dye density to be printed onto paper, each chromogenic layer immediately converts its inhibited latent excitation into pure digital emission via **Curve A** (intensity) and **Curve B** (output wavelength hue)—conceptually acting as a **virtual laser** illuminating a **virtual ideal sensor**.

This yields a clean, grain-free, fully modular **Lightplate rendering pipeline** that achieves film-like tonal roll-off, rich color separation, and highlight halation/glow without negative-to-positive physical losses.

```mermaid
flowchart TD
    A["Input Image (RAW / DNG / JPG / PNG)"] --> B["Restore Stage (Linear Rec.2020, WB, Binning, Highlights/Shadows, Luma Curve)"]
    B --> C["32-Band Spectral Upsampling (380-780 nm, Inspired by SpektraFilm)"]
    C --> D["Lightplate Stack (Top-Down Penetration)"]
    subgraph D ["Imaging Stage: Modular Lightplate"]
        direction TB
        D1["Filter Layer (Spectral Absorption Curve, Scattering, Reflection)"]
        D2["Chromogenic Layer (Wavelengths W, Absorption, Stray-Light Screening)"]
        D3["Photochemical Inhibition (Self / Adjacent / Cross / V-DIR)"]
        D4["Virtual Laser Output (Curve A Intensity + Curve B Hue + Softness + Gain)"]
        D1 --> D2 --> D3 --> D4
    end
    D --> E["Additive Virtual Laser Rec.2020 Signal"]
    E --> F["Virtual Ideal Sensor - Projection Stage (Auto Exposure, Dynamic Range, Crop/Distortion, Color Space)"]
    F --> G["Final Output (PNG / TIFF / JPG / Ultra HDR GainMap / JIF)"]
```

---

## 2. Editor UI Terminology Reference

The Photon Meteor editor workspace divides the entire physical-spectral workflow into three main tabs on the right panel: **Restore**, **Imaging**, and **Projection**.

### 2.1 Restore (`还原`)
Prepares the raw physical light field before it enters the Lightplate stack.

| Term | Meaning |
| :--- | :--- |
| **Exposure Metering (`光强测光`)** | Controls initial linear light calibration before Restore adjustments: **Average Metering (`平均测光`)** auto-normalizes scene luminance; **Original (`原始光强`)** preserves raw decoded exposure. |
| **Light Intensity (EV) (`光强 (EV)`)** | Linear exposure compensation (`-8.0` to `+8.0 EV`) applied to the incident light field. |
| **Temperature (`色温`)** | Warm/cool white balance shift along the Planckian/chromatic axis (`-100` to `+100`). |
| **Tint (`色调`)** | Green/magenta white balance shift perpendicular to Temperature (`-100` to `+100`). |
| **Highlights (`高光补偿`)** | Edge-preserving highlight recovery/compression using 2D guided base-detail separation to prevent halo artifacts. |
| **Shadows (`阴影补偿`)** | Edge-preserving shadow lift/compression in the linear domain. |
| **Pixel Binning (`像素合并`)** | Bayer/sensor spatial binning during RAW decode (`Orig`, `2×2`, `3×3`, `4×4`), trading spatial resolution for significantly cleaner deep-shadow chroma noise. |
| **Luminance Curve (`明度曲线`)** | Custom 1D exposure-to-exposure (`EV -> EV`) PCHIP spline applied to input luminance before spectral upsampling. |

### 2.2 Imaging (`成像`)
Defines how incident spectra interact with the Lightplate layers and emit virtual laser signals.

#### A. Full-Spectrum Lightplate Setup (`全光谱自适应初始化`) & Lightplate Management
| Term | Meaning |
| :--- | :--- |
| **Style (`风格`)** | Initialization baseline when assembling a new Lightplate: **Film (`胶片`)** applies S-curve contrast and inter-layer inhibition; **Natural (`自然`)** produces neutral, color-accurate emission. |
| **Sense Point (`感色点`)** | Primary spectral anchor (`380–780 nm`) that spawns a Chromogenic Layer in the assembled Lightplate. |
| **Sense Points Order (`感色点排序`)** | Defines top-to-bottom penetration order of chromogenic layers; upper layers absorb light before lower layers receive it. |
| **Exclude Point / Excluded Bands (`排斥点 / 排斥波段`)** | Marks unwanted spectral bands on the spectrum wheel so neighboring Sense Points narrow their Voronoi tolerance and exclude those wavelengths. |
| **Wavelength / Tolerance (`波长 / 容差`)** | Center wavelength (`nm`) and relative bandwidth weight of each keypoint on the setup spectrum bar. |
| **Assemble (`拼装`)** | Converts the wheel keypoints into an editable stack of Chromogenic Layers. |
| **Total Source Coverage (`总来源波长覆盖`)** | Top summary bar showing the combined spectral coverage of all visible Chromogenic Layers. |
| **Temporary / Packaged Lightplates (`临时光片 / 封装光片 .pm`)** | **Temporary** snapshots keep quick in-session Lightplate states; **Packaged (`.pm`)** saves/imports portable JSON Lightplate presets across photos and devices. |

#### B. Chromogenic Layer (`显色层`)
| Term | Meaning |
| :--- | :--- |
| **Source Wavelengths (W) (`来源波长 (W)`)** | One or more target spectral bands (`Wavelength nm`, `Tolerance nm`, `Softness`) to which this layer responds. |
| **Eyedropper (`吸管取色`)** | Displays the **actual incident light arriving at this layer** (after upper layers have absorbed their share) so you can tap/drag on the image to pick a precise `W` wavelength. |
| **Absorption (`吸收率`)** | Fraction of matched incident energy absorbed into this layer's latent excitation (`0.0–1.0`), reducing what passes to layers below. |
| **Stray Light Tolerance (`杂光容差`)** | Spectral bandwidth margin (shown by the amber bar beneath `W`) used to distinguish pure target light from off-band stray light. |
| **Stray Light Permeability (`杂光透性`)** | Controls how strongly out-of-band stray light bypasses absorption (`1.0` = stray light passes cleanly through without contaminating this layer). |
| **Inhibition Tolerance (`抑制容差`)** | Threshold sensitivity controlling how easily accumulated excitation triggers photochemical suppression. |
| **Self Inhibition (`本层抑制`)** | Suppresses this layer's own emission in high-excitation areas to tame over-saturation or highlight clipping. |
| **Adjacent Inhibition (`邻层抑制`)** | Inhibits neighboring layers above/below in the stack when **V-DIR** is off. |
| **Cross Inhibition (`跨层抑制`)** | Inhibits non-adjacent distant layers in the stack when **V-DIR** is off. |
| **V-DIR (`显色抑制开关`)** | **Visual Directional Inhibition**: When enabled, replaces fixed Adjacent/Cross sliders with unified directional **Chroma Inhibition (`显色抑制`)** and **Chroma Tolerance (`显色容差`)** driven by layer spectral distance and gain. |
| **Curve A — Intensity (`曲线 A：光强输出`)** | `EV -> EV` emission transfer curve shaping contrast and tonal response of this layer's virtual laser output. |
| **Curve B — Output Color (`曲线 B：输出颜色`)** | `EV -> Hue` curve mapping excitation intensity to output spectral hue (`380–780 nm` + magenta loop), enabling split-toning or highlight hue shifts per layer. |
| **Output Wavelength Softness (`输出波长柔性`)** | Controls spectral purity vs. broad pastel softness of the emitted virtual laser color (inside Curve B editor). |
| **Gain (`增益`)** | Output emission multiplier (`0.0–2.0`) for the layer's virtual laser signal. |

#### C. Filter Layer (`滤镜层`)
| Term | Meaning |
| :--- | :--- |
| **Filter Absorption Curve (`滤色吸收曲线`)** | `Wavelength -> Attenuation` curve (`380–780 nm`) acting as an optical color filter at its position in the stack. |
| **Scattering (`散射`)** | Physically inspired Moffat-kernel optical bloom/halation applied at this optical plane without blurring fine edges. |
| **Reflection (`反射`)** | Simulates internal optical back-reflection flare across the filter plane. |

### 2.3 Projection (`投影`)
Models the **Virtual Ideal Sensor** capturing the combined virtual laser output.

| Term | Meaning |
| :--- | :--- |
| **Auto Exposure Calibration (`自动曝光标定`)** | **Follow Restore (`沿用还原`)** inherits Restore metering; **Mid-Grey Perceptual (`中灰感知`)** calibrates exposure via a virtual 18% grey card solver; **Average Metering (`平均测光`)** normalizes mean frame energy. |
| **Projection Exposure (EV) (`投影曝光 (EV)`)** | Virtual sensor exposure trim (`-5.0` to `+5.0 EV`) applied prior to display tone-mapping. |
| **Dynamic Range (EV) (`宽容度 (档位)`)** | Controls highlight shoulder roll-off and contrast latitude (`6.0–16.0 EV`) of the neutral-anchored display rendering transform. |
| **Crop & Orientation (`裁切与方向旋转`)** | Interactive free/aspect-locked **Crop (`裁切`)**, arbitrary **Rotation (`旋转角度`)**, and quick **Rotate Left/Right 90° (`左旋/右旋 90°`)**. |
| **Distortion Correction (`畸变矫正强度`)** | Applies radial/tangential lens distortion correction (`0.0–1.0`) when embedded camera distortion metadata (e.g., Sony/DNG opcode profiles) is detected. |
| **Output Color Space (`输出色彩空间`)** | Selects final encoding primaries & gamut for preview and export: **sRGB**, **Display P3**, or **Rec.2020**. |

---

## 3. Build & Self-Packaging

Photon Meteor is powered by a **Rust (`photon_core` + `photon_gpu` / `wgpu` + `photon_ffi`)** compute backend and a **Flutter** cross-platform UI.

### Prerequisites
- **Rust toolchain** (`cargo`, `rustup`) + Android target `aarch64-linux-android` + `cargo-ndk` (for Android builds)
- **Flutter SDK** (with Windows desktop & Android support enabled)
- **Visual Studio 2022** with MSVC C++ x64 build tools & CMake (for Windows builds)
- **Android SDK & NDK** (for Android builds)

### One-Click Build & Self-Packaging (Windows PowerShell)
Two helper scripts are included under `scripts/`:
- `scripts/build_all.ps1`: Runs Rust tests, compiles native `photon_ffi` libraries for Android (`arm64-v8a`) and Windows (`x64`), runs Flutter tests, and builds Debug APK, Release APK, and Windows Release.
- `scripts/package_release.ps1`: Builds and packages clean, ready-to-distribute artifacts into `dist/v<Version>/` alongside `SHA256SUMS.txt`.

```powershell
# 1. Self-package both Android APK and Windows portable ZIP without a personal keystore:
.\scripts\package_release.ps1 -AllowDebugReleaseSigning

# 2. Or configure your own release keystore first:
copy app\android\key.properties.example app\android\key.properties
# (edit app\android\key.properties with your keystore credentials, then run:)
.\scripts\package_release.ps1

# 3. Package only Windows or only Android:
.\scripts\package_release.ps1 -Target windows
.\scripts\package_release.ps1 -Target android -AllowDebugReleaseSigning
```

Packaged outputs are placed in `dist/v1.0.0/`:
- `Photon-Meteor-v1.0.0-android-arm64.apk`
- `Photon-Meteor-v1.0.0-windows-x64.zip` (extract and run `photon_meteor.exe`)
- `SHA256SUMS.txt`

---

## 4. License & Attribution

This project is licensed under **Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International ([CC BY-NC-SA 4.0](LICENSE))**.

- **Non-Commercial Use Only**: Commercial use of Photon Meteor, its source code, compiled binaries, or derivative works is strictly prohibited without prior written permission from the author.
- **Attribution Required**: If you reference, study, fork, or build upon Photon Meteor, please credit the author:
  > **Photon Meteor (光子流星)** by **Garland** ([github.com/Garland677](https://github.com/Garland677)) — [https://github.com/Garland677/Photon-Meteor](https://github.com/Garland677/Photon-Meteor)
- See [NOTICE](NOTICE) for full attribution details.
