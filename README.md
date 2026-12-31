<div align="center">
  <img src="docs/assets/icon.png" alt="Photon Meteor Icon" width="96" />
  <h1>Photon Meteor (光子流星)</h1>
  <p><strong>Forward Physical-Spectral Photo Grading Pipeline &amp; RAW Camera for Android &amp; Windows</strong></p>
  <p>
    <img alt="Version" src="https://img.shields.io/badge/version-1.3.7-blue.svg" />
    <img alt="License" src="https://img.shields.io/badge/License-CC%20BY--NC--SA%204.0-lightgrey.svg" />
    <img alt="Platforms" src="https://img.shields.io/badge/Platforms-Android%20(arm64)%20%7C%20Windows%20(x64)-success.svg" />
  </p>
  <p>
    <strong>English</strong> | <a href="README_ZH.md">简体中文</a>
  </p>
</div>

---
<img width="3428" height="2742" alt="ResizedImage_2026-12-12_01-04-14_0187" src="https://github.com/user-attachments/assets/ffc13c8e-5a99-4005-959c-e2be4f299f9d" />
<img width="3840" height="2112" alt="2026-12-07_00-20-41" src="https://github.com/user-attachments/assets/723b9f36-af3e-4667-81fa-bbc685bb4765" />
<img width="225" height="228" alt="2026-12-22_23-41-08" src="https://github.com/user-attachments/assets/7d4f6b5d-102e-49ad-acc2-3b6a98122c4d" />
Support me

## 1. Design Philosophy, Lightplate Pipeline & Acknowledgments

### The Lightplate Paradigm: Virtual Laser → Virtual Ideal Sensor
Unlike conventional film-emulation tools, **Photon Meteor is NOT a film stock simulator**:
- It does **not** rely on real film stock densitometry measurements, silver-halide **grain**, **negatives**, **enlargers**, **photographic paper**, or **scanner** emulation.
- Instead, its core **Lightplate (光片层)** performs forward photochemical spectral propagation directly in the digital domain:
  1. **Continuous 32-Band Spectral Reconstruction**: Input images (`RAW/DNG`, `HEIC/HEIF`, `JPG/PNG/TIFF`, or multi-frame `Camera2 HDR RAW`) are decoded and linearized into wide-gamut Linear Rec.2020. Each pixel is upsampled into a continuous 32-band spectrum spanning **380–780 nm** via a precomputed **32×32×32 maximum-smoothness convex-QP direct-reflectance LUT** (using exact bilinear Duffy chromaticity mapping under CIE D65), eliminating sRGB boundary cliffs and chroma speckling.
  2. **Top-Down Spectral Penetration**: Incident 32-band light enters from the top of the user-assembled stack and passes sequentially through **Filter Layers** and **Chromogenic Layers**, modulated by per-source **Sensitivity Curves** and **Energy Curve**.
  3. **Absorption, Stray-Light Screening & Inhibition**: Each layer absorbs energy within its configured source bands, screens out-of-band stray light, and triggers intra-layer / inter-layer photochemical inhibition (including **V-DIR** directional inhibition and 6-band self-guided spatial-frequency **Texture Activation**).
  4. **Virtual Laser Emission → Virtual Ideal Sensor**: Rather than forming negative dye density to be printed onto paper, each chromogenic layer immediately converts its inhibited latent excitation into pure digital emission via **Curve A** (intensity) and **Curve B** (closed-loop visible hue)—conceptually acting as a **virtual laser** illuminating a **virtual ideal sensor** with **3–32 EV Dynamic Range** AgX-inspired display rendering.

```mermaid
flowchart TD
    A["Input (RAW / DNG / HEIC / JPG / PNG or Android Camera2 HDR RAW)"] --> B["Restore Stage (Linear Rec.2020, Bradford WB, Anti-Aliased Binning, 3-Layer Energy Brights/Darks)"]
    B --> C["32-Band Spectral Upsampling (380-780 nm, 32x32x32 Max-Smoothness Direct-Reflectance LUT)"]
    C --> D["Imaging Stage: Modular Lightplate & Style Stack (PNG Cover Packaged)"]
    subgraph D ["Imaging Stage: Lightplate & Style Tools"]
        direction TB
        D0["Lightplate Global (Energy Curve, 3-32 EV Dynamic Range, Style Tools Stack)"]
        D1["Filter Layer (Color Filter Curve, 4-Level Moffat Scattering, Reflection)"]
        D2["Chromogenic Layer (Sources W, Sensitivity Curve, Absorption, Stray-Light Screening)"]
        D3["Photochemical Inhibition (Self / Adjacent / Cross, V-DIR, 6-Band Texture Activation)"]
        D4["Virtual Laser Output (Merged A/B Dual Curves, Output Softness, Gain 0-4.0)"]
        D0 --> D1 --> D2 --> D3 --> D4
    end
    D --> E["Additive Virtual Laser Rec.2020 Signal"]
    E --> F["Virtual Ideal Sensor - Projection Stage (Auto Exposure, Projection EV, Crop/Distortion, Color Space)"]
    F --> G["Background Export Queue (JPG / PNG / 8 & 16-bit TIFF / Ultra HDR GainMap JPG)"]
```

### Built-in Lightplate Presets (v1.3.7)
Photon Meteor ships with 17 built-in lightplates ready for grading and live Camera2 preview:
- **Natural (`自然`)**: Neutral, color-accurate spectral baseline.
- **Cold Water (`冷水`)**: The present moment rinsed once in clear water—slightly cool to the touch; things seem cleaner, yet nothing seems to have changed at all. You rinse it a second time: what was old remains old, and what was new remains new.
- **Film (`胶片`)**: Classic Photon Meteor lightplate.
- **Glass Room (`玻璃房`)**: Clean, clear, and solid. A glass room does nothing except let light pass through. Yet purity itself is moving—you know there is no impurity in that light and shadow, and what you see is real, just as you imagined…
- **Vivid (`鲜活`)**: The air is crisp, your spirits are high, the fruit is sweet, and even the coats of small animals gleam with richer color. The world feels joyful—you love this world.
- **Zero Degree (`零度`)**: The whole scene simply sits there—no colors meant to stir emotion, no contrived light or shadow, noise scattered casually across the frame—as if you are photographing a scene scarcely worth photographing.
- **Severe Winter (`严冬`)**: It has been cold for a long time now—the woods have lost their color, and the streets lie lifeless. Frost-dusted fruit stalls stir no appetite, and leftovers on the table can scarcely wake your palate. Looking out the window at drifting flurries, winter is so cold, too cold…
- **After Rain (`雨后`)**: When you look out the window, the rain has already stopped. You open the sash to air out the room, and the crisp air draws you outside—damp pavement, glistening walls, leaves beaded with droplets, all freshly touched by a rain you missed.
- **Corner (`角落`)**: Like peering out at the world from a dim corner, where everyday light feels both warm and blinding. You can no longer remember the last time you truly lived in this world… yet you still want to look at it one more time.
- **Shy (`害羞`)**: Like growing young again, or an allergy to the atmosphere itself. Skin turns fair with a rosy blush, the world becomes impossibly delicate, and the moment blood rushes to your head, everything feels different.
- **Evening Breeze (`傍晚的风`)**: Before the sun has set, traffic begins to swell. People finished with work and school crowd the streets while the afterglow of dusk squeezes through the gaps between passersby and leaves. A gentle breeze brushes past, mingling memories of yesterday with life in the present.
- **Tomato soup (`番茄汤`)**: A vibrant tomato character that deliberately avoids a cold, sour edge—it is warm tomato soup. Blacks are gently lifted while preserving an immediate, present-tense contrast so the image never slips into a "fond memory of the past." Inside Tomato soup, warmth and beauty belong firmly to the present, rushing toward you from the photograph rather than fading away.
- **Gold Leaf (`金箔`)**: A sheet of gold leaf laid across the negative—everything you see looks dusted in gold powder, shimmering with light. You know nothing has actually turned into gold, yet you forget that fact and sink into the illusory beauty the gold leaf brings.
- **Indika (`印蒂卡`)**: Named after the game of the same title. Indika is a nun who seizes an errand delivering a letter to escape the monastery that bound her spirit—only to discover along the road to freedom that love walks beside death, and freedom is bound to sin. The grade preserves that cold, austere snow-bound world while shaping skin tones with an ascetic heat—just like Indika herself.
- **Absinthe (`苦艾酒`)**: You look at the world through that bottle of green liquor, feeling a faint distance from everyone else; a sprig of wormwood rests steeped inside, oddly endearing. It goes to your head—you do not want to leave, willing to let the world lose its scale so long as its colors remain.
- **Whale (`鲸`)**: You sink into the deep sea, yet it is far from lifeless. That gentle leviathan keeps you company, and the world above the surface has never truly left you behind.
- **Trauma (`创伤`)**: Oppression rushes over you, and nothing around you feels safe. Other people's gazes pierce through your body, and even the air torments your heart and lungs. Your eyes are restless and on edge, as if they are about to weep tears of blood.

### Acknowledgments & Scientific References
Photon Meteor builds upon established research across spectral rendering, burst photography, image filtering, and color science (all compute kernels and pipelines are independently implemented in Rust/WGSL/Dart):
- **Open-Source & Color Engineering Inspiration**:
  - **SpektraFilm / `agx-emulsion`**: Inspired Photon Meteor's RGB-to-spectrum upsampling concept and inter-layer DIR inhibition architecture.
  - **AgX Display Rendering Transform** (Troy Sobotka et al.): Gamut-preserving inset/outset matrix and smooth highlight roll-off in the Virtual Ideal Sensor stage.
- **Spectral Upsampling & Colorimetry**:
  - **W. Jakob & J. Hanika (2019)**, *"A Low-Dimensional Function Space for Efficient Spectral Upsampling"*, *Computer Graphics Forum (Eurographics)* — Foundation for smooth wide-gamut spectral upsampling.
  - **I. Mallett & C. Yuksel (2019)**, *"Spectral Primary Decomposition for Rendering with sRGB Reflectance"*, *EGSR 2019* — Smooth partition-of-unity spectral reflectance decomposition reference.
  - **B. Kang et al. (2002)** & **K. M. Lam (1985, Bradford CAT)** — Planckian locus estimation and chromatic adaptation transform in Linear Rec.2020.
  - **CIE 1931 2° / CIE D65** & **CIE 1976 L\*** — Spectral projection, white-point locus intersection eyedropper, and perceptually uniform slider track visualization.
- **Burst HDR RAW Merging & Bayer Demosaicing**:
  - **S. W. Hasinoff et al. (2016)**, *"Burst Photography for High Dynamic Range and Low-Light Imaging on Mobile Cameras"*, *ACM Transactions on Graphics (SIGGRAPH Asia 2016)* (HDR+) — Multi-frame Bayer RAW pyramid alignment and 8×8 frequency-domain DCT Wiener fusion pipeline in the Android Camera2 HDR mode.
  - **H. S. Malvar, L. He & R. Cutler (2004)**, *"High-Quality Linear Interpolation for Demosaicing of Bayer-Patterned Color Images"*, *IEEE ICASSP 2004* & **J. F. Hamilton & J. E. Adams (1997)** — Edge-directed, anti-ringing 5×5 Bayer RAW demosaicing.
  - **D. P. Mitchell & A. N. Netravali (1988)**, *"Reconstruction Filters in Computer-Graphics"*, *ACM SIGGRAPH 1988* — Separable anti-aliased linear spatial binning (`1/4`, `1/9`, `1/16`) during RAW decode.
- **Edge-Aware Filtering, Spatial Frequency & Optical Scattering**:
  - **K. He, J. Sun & X. Tang (2010 / 2013)**, *"Guided Image Filtering"*, *ECCV 2010 / IEEE TPAMI 2013* — Powers the 6-band fast self-guided spatial-frequency pyramid behind **Texture Activation** in Chromogenic Layers.
  - **A. F. J. Moffat (1969)**, *"A Theoretical Investigation of Focal Stellar Images in the Photographic Emulsion"*, *Astronomy & Astrophysics* — Heavy-tailed 4-level multiscale optical scattering PSF in Filter Layers.
- **Curve Mathematics & HDR Encoding**:
  - **E. Catmull & R. Rom (1974)** / **F. N. Fritsch & R. E. Carlson (1980)** — Mirror-symmetric monotone cubic Hermite splines across all curve editors, plus **Ramer–Douglas–Peucker (1972 / 1973)** curve simplification when assembling Style stacks into editable control points.
  - **ISO/IEC 21496-1 & Google Ultra HDR v1** — Pure-Rust lossless Ultra HDR GainMap JPG encoding.

---

## 2. Editor UI Terminology Reference

Photon Meteor features a responsive **landscape and portrait** workspace, an immersive custom titlebar on Windows, achromatic brushed-metal themes (**System / Light / Dark**), a procedural **32-bit high-bit-depth reference chart**, **CIE L\* real-time physical slider visualizations**, fullscreen EXIF photo info, unified **300 ms long-press** (equivalent to right-click on desktop), drag-away / right-click gesture cancellation, **Side-by-Side (SBS)** comparison, and a **2× corner loupe eyedropper**. The right/bottom grading panel is organized into **Restore**, **Imaging**, and **Projection**.

### 2.1 Restore (`还原`)
Prepares the raw physical light field before it enters the Lightplate stack.

| Term | Meaning |
| :--- | :--- |
| **Exposure Metering (`光强测光`)** | Controls initial linear light calibration: **Average Metering (`平均测光`)** (default for all imported and camera-captured photos) auto-normalizes scene luminance to middle grey (`0.184`) via scale-invariant P98-Winsorized power-mean metering, with Projection Exposure automatically compensating back to the original brightness so lightplates work as intended; **Original (`原始光强`)** (`0 EV`) can be selected manually to preserve raw decoded exposure and true scene dynamic range. The editor now opens on the **Restore** tab by default for quick light-intensity adjustment. All photos captured by the built-in Camera2 camera unconditionally default to **Average Metering** (with Projection in **Lock Restore**), while tap-to-meter spot exposure and capture-time EV offsets are applied directly onto **Projection Exposure (EV)** post-capture. |
| **Light Intensity (EV) (`光强 (EV)`)** | Linear exposure compensation (`-8.0` to `+8.0 EV`, default `0.0 EV`) applied to the incident light field. |
| **Darks / Brights (`暗部 / 亮部`)** | Merged dual slider (`-1.0` to `+1.0` each) with a live composite energy-curve thumbnail, implemented as a pointwise 32-stop 3-layer additive linear energy-curve expansion (equivalent to Raw Engineer's 3-layer energy stacking and pre-baked with the Energy Curve) for smooth, halo-free highlight/shadow recovery. |
| **Temperature (`色温`)** | Warm/cool white balance shift along the Planckian/Bradford axis (`-100` to `+100`). |
| **Tint (`色调`)** | Green/magenta white balance shift perpendicular to Temperature (`-100` to `+100`). |
| **Pixel Binning (`像素合并`)** | Available for **both RAW (CFA Bayer) and non-RAW (`JPG/PNG/TIFF`)** linear decoding (`Orig`, `1/4`, `1/9`, `1/16`), combining Poisson–Gaussian variance-weighted robust superpixel binning with separable Mitchell–Netravali anti-aliased resampling to trade spatial resolution for cleaner deep-shadow chroma noise. Settings provides two automatic toggles: **High-Res Pixel Binning** (automatic `1/4` for `>21 MP` photos) and **Low-SNR Pixel Binning** (automatic `1/4` for low-SNR camera RAWs whose full-image Laplacian SNR is below `7.5 dB`). |

### 2.2 Imaging (`成像`)
Defines how incident spectra interact with the Lightplate stack, global lightplate curves, Style tools, and virtual laser emission. *(Since v1.2.0, **Energy Curve** and **Dynamic Range** reside in Imaging and are packaged directly inside lightplates.)*

#### A. Full-Spectrum Setup (`全光谱自适应初始化`), Style Tools & Packaged Lightplates
| Term | Meaning |
| :--- | :--- |
| **Sensory / Style Sub-Tabs (`感光 / 风格`)** | Before assembling into individual layers, switch between **Sensory** (spectral band anchors & excludes) and **Style** (high-level unified Style cards). The pre-assembly top bar provides the **Energy Curve** button and a quick **Scattering (`散射`)** slider (`0.0–1.0`). |
| **Sense Point / Excluded Bands (`感色点 / 排斥波段`)** | Spectral anchors (`380–780 nm`) dragged along a linear spectrum ribbon in top-down penetration order; each Sense Point card supports an independent **Sensitivity Curve (`感光曲线`)** and a **Scatter (`散射`)** toggle that inserts a localized optical scatter filter layer directly above that sense point's chromogenic layer. **Exclude** markers notch out unwanted bands and split adjacent sense regions without forcing full-spectrum coverage, preserving cleaner band separation. |
| **Assemble (`拼装`)** | Converts the Sensory & Style stack into an editable stack of Chromogenic Layers (fitting 129-point stacked curves into clean draggable control points). |
| **Total Source Coverage (`总来源波长覆盖`)** | Persistent spectral bar showing the true absorption utilization of all visible Chromogenic Layers. |
| **Energy Curve (`能量曲线`)** | Global `EV -> EV` PCHIP energy curve applied prior to spectral upsampling (defaults to 3 control points; packaged with the lightplate). |
| **Dynamic Range (EV) (`宽容度 (档位)`)** | Edited inside the **Energy Curve** overlay (`3.0–32.0 EV`, default `12.0 EV`), controlling both shadow-toe and highlight-shoulder latitude of the Virtual Ideal Sensor; packaged with the lightplate. |
| **Style Cards (`风格0`, `风格1`, …)** | Unified fast-grading cards prior to assembly (long-press the eye icon to preview up to that card). Each card includes a standalone top **Eyedropper** and two boxed groups—**Group 1** (`Wavelength`, `Purify Strength`, independent dual sliders `Vividness Control` and `Fade Control`, `Texture Control`) and **Group 2** (`Luminance`, `Color Enhance`, `Color Warp`):<br>• **Eyedropper (`吸管工具`)**: Samples wavelength & luminance EV directly from the unstyled sensitized render via a 2× loupe.<br>• **Wavelength (`波长选择`)**: Composite range slider with toggleable asymmetric left/right tolerances & softness.<br>• **Purify Strength (`纯化强度`)**: Cooperatively optimizes absorption and stray-light tolerance under D65 white-balance lock.<br>• **Vividness Control (`显色控制`)**: Dual slider (strength + color bias) boosting vividness with optional hue pull.<br>• **Fade Control (`褪色控制`)**: Dual slider (strength + color bias) regulating fade and self-inhibition with optional hue pull.<br>• **Texture Control (`纹理控制`)**: Frequency-selective texture curve driving underlying Chromogenic **Texture Activation** at the chosen wavelength.<br>• **Luminance (`明度选择`)**: Asymmetric range slider dynamically anchored to the photo's real EV span.<br>• **Color Enhance (`色彩增强`)**: Luminance-preserving complementary color boost/attenuation.<br>• **Color Warp (`色彩扭曲`)**: Circular hue rotation (`-0.50` to `+0.50`, corresponding to `-180°` to `+180°`) free of rainbow wrap banding. |
| **Temporary / Packaged Lightplates** | **Temporary** snapshots save in-session states; **Packaged Lightplates** distinguish **Style-type** (un-assembled Sense + Style stack) and **Imaging-type** (assembled layer stack), embedding lossless metadata into **PNG files with customizable cover previews** (backward-compatible with `.pm` files) stored under `Lightplates/`. |

#### B. Chromogenic Layer (`显色层`)
| Term | Meaning |
| :--- | :--- |
| **Source Wavelengths (W) (`来源波长 (W)`)** | One or more target spectral bands (`Wavelength nm`, asymmetric `Tolerance nm`, `Softness`) plus a per-source **Sensitivity Curve (`感光曲线`)** shaping spectral response across the band. |
| **Eyedropper & Residual Preview (`吸管取色 / 长按眼睛看余光`)** | Eyedropper shows the **incident light arriving at this layer**; long-pressing a layer's eye icon previews **Residual Light (`余光`)** transmitted through that layer in real time. |
| **Absorption (`吸收率`)** | Fraction of matched incident energy absorbed into this layer's latent excitation (`0.0–1.0`). |
| **Stray Light Tolerance / Permeability (`杂光容差 / 杂光透性`)** | Spectral margin (amber bar) and bypass ratio (`0.0–1.0`) controlling how out-of-band stray light passes cleanly to lower layers. |
| **Inhibition Tolerance (`抑制容差`)** | Threshold sensitivity controlling how easily excitation triggers photochemical suppression. |
| **Self / Adjacent / Cross Inhibition (`本层 / 邻层 / 跨层抑制`)** | Suppresses high-excitation output within the same layer, neighboring layers, or non-adjacent distant layers (when V-DIR is off). |
| **V-DIR (`显色抑制开关`)** | **Visual Directional Inhibition**: Replaces fixed Adjacent/Cross sliders with unified **Chroma Inhibition (`显色抑制`)** (`0.0–1.0`, default `0.12`) and **D-Chroma Tolerance (`D显色容差`)** (`0.0–1.0`, default `0.35`). Derives each layer's pure output chromaticity from Curve B at `0 EV` (independent of layer gain), solves regularized **NNLS** to target the releasing layer's complementary color, and uses **D-Chroma Tolerance** to smoothly relax from exact complementary inhibition (`0.0`) to uniform inhibition of all other layers (`1.0`). |
| **Texture Activation (`纹理激活`)** | 6-band log-spaced spatial-frequency curve (`y < 1.0` releases self-layer inhibitor; `y > 1.0` releases V-DIR inter-layer inhibitor) powered by a fast self-guided pyramid. |
| **Merged A/B Dual Curves (`A/B 合并双曲线编辑器`)** | Edits **Curve A (Intensity, `EV -> EV`)** and **Curve B (Output Color, `EV -> Hue` full closed visible loop)** in one overlay with optional X-axis **Snap (`吸附`)** and 3 default control points. |
| **Output Wavelength Softness (`输出波长柔性`)** | Controls spectral purity vs. broad pastel softness of emitted virtual laser light (inside Curve B editor). |
| **Gain (`增益`)** | Output emission multiplier (`0.0–4.0`) for the layer's virtual laser signal. |

#### C. Filter Layer (`滤镜层`)
| Term | Meaning |
| :--- | :--- |
| **Color Filter Curve (`滤色曲线`)** | `Wavelength -> Emphasis` curve (`380–780 nm`) controlling emphasized colors rather than directly defining filtered-out wavelengths. |
| **Scattering (`散射`)** | Dual slider combining 4-level heavy-tailed Moffat optical bloom/halation strength (`0.0–1.0`) and relative-luminance threshold (`0.0–1.0`, default `0.50`) to target bright highlights smoothly without blurring fine edges. |
| **Reflection (`反射`)** | Internal optical back-reflection flare across the filter plane. |

### 2.3 Projection (`投影`)
Models the **Virtual Ideal Sensor** geometry, exposure trim, color encoding, and queued export.

| Term | Meaning |
| :--- | :--- |
| **Auto Exposure Calibration (`自动曝光标定`)** | **Lock Restore (`锁定还原`)** (default) locks post-imaging overall luminance back to the Restore stage's `0 EV` baseline via P98-Winsorized power-mean metering (matching `0.184` middle grey under Average Metering or original decoded luminance under Original mode); **Follow Restore (`沿用还原`)** disables post-imaging auto-recalibration and directly preserves the Lightplate stack's net brightness shift. |
| **Projection Exposure (EV) (`投影曝光 (EV)`)** | Virtual sensor exposure trim (`-5.0` to `+5.0 EV`). |
| **Crop & Orientation (`裁切与方向旋转`)** | Interactive **Crop (`裁切`)** with **Free / Original / `1:1` / `4:3` / `3:2` / `16:9`** aspect modes, fine **Rotation (`-45°` to `+45°`)**, and quick **Rotate Left/Right 90° (`左旋/右旋 90°`)**. |
| **Distortion Correction (`畸变矫正强度`)** | Radial/tangential lens distortion correction (`0.0–1.0`, default `1.0`) from embedded camera profiles (Sony ARW `0x7037` & Adobe DNG `WarpRectilinear`); embedded DNG `GainMap` vignetting compensation & bad-pixel opcodes are applied automatically during RAW decode. |
| **Output Color Space (`输出色彩空间`)** | Selects final primaries for preview and export: **sRGB**, **Display P3**, or **Rec.2020**. |
| **Background Export Queue (`后台导出队列`)** | Runs on an isolated on-demand GPU export engine and worker so **exporting no longer blocks live photo editing or previewing**, backed by an Android **Foreground Service** keepalive (WakeLock + high-visibility progress notification) to prevent the OS from terminating background exports. Exports to **JPG**, **PNG**, **8-bit / 16-bit TIFF**, and **Ultra HDR GainMap JPG**, with independent **EXIF** and **GPS** preservation toggles. |

---

## 3. Raw Engineer, Android Pro Camera, Library & In-App Updates

### Raw Engineer (`底片工程`) & Double Exposure Assist
- **Layered Multi-Exposure Compositing**: Multi-select photos on Home to create a **Raw Engineer** project (up to 50 plates and 3-level nested groups). Arrange plates with transform/flip controls, adjust per-plate Energy Curves, apply **Group Filters (`组滤镜`)**, shape interactive editable **polygon Cutout (`镂空`)** masks (drag vertices, click/tap edges to insert vertices, pan/scale/rotate/double-tap flip, with invert, blocking strength, inner/outer feather & directional gradient), and export merged 32-bit float `.pmdng` negatives in the background to `PMCamera/`.
- **Double Exposure Assist Camera**: Launch the double-exposure assist viewfinder directly from the Editor preview to align live shots against your current grade.

### Android Camera2 RAW & HDR Camera
- **Live Lightplate Sub-Preview & Spectral Ribbon**: Shoot RAW with real-time Lightplate rendering, adjust Style lightplate parameters directly via the live spectral ribbon, click the sub-preview to toggle **left/right-handed layout**, and **long-press any lightplate card** to set it as the camera default.
- **Horizon Level (`水平仪`) & Record Angle (`记录角度`)**: Live horizon line with side LED alignment grooves and zenith/nadir 2-axis vertical assist on the main preview. Single-tap **Record Angle** (symmetric to the front-camera toggle) to save the current orientation and align to it across lenses (including front/rear mirror-aware sync); double-tap to clear back to standard horizon mode.
- **Full Manual, Priority AE, Flash & Front Screen Fill-Light**: Multi-lens switching (automatically resetting per-lens manual capture parameters on switch), **P (Auto) / Tv (Shutter-Priority) / Av (ISO-Priority) / M (Full Manual)** closed-loop metering with exact **Shutter / ISO / EV** linkage, draggable outer **AE spot-metering ring** in P/Tv/Av modes (hidden only in full Manual M mode), **split AF/AE lock** (tap for temporary lock, long-press for permanent lock), dedicated **Flash button** (pre-meters AF/AE before capture; also activates **front screen fill-light** on front-facing cameras), per-shot capture haptics, and hardware volume-key shutter.
- **Camera2 Optical Compensation & Capture Metering**: Uses embedded Camera2/DNG metadata including **`GainMap` vignetting compensation**, `OpcodeList1` bad-pixel maps, and `NoiseProfile` gain soft-capping (re-running **Lens Calibration** once after upgrading is recommended). All photos captured by the camera unconditionally default Restore metering to **Average Metering** (Projection in **Lock Restore**); tap-to-meter spot exposure and capture-time EV offsets are applied directly onto **Projection Exposure (EV)** post-capture.
- **Multi-Frame Burst HDR & 32-Bit `.pmdng` Synthesis**: Powered by an independent Rust implementation of **Hasinoff et al. (SIGGRAPH Asia 2016)** pyramid alignment + 8×8 DCT fusion, outputting 32-bit IEEE float `.pmdng` negatives with embedded previews (rename to `.dng` to view directly) under `PMCamera/`. For JPEG-only sensors with HDR enabled, bracketed captures are merged into high-bit-depth `.pmdng` negatives for full spectral grading.
- **Export Pixels & Camera Reset**: Choose **None / Half / Full** automatic post-capture export resolution (disable auto-export for maximum burst speed), or reset camera settings to defaults while preserving lens calibration profiles.
- **Auto Lens Calibration & Diagnostics**: On first launch, only the main camera is enabled to avoid uncalibrated multi-lens HAL issues; features upgraded OEM hidden multi-lens discovery, non-Qualcomm Camera2 platform compatibility policies, per-lens preview orientation calibration, and the built-in **Lens Calibration** tool (`LensCalibrationPage`) probing white balance, tone parity, capture latency, and distortion opcodes, plus unified single-TXT Debug diagnostic export.
  > **Device Compatibility Note**: The camera pipeline has been tested primarily on select Samsung, Xiaomi, and vivo devices; behavior on all Android models (especially some non-Qualcomm SoCs) cannot be guaranteed due to OEM Camera2 HAL differences. Please attach the calibrated Debug diagnostic report when reporting camera issues.

### Non-Destructive Library, File Workflow & In-App Updater
- **Non-Destructive Library & Unified Storage**: Imports `RAW/DNG/.pmdng`, `HEIC/HEIF`, `JPG/PNG/TIFF`, and Android system share intents without copying originals. On Windows, the app launches maximized by default, supports **drag-and-drop** and **`Ctrl+V` clipboard file/image paste import** (clipboard images are saved directly to `PMCamera/`), and stores project files and exported images cleanly together inside your configured export directory. Home thumbnails display filenames underneath (automatically rebuilt if external cache is cleared), and photos placed in `PMCamera/` are auto-imported on Home launch/resume: **green indicator dot** = RAW/`.pmdng` file, **red indicator dot** = `PMCamera` source *(deleting a red-dot item deletes the `PMCamera` file; for other photos, deleting only removes edit records and preserves originals)*.
- **Android Launcher Shortcut & Bilingual App Name**: Includes a **Camera** app icon shortcut on Android and automatically switches the launcher app name between `光子流星` and `Photon Meteor` based on system language.
- **In-App GitHub Version Selector & Updater**: Checks GitHub Releases (with multi-mirror fallback), lets you inspect release notes, jump to the GitHub repository page, and install any release version directly inside Settings—launching APK installation on Android or silent background self-update & restart on Windows.

---

## 4. Build & Self-Packaging

Photon Meteor is powered by a **Rust (`photon_core` + `photon_gpu` / `wgpu` + `photon_ffi`)** compute backend and a **Flutter** cross-platform UI.

### Prerequisites
- **Rust toolchain** (`cargo`, `rustup`) + Android target `aarch64-linux-android` + `cargo-ndk` (for Android builds)
- **Flutter SDK** (with Windows desktop & Android support enabled)
- **Visual Studio 2022** with MSVC C++ x64 build tools & CMake (for Windows builds)
- **Android SDK & NDK** (for Android builds)

### One-Click Build & Self-Packaging (Windows PowerShell)
Two helper scripts are included under `scripts/`:
- `scripts/build_all.ps1`: Runs Rust tests, compiles native `photon_ffi` libraries for Android (`arm64-v8a`) and Windows (`x64`), runs Flutter tests, and builds Android Release APK and Windows Release.
- `scripts/package_release.ps1`: Auto-detects the version from `app/pubspec.yaml` (or accepts `-Version`) and packages clean artifacts into `dist/v<Version>/` alongside `SHA256SUMS.txt`.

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

Packaged outputs are placed in `dist/v1.3.7/`:
- `Photon-Meteor-v1.3.7-android-arm64.apk`
- `Photon-Meteor-v1.3.7-windows-x64.zip` (extract and run `photon_meteor.exe`)
- `SHA256SUMS.txt`

---

## 5. License & Attribution

This project is licensed under **Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International ([CC BY-NC-SA 4.0](LICENSE))**.

- **Non-Commercial Use Only**: Commercial use of Photon Meteor, its source code, compiled binaries, or derivative works is strictly prohibited without prior written permission from the author.
- **Attribution Required**: If you reference, study, fork, or build upon Photon Meteor, please credit the author:
  > **Photon Meteor (光子流星)** by **Garland** ([github.com/Garland677](https://github.com/Garland677)) — [https://github.com/Garland677/Photon-Meteor](https://github.com/Garland677/Photon-Meteor)
- See [NOTICE](NOTICE) for full attribution details.
