<div align="center">
  <img src="docs/assets/icon.png" alt="Photon Meteor Icon" width="96" />
  <h1>光子流星 (Photon Meteor)</h1>
  <p><strong>面向 Android 与 Windows 的仿物理光谱成像照片调色软件</strong></p>
  <p>
    <img alt="Version" src="https://img.shields.io/badge/version-1.0.0-blue.svg" />
    <img alt="License" src="https://img.shields.io/badge/License-CC%20BY--NC--SA%204.0-lightgrey.svg" />
    <img alt="Platforms" src="https://img.shields.io/badge/Platforms-Android%20(arm64)%20%7C%20Windows%20(x64)-success.svg" />
  </p>
  <p>
    <a href="README.md">English</a> | <strong>简体中文</strong>
  </p>
</div>

---
<img width="3840" height="2112" alt="2026-12-07_00-20-58" src="https://github.com/user-attachments/assets/f6736879-704e-4c6d-a4bb-16185a67ad2d" />

## 1. 设计原理与光片渲染管线

### 致谢与波谱还原基础
光子流星的 RGB 波谱还原思路借鉴并感谢 **SpektraFilm**。在**还原（Restore）**阶段，输入的 RAW/DNG 或常规照片会先被解码并线性化至宽色域 Linear Rec.2020；随后通过 32 波段（**380–780 nm**）连续光谱基（Mallett-Yuksel 平滑分区基 + 宽色域 Rec.2020 非负凸混合 + CIE D65 标准光源）将每个像素的三通道 RGB 还原为物理连续光谱。

### 核心创新 —— 光片层（Lightplate）与虚拟激光→虚拟传感器范式
与市场上现有的胶片模拟软件不同，**光子流星并不是在进行传统胶片复刻**：
- 本项目**完全没有介入**真实胶片密度测量、银盐颗粒（Grain）、负片（Negative）、放大机（Enlarger）、相纸（Photographic Paper）以及扫描（Scanning）等一系列模拟或负转正折损环节。
- 核心载体**光片层（Lightplate）**采用纯正向光化学数字成像逻辑：
  1. **自上而下逐层穿透**：32 波段连续入射光从用户编排的光片栈顶部进入，依次穿过**滤镜层**与**显色层**。
  2. **吸收、杂光筛分与显色抑制**：各层在设定的来源波长范围内吸收光能、筛选并放行杂光，并产生层内与层间的光化学显色抑制（含 **V-DIR** 视觉方向性抑制）。
  3. **虚拟激光直出 → 理想虚拟传感器捕获**：显色层不再生成需要相纸放大的负片染料密度，而是直接依据 **曲线 A（光强输出）** 与 **曲线 B（输出颜色波长）** 发射出纯净的数字光信号——将其视作**虚拟激光（Virtual Laser）**，直接投射并由**理想虚拟传感器（Virtual Ideal Sensor）**捕获得到最终图像。

通过这一设计，光子流星在零颗粒、零负片损耗且支持自由模块化拼装的纯数字管线中，获得了一种全新可用的、具有胶片般色彩分离与高光质感的光片渲染管线。

```mermaid
flowchart TD
    A["输入照片 (RAW / DNG / JPG / PNG)"] --> B["还原阶段 (线性 Rec.2020、白平衡、像素合并、高光/阴影补偿、明度曲线)"]
    B --> C["32 波段波谱还原 (380-780 nm, 借鉴 SpektraFilm 思路)"]
    C --> D["光片层栈 (光线自上而下逐层穿透)"]
    subgraph D ["成像阶段：模块化光片"]
        direction TB
        D1["滤镜层 (滤色吸收曲线、散射、反射)"]
        D2["显色层 (来源波长 W、吸收率、杂光容差与透性)"]
        D3["光化学显色抑制 (本层 / 邻层 / 跨层 / V-DIR 开关)"]
        D4["虚拟激光直出 (曲线 A 光强 + 曲线 B 色相 + 输出柔性 + 增益)"]
        D1 --> D2 --> D3 --> D4
    end
    D --> E["叠加后的虚拟激光 Linear Rec.2020 数字信号"]
    E --> F["理想虚拟传感器 - 投影阶段 (自动曝光标定、宽容度、裁切/畸变、色彩空间)"]
    F --> G["最终输出图像 (PNG / TIFF / JPG / Ultra HDR / JIF)"]
```

---

## 2. 编辑界面三大区域全术语释义

光子流星编辑界面右侧面板将完整的仿物理光谱成像工作流划分为三大区域：**还原（Restore）**、**成像（Imaging）** 与 **投影（Projection）**。

### 2.1 还原区（Restore）
负责在光线进入光片层之前，校准并准备线性物理光场。

| 术语 | 含义说明 |
| :--- | :--- |
| **光强测光（Exposure Metering）** | 决定进入还原流程前的初始光强基准：**平均测光（Average Metering）** 自动对全图平均亮度做归一化校准；**原始光强（Original）** 严格保留原始解码曝光。 |
| **光强 (EV)（Light Intensity (EV)）** | 在线性空间对入射光场进行的曝光增减调节（`-8.0` 至 `+8.0 EV`）。 |
| **色温（Temperature）** | 沿冷蓝—暖黄黑体轨迹调整白平衡（`-100` 至 `+100`）。 |
| **色调（Tint）** | 沿绿—品红方向微调白平衡偏移（`-100` 至 `+100`）。 |
| **高光补偿（Highlights）** | 基于 2D 引导滤波基础-细节分解的边缘保持高光压暗/提亮，抑制光晕伪影。 |
| **阴影补偿（Shadows）** | 在线性光域进行的边缘保持暗部细节提亮或压暗。 |
| **像素合并（Pixel Binning）** | 在 RAW 解码阶段将相邻同色/拜耳像素合并（**原始 Orig / 四合一 2×2 / 九合一 3×3 / 十六合一 4×4**），以分辨率换取极暗部色彩噪点的显著净化。 |
| **明度曲线（Luminance Curve）** | 在波谱还原前作用的 1D 光强输入/输出（`EV -> EV`）PCHIP 曲线。 |

### 2.2 成像区（Imaging）
核心工作区，用于拼装、调控光片栈中的每一层光学与显色响应。

#### A. 全光谱自适应初始化与光片封装
| 术语 | 含义说明 |
| :--- | :--- |
| **风格（Style）** | 全光谱初始化拼装时的基底风格：**胶片（Film）** 自动配置 S 型反差曲线与层间抑制；**自然（Natural）** 保持平直、忠实还原。 |
| **感色点（Sense Point）** | 色带上的主响应锚点（`380–780 nm`），每个感色点将在拼装时生成一层对应的显色层。 |
| **感色点排序（上→下渗透顺序）** | 决定各显色层在光片中的上下堆叠顺序；光线自上而下穿透，上层先吸收后，余光再到达下层。 |
| **排斥点 / 排斥波段（Exclude Point / Excluded Bands）** | 在全光谱初始化中标记不希望被感色点囊括的波段，促使相邻感色点收缩其 Voronoi 容差边界以避开该波段。 |
| **波长 / 容差（Wavelength / Tolerance）** | 初始化锚点的中心波长（`nm`）与相对带宽容差权重。 |
| **拼装（Assemble）** | 将全光谱色带上的锚点方案合成为可逐层精调的显色层栈。 |
| **总来源波长覆盖（Total Source Coverage）** | 成像区顶部横向光谱条，汇总展示当前所有可见显色层的来源波长覆盖范围。 |
| **临时光片 / 封装光片（`.pm`）** | **临时光片**用于编辑会话内快速暂存当前成像栈；**封装光片（`.pm`）** 可将光片栈导出/导入为独立预设文件跨设备复用。 |

#### B. 显色层（Chromogenic Layer）
| 术语 | 含义说明 |
| :--- | :--- |
| **来源波长 (W)（Source Wavelengths (W)）** | 定义本层感测的入射光谱波段，每条波长均包含 **中心波长 (nm)**、**波长容差 (nm)** 与 **柔和度（Softness）**。 |
| **吸管取色（Eyedropper）** | 进入取色模式时，画布实时显示**已经穿过上层、实际到达本层的入射光**，点击或拖动取色即可反推出目标中心波长 `W`。 |
| **吸收率（Absorption）** | 本层从匹配到的入射光谱中吸收光能转为潜激发的比例（`0.0–1.0`），吸收越多，透射到下层的对应光能越少。 |
| **杂光容差（Stray Light Tolerance）** | 控制波段边缘杂光判定的阈值范围（波长条底部的琥珀标线直观标示当前杂光判定波段）。 |
| **杂光透性（Stray Light Permeability）** | 决定非目标杂光穿透本层的透过率（`1.0` 表示杂光不触发本层显色并完整透射给下层）。 |
| **抑制容差（Inhibition Tolerance）** | 控制高光/强激发区域触发显色抑制的灵敏度阈值。 |
| **本层抑制（Self Inhibition）** | 本层高光能量对自身输出强度的自我抑制，防止高饱和溢色或死白。 |
| **邻层抑制（Adjacent Inhibition）** | 关闭 V-DIR 时生效，表示本层对紧邻上下层的显色抑制强度。 |
| **跨层抑制（Cross Inhibition）** | 关闭 V-DIR 时生效，表示本层对非相邻远层产生的跨层显色抑制强度。 |
| **V-DIR 开关（方向性显色抑制）** | 开启后自动接管邻层/跨层抑制，改为通过基于光谱距离与增益的 **显色抑制（Chroma Inhibition）** 与 **显色容差（Chroma Tolerance）** 进行统一物理方向性抑制。 |
| **曲线 A（光强输出 / Curve A）** | 决定本层虚拟激光发射强度的 `EV -> EV` 响应曲线，控制反差与明暗密度。 |
| **曲线 B（输出颜色 / Curve B）** | 决定本层虚拟激光发射色相的 `EV -> Hue` 曲线，可实现不同曝光阶层的出射波长偏移（如高光偏暖、暗部偏青）。 |
| **输出波长柔性（Output Wavelength Softness）** | 位于曲线 B 编辑器中，控制虚拟激光出射光谱的纯度与柔和宽带程度。 |
| **增益（Gain）** | 调节本层虚拟激光输出能量的整体倍率（`0.0–2.0`）。 |

#### C. 滤镜层（Filter Layer）
| 术语 | 含义说明 |
| :--- | :--- |
| **滤色吸收曲线（Filter Absorption Curve）** | 按波长（`380–780 nm`）定义光学衰减率的纯滤色曲线，改变穿过该层后的光谱能量分布。 |
| **散射（Scattering）** | 模拟物理重尾 Moffat 光学柔辉/散射效果，在保留主体边缘锐度的同时让高光产生晕光扩散。 |
| **反射（Reflection）** | 模拟光学层界面产生的内部反射柔化效果。 |

### 2.3 投影区（Projection）
对应捕获虚拟激光总信号的**理想虚拟传感器**参数与最终出片几何/色彩设置。

| 术语 | 含义说明 |
| :--- | :--- |
| **自动曝光标定（Auto Exposure Calibration）** | **沿用还原（Follow Restore）** 保持还原段标定；**中灰感知（Mid-Grey Perceptual）** 通过虚拟中灰卡算法自动标定投影曝光；**平均测光（Average Metering）** 按画面平均光强归一化。 |
| **投影曝光 (EV)（Projection Exposure (EV)）** | 理想虚拟传感器的整体曝光补偿（`-5.0` 至 `+5.0 EV`）。 |
| **宽容度 (档位)（Dynamic Range (EV)）** | 控制中性锚定显示映射的高光肩部滚降与宽容度档位（`6.0–16.0 EV`）。 |
| **裁切与方向旋转（Crop & Orientation）** | 支持交互式 **裁切（Crop，含自由/原比例）**、任意微调 **旋转角度（Rotation）** 以及快速 **左旋/右旋 90°**。 |
| **畸变矫正强度（Distortion Correction）** | 当检测到文件内嵌镜头畸变配置（如相机厂商 RAW/DNG 畸变参数）时，可按 `0.0–1.0` 强度进行径向与切向矫正。 |
| **输出色彩空间（Output Color Space）** | 选择预览与导出的目标色域：**sRGB**、**Display P3** 或 **Rec.2020**。 |

---

## 3. 自主编译与一键打包

光子流星采用 **Rust (`photon_core` + `photon_gpu` / `wgpu` + `photon_ffi`)** 高性能计算核心与 **Flutter** 跨平台界面构建。

### 环境依赖
- **Rust 工具链**（`cargo`、`rustup`）+ Android 目标 `aarch64-linux-android` + `cargo-ndk`（如需编译 Android）
- **Flutter SDK**（已启用 Windows 桌面端与 Android 支持）
- **Visual Studio 2022**（MSVC C++ x64 工具集与 CMake，用于编译 Windows）
- **Android SDK & NDK**（用于编译 Android APK）

### 一键编译与打包脚本（Windows PowerShell）
项目在 `scripts/` 下提供了开箱即用的自动化脚本：
- `scripts/build_all.ps1`：自动执行 Rust 单元测试、编译 Android (`arm64-v8a`) 与 Windows (`x64`) 原生 `photon_ffi` 动态库、运行 Flutter 测试，并产出 Debug APK、Release APK 与 Windows Release。
- `scripts/package_release.ps1`：一键编译并将最终成品整理、重命名输出至独立的 `dist/v<Version>/` 目录，同时生成 `SHA256SUMS.txt`。

```powershell
# 1. 无个人发布签名证书时，直接自编译并打包 Android APK 与 Windows 绿色压缩包：
.\scripts\package_release.ps1 -AllowDebugReleaseSigning

# 2. 若需使用自己的 Android 正式签名证书，请先复制并填写配置模板：
copy app\android\key.properties.example app\android\key.properties
# 填写后直接运行：
.\scripts\package_release.ps1

# 3. 仅单独打包 Windows 或 Android：
.\scripts\package_release.ps1 -Target windows
.\scripts\package_release.ps1 -Target android -AllowDebugReleaseSigning
```

打包完成后，成品统一位于 `dist/v1.0.0/`：
- `Photon-Meteor-v1.0.0-android-arm64.apk`
- `Photon-Meteor-v1.0.0-windows-x64.zip`（解压后双击 `photon_meteor.exe` 即可运行）
- `SHA256SUMS.txt`

---

## 4. 许可证与署名说明

本项目采用 **知识共享 署名-非商业性使用-相同方式共享 4.0 国际许可协议（[CC BY-NC-SA 4.0](LICENSE)）**。

- **严禁商业用途**：未经作者明确书面授权，严禁将光子流星（包括源码、编译产物及衍生作品）用于任何商业用途或盈利性场景。
- **引用必须署名作者**：如在研究、衍生项目、分享或文章中引用本项目，请清晰标注作者与来源：
  > **光子流星 (Photon Meteor)** by **Garland** ([github.com/Garland677](https://github.com/Garland677)) — [https://github.com/Garland677/Photon-Meteor](https://github.com/Garland677/Photon-Meteor)
- 完整版权与致谢声明请参阅 [NOTICE](NOTICE)。
