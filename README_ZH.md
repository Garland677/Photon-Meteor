<div align="center">
  <img src="docs/assets/icon.png" alt="Photon Meteor Icon" width="96" />
  <h1>光子流星 (Photon Meteor)</h1>
  <p><strong>面向 Android 与 Windows 的仿物理光谱成像照片调色软件与专业 RAW 相机</strong></p>
  <p>
    <img alt="Version" src="https://img.shields.io/badge/version-1.3.4-blue.svg" />
    <img alt="License" src="https://img.shields.io/badge/License-CC%20BY--NC--SA%204.0-lightgrey.svg" />
    <img alt="Platforms" src="https://img.shields.io/badge/Platforms-Android%20(arm64)%20%7C%20Windows%20(x64)-success.svg" />
  </p>
  <p>
    <a href="README.md">English</a> | <strong>简体中文</strong>
  </p>
</div>

---
<img width="3428" height="2742" alt="ResizedImage_2026-12-12_01-10-20_1947" src="https://github.com/user-attachments/assets/bb7aed83-edc8-4c08-9478-1d0394664577" />
<img width="3840" height="2112" alt="2026-12-07_00-20-58" src="https://github.com/user-attachments/assets/f6736879-704e-4c6d-a4bb-16185a67ad2d" />
<img width="225" height="228" alt="2026-12-22_23-41-08" src="https://github.com/user-attachments/assets/7d4f6b5d-102e-49ad-acc2-3b6a98122c4d" />支持我

## 1. 设计原理、光片渲染管线与学术致谢

### 核心创新 —— 光片层（Lightplate）与虚拟激光→虚拟传感器范式
与市场上现有的胶片模拟软件不同，**光子流星并不是在进行传统胶片复刻**：
- 本项目**完全没有介入**真实胶片密度测量、银盐颗粒（Grain）、负片（Negative）、放大机（Enlarger）、相纸（Photographic Paper）以及扫描（Scanning）等一系列模拟或负转正折损环节。
- 核心载体**光片层（Lightplate）**采用纯正向光化学数字成像逻辑：
  1. **32 波段连续波谱还原**：输入的 `RAW/DNG`、`HEIC/HEIF`、`JPG/PNG/TIFF` 或 Android Camera2 多帧 HDR RAW 照片先被解码并线性化至宽色域 Linear Rec.2020；随后通过预计算的 **32×32×32 最大平滑度凸二次规划（Convex-QP）直接反射率 LUT**（基于线性 Duffy 色度映射与 CIE D65 标准光源，双线性插值误差 `< 1e-5`）将 RGB 还原为 **380–780 nm** 连续 32 波段物理光谱，彻底消除 sRGB 色域边界色斑与断层。
  2. **自上而下逐层穿透**：32 波段连续入射光经全局**能量曲线**后从光片栈顶部进入，依次穿过**滤镜层**与**显色层**（支持单来源波长**感光曲线**调节）。
  3. **吸收、杂光筛分与显色抑制**：各层在设定的来源波长范围内吸收光能、筛选并放行杂光，并产生层内与层间的光化学显色抑制（含 **V-DIR** 方向性显色抑制，以及基于 6 频段自引导多尺度频率金字塔的**纹理激活**空间频率抑制）。
  4. **虚拟激光直出 → 理想虚拟传感器捕获**：显色层直接依据 **曲线 A（光强输出）** 与 **曲线 B（闭环全可见色相输出）** 发射纯数字光信号——视作**虚拟激光（Virtual Laser）**，直接投射到支持 **3–32 EV 宽容度**与 AgX 风格高光滚降的**理想虚拟传感器（Virtual Ideal Sensor）**捕获得到成片。

```mermaid
flowchart TD
    A["输入照片 (RAW / DNG / HEIC / JPG / PNG 或 Android Camera2 多帧 HDR RAW)"] --> B["还原阶段 (线性 Rec.2020、Bradford 白平衡、抗混叠像素合并、2D 引导滤波亮部/暗部)"]
    B --> C["32 波段波谱还原 (380-780 nm, 32x32x32 最大平滑度直接反射率 LUT)"]
    C --> D["成像阶段：模块化光片与风格工具栈 (支持 PNG 封面封装)"]
    subgraph D ["成像阶段：光片与风格工具"]
        direction TB
        D0["光片全局参数 (能量曲线、3-32 EV 宽容度、风格工具栈)"]
        D1["滤镜层 (滤色曲线、4 阶 Moffat 散射、反射)"]
        D2["显色层 (来源波长 W、感光曲线、吸收率、杂光容差与透性)"]
        D3["光化学显色抑制 (本/邻/跨层、V-DIR 开关、6 频段纹理激活)"]
        D4["虚拟激光直出 (A/B 合并双曲线、输出波长柔性、增益 0-4.0)"]
        D0 --> D1 --> D2 --> D3 --> D4
    end
    D --> E["叠加后的虚拟激光 Linear Rec.2020 数字信号"]
    E --> F["理想虚拟传感器 - 投影阶段 (自动曝光标定、投影曝光、裁切/畸变、色彩空间)"]
    F --> G["后台排队导出 (JPG / PNG / 8 & 16-bit TIFF / Ultra HDR GainMap JPG)"]
```

### 内置光片预设（v1.3.4）
光子流星内置 16 款光片，开箱即用于调色与相机实时取景：
- **自然（Natural）**：忠实还原、平直均衡的中性光谱基线。
- **冷水（Cold Water）**：把当下用清水洗了一遍，感觉有些凉，东西仿佛变得更干净了，但又仿佛什么也没变。你再洗了一次，旧的东西还是旧的，新的东西还是新的。
- **胶片（Film）**：光子流星的经典光片质感。
- **玻璃房（Glass Room）**：干净、清晰、坚实。玻璃房除了透过光线以外，它什么也不做。但纯粹本身却令人感动，你知道那光影中没杂质，你看见的东西是真实的，正如同你想象的那样……
- **鲜活（Vivid）**：空气很新鲜，心情也很好，水果都很甜，小动物们的皮毛都长艳了。这世界令人开心，你爱这个世界。
- **零度（Zero Degree）**：整个场景就在这里，没有激动心情的色彩，没有刻意操作的明暗，噪声随意地洒在其中，你正拍摄着一个仿佛不值得拍摄的场景。
- **严冬（Severe Winter）**：已经冷了很久了，树林没有颜色，大街上也了无生气。覆盖着白霜的水果摊让你没有食欲，餐桌上的剩菜也不见得能唤醒你的味蕾。望向飘着小雪的窗外，冬天太冷了，太冷了……
- **雨后（After Rain）**：当你望向窗外的时候，雨已经停了，然后你打开窗户给房间透气，又被那清新的空气吸引而出了门。湿漉漉的地面，泛着光的墙壁，挂着水珠的树叶，它们才经历了被你忽略的一场雨。
- **角落（Corner）**：就像在暗处偷窥这个世界，日常的光线显得温暖又刺眼。你上次活在这世界是什么时候……你不记得了，但你还想再看这世界一眼。
- **害羞（Shy）**：就像是返老还童，也像是氛围过敏。皮肤变得白里透红，世界变得吹弹可破，血液涌上大脑的那一刻，世界仿佛不同了。
- **傍晚的风（Evening Breeze）**：太阳还没落山的时候，交通开始繁忙起来。结束了工作和学习的人们在大街上拥堵，夕阳的余晖挤进人群和树叶的缝隙。一阵轻风扶过，往日的回忆与当下的生活在此交融。
- **番茄汤（Tomato soup）**：一种活力的番茄感觉，但刻意避免了又冰又酸的质感，是温热的番茄汤。黑场有一定抬高，但保持了一种临场的对比度，使画面不至于成为一种「过去的美好回忆」。在番茄汤中，温暖美好的感觉依然是在当下的，这美好正在照片中袭来，而非正在逝去。
- **金箔（Gold Leaf）**：蒙了一层金箔在底片上，看见的东西像是被金粉撒上，闪闪发光。你知道东西并没有变成金子，但你会忘掉它，而沉入这金箔带来的幻美。
- **印蒂卡（Indika）**：名字取自同名游戏。印蒂卡是一名修女，她借着一次送信的机会逃离了捆绑人心的寺院，但自由的路程告诉她，爱情与死亡相随，自由与罪孽捆绑。调色呈现中，保留了那种冷漠冰凉的雪景世界，但通过对肤色的处理，附加了一种禁欲的炙热，就像印蒂卡一样。
- **苦艾酒（Absinthe）**：你从那瓶绿色的酒中看世界，和他人产生一点隔阂，一株苦艾被浸泡在其中，尤其惹人怜爱。你上了头，不愿离开，宁愿这世界失去大小，却还剩色彩。
- **鲸（Whale）**：你沉入了深海，但这里并不死气沉沉。那个庞然大物温柔地陪着你，水面上的世界也没有离你而去。

### 学术致谢与核心算法参考
光子流星在光谱还原、多帧 RAW 合成、边缘保持滤波及色彩科学方面借鉴并致谢以下开源灵感与学术成果（所有计算管线均由 Rust / WGSL / Dart 独立自主实现）：
- **开源与色彩工程灵感**：
  - **SpektraFilm / `agx-emulsion`**：启发了本项目 RGB 到连续物理光谱还原与层间 DIR 显色抑制的核心建模思路。
  - **AgX Display Rendering Transform**（Troy Sobotka 等）：用于虚拟理想传感器的色域护色内缩/回扩与平滑高光肩部滚降。
- **光谱重建与色彩科学**：
  - **W. Jakob & J. Hanika (2019)**, *"A Low-Dimensional Function Space for Efficient Spectral Upsampling"*, *Computer Graphics Forum (Eurographics)* — 广色域平滑波谱还原理论基础。
  - **I. Mallett & C. Yuksel (2019)**, *"Spectral Primary Decomposition for Rendering with sRGB Reflectance"*, *EGSR 2019* — 连续平滑反射率光谱分解参考。
  - **B. Kang et al. (2002)** 与 **K. M. Lam (1985, Bradford CAT)** — 线性 Rec.2020 黑体色温估算与色适应白平衡矩阵变换。
  - **CIE 1931 2° / CIE D65** 与 **CIE 1976 L\*** — 光谱投影、白点射线求交吸管及滑块轨道人眼感知明度标尺。
- **多帧 RAW HDR 合成与去马赛克**：
  - **S. W. Hasinoff et al. (2016)**, *"Burst Photography for High Dynamic Range and Low-Light Imaging on Mobile Cameras"*, *ACM Transactions on Graphics (SIGGRAPH Asia 2016)*（HDR+）— Android Camera2 多帧 Bayer RAW 金字塔分块对齐与 8×8 频域 DCT 维纳融合 HDR 合成管线。
  - **H. S. Malvar, L. He & R. Cutler (2004)**, *"High-Quality Linear Interpolation for Demosaicing of Bayer-Patterned Color Images"*, *IEEE ICASSP 2004* 与 **J. F. Hamilton & J. E. Adams (1997)** — 边缘限幅抗振铃/抗拉链 5×5 Bayer RAW 去马赛克。
  - **D. P. Mitchell & A. N. Netravali (1988)**, *"Reconstruction Filters in Computer-Graphics"*, *ACM SIGGRAPH 1988* — RAW 线性像素合并（`1/4` / `1/9` / `1/16`）可分离抗混叠重采样核。
- **边缘保持滤波、纹理频率与光学散射**：
  - **K. He, J. Sun & X. Tang (2010 / 2013)**, *"Guided Image Filtering"*, *ECCV 2010 / IEEE TPAMI 2013* — 用于还原区 2D 无光晕高光/阴影恢复，以及显色层「纹理激活」的 6 频段快速自引导多尺度频率金字塔。
  - **A. F. J. Moffat (1969)**, *"A Theoretical Investigation of Focal Stellar Images in the Photographic Emulsion"*, *Astronomy & Astrophysics* — 滤镜层 4 阶多尺度重尾光学散射 PSF。
- **曲线数学与 HDR 标准**：
  - **E. Catmull & R. Rom (1974)** / **F. N. Fritsch & R. E. Carlson (1980)** 对称单调三次 Hermite 样条（全局曲线插值）与 **Ramer–Douglas–Peucker (1972 / 1973)**（拼装时将风格叠加曲线高精度拟合为简洁控制点）。
  - **ISO/IEC 21496-1 与 Google Ultra HDR v1** — 纯 Rust 无损 Ultra HDR GainMap JPG 编码。

---

## 2. 编辑界面三大区域全术语释义

光子流星支持**横屏与竖屏自适应布局**、Windows 沉浸式自定义标题栏、无彩色金属拉丝三档主题（**系统 / 明亮 / 暗黑**）、程序化 **32-bit 高位深内置参考图**、**滑块 CIE L\* 实时物理可视化**、全屏预览基本 EXIF 图片信息、全局 **300 ms 统一长按**（桌面端等价鼠标右键）、拖离/右键取消交互、**并排对比（SBS）** 以及 **2× 角落放大镜吸管**。编辑区分为三大板块：**还原（Restore）**、**成像（Imaging）** 与 **投影（Projection）**。

### 2.1 还原区（Restore）
负责在光线进入光片层之前，校准并准备线性物理光场。

| 术语 | 含义说明 |
| :--- | :--- |
| **光强测光（Exposure Metering）** | 决定进入还原流程前的初始光强基准：**原始光强（Original）**（默认，`0 EV`）严格保留原始解码曝光与真实场景动态范围；**平均测光（Average Metering）** 自动对全图平均亮度做归一化校准。 |
| **光强 (EV)（Light Intensity (EV)）** | 在线性空间对入射光场进行的曝光增减调节（`-8.0` 至 `+8.0 EV`），支持**自动光强还原**。 |
| **色温（Temperature）** | 沿冷蓝—暖黄黑体轨迹调整白平衡（`-100` 至 `+100`）。 |
| **色调（Tint）** | 沿绿—品红方向微调白平衡偏移（`-100` 至 `+100`）。 |
| **亮部（Brights）** | 基于 2D 引导滤波基础-细节分解的边缘保持亮部压暗/提亮，消除白边光晕伪影。 |
| **暗部（Darks）** | 在线性光域进行的边缘保持暗部细节提亮或压暗。 |
| **像素合并（Pixel Binning）** | 在 RAW 解码阶段进行抗混叠合并（**原始 / `1/4` / `1/9` / `1/16`**），支持设置 `>2100 万像素` 默认自动 `1/4`，以分辨率换取极暗部色彩噪点的显著净化。 |

### 2.2 成像区（Imaging）
核心工作区，包含光片全局曲线、全光谱自适应初始化、风格工具栈以及可逐层精调的显色/滤镜层。*（自 v1.2.0 起，**能量曲线**与**宽容度**均已移入成像区并随光片一并封装。）*

#### A. 全光谱自适应初始化（感光 / 风格）、光片全局参数与封装
| 术语 | 含义说明 |
| :--- | :--- |
| **感光 / 风格子页（Sense / Style）** | 拼装前可在 **感光**（设定光谱波段锚点与排斥波段）与 **风格**（通过统一风格卡片快速调色）之间自由切换。 |
| **感色点 / 排斥波段（Sense / Exclude）** | 在直线全光谱色带上拖拽设定主响应锚点（`380–780 nm`）及渗透顺序；**排斥点**可自动将相邻感色区域拆分为多段独立吸收区间，且拼装时不再强制铺满全光谱，各层更容易获得干净的色彩分离。 |
| **拼装（Assemble）** | 将感光与风格栈合成为可逐层精调的显色层栈（自动将叠加的高精度曲线拟合为简洁可拖动的控制点）。 |
| **总来源波长覆盖（Total Source Coverage）** | 成像区顶部横向光谱条，以真实吸收利用率明度汇总展示当前所有可见显色层的波段覆盖。 |
| **能量曲线（Energy Curve）** | 作用于波谱还原前的全局 `EV -> EV` 曲线（默认 3 控制点），随光片一并保存封装。 |
| **宽容度 (档位)（Dynamic Range (EV)）** | 控制理想虚拟传感器高光肩部滚降与宽容度档位（`3.0–32.0 EV`，默认 `12.0 EV`），随光片一并封装。 |
| **风格工具栈（`风格0`, `风格1`, …）** | 未拼装前通过多层可拖拽排序的统一风格卡片快速调色（长按眼睛图标可预览截至当前卡片的风格效果）：<br>• **吸管工具**：在无风格感光成图上采样目标波长与明度 EV（带 2× 角落放大镜）。<br>• **波长选择**：复合范围滑块（中心波长、可切换左右不对称容差与柔和度）。<br>• **纯化强度**：在 D65 中性白平衡守护下协同调节吸收率与杂光容差，提纯所选波段。<br>• **显色控制 / 褪色控制**：双滑块（强度 + 色彩偏向），调节白平衡锁定或向选定色相偏移的显色/褪色质感。<br>• **纹理控制**：控制所选中心波段的频率纹理表现，直接驱动底层显色层「纹理激活」。<br>• **明度选择**：动态锚定全图真实 EV 范围的不对称明度选区滑块。<br>• **色彩增强**：保明度双端协同色彩增强/减弱。<br>• **色彩扭曲**：消除跨边界彩虹色带的局部色相旋转（`-180°` 至 `+180°`）。 |
| **临时光片 / 封装光片** | **临时光片**用于编辑会话内暂存；**封装光片**分为 **风格类**（保留感光+风格栈）与 **成像类**（保存拼装后完整图层栈），现将无损光片数据嵌入带自选封面图的 **`.png`** 文件（向后兼容旧版 `.pm`）并保存在 `Lightplates/` 子目录。 |

#### B. 显色层（Chromogenic Layer）
| 术语 | 含义说明 |
| :--- | :--- |
| **来源波长 (W)（Source Wavelengths (W)）** | 定义本层感测的入射光谱波段（中心波长 `nm`、左右不对称容差与柔和度），每条波长配有独立的 **感光曲线（Sensitivity Curve）**。 |
| **吸管取色 & 长按看余光** | 进入吸管时画布显示**穿过上层到达本层的入射光**；长按图层眼睛图标可实时预览穿过本层后的 **余光（Residual Light）**。 |
| **吸收率（Absorption）** | 本层吸收匹配光谱转化为潜激发的比例（`0.0–1.0`）。 |
| **杂光容差 / 杂光透性** | 控制波段边缘杂光判定范围（底部琥珀标线）以及非目标杂光穿透给下层的透过率。 |
| **抑制容差（Inhibition Tolerance）** | 控制强激发区域触发显色抑制的灵敏度阈值。 |
| **本层 / 邻层 / 跨层抑制** | 控制同层自我抑制、邻近层抑制及远层跨层抑制（关闭 V-DIR 时独立生效）。 |
| **V-DIR 开关（方向性显色抑制）** | 开启后改为基于输出色相距离与增益的 **显色抑制（Chroma Inhibition）** 与 **D显色容差（D-Chroma Tolerance）** 统一物理方向性抑制。 |
| **纹理激活（Texture Activation）** | 基于 6 频段自引导空间频率金字塔的抑制剂释放曲线（`y < 1.0` 释放本层抑制、`y > 1.0` 释放 V-DIR 层间互补抑制）。 |
| **A/B 合并双曲线编辑器** | 在同一浮窗内联合编辑 **曲线 A（光强输出 `EV -> EV`）** 与 **曲线 B（输出颜色 `EV -> Hue` 闭环全可见色）**，支持 X 轴 **吸附** 与默认 3 控制点。 |
| **输出波长柔性（Output Wavelength Softness）** | 位于曲线 B 编辑器中，控制虚拟激光出射光谱的纯度与柔和宽带程度。 |
| **增益（Gain）** | 调节本层虚拟激光输出能量的整体倍率（`0.0–4.0`）。 |

#### C. 滤镜层（Filter Layer）
| 术语 | 含义说明 |
| :--- | :--- |
| **滤色曲线（Color Filter Curve）** | 按波长（`380–780 nm`）控制突出色彩表现的纯光学滤色曲线（控制突出的颜色而非直接定义滤过的颜色）。 |
| **散射（Scattering）** | 4 阶重尾 Moffat 光学柔辉/散射，支持相对亮度阈值（`0.0–1.0`，默认 `0.50`），在保留主体锐度的同时更自然地聚焦高光柔辉。 |
| **反射（Reflection）** | 模拟光学层界面产生的内部反射柔化效果。 |

### 2.3 投影区（Projection）
对应捕获虚拟激光总信号的**理想虚拟传感器**几何、曝光 trim 与导出设置。

| 术语 | 含义说明 |
| :--- | :--- |
| **自动曝光标定（Auto Exposure Calibration）** | **锁定原始（Lock Original）**（默认）或 **沿用还原（Follow Restore）**。 |
| **投影曝光 (EV)（Projection Exposure (EV)）** | 理想虚拟传感器的整体曝光补偿（`-5.0` 至 `+5.0 EV`）。 |
| **裁切与方向旋转（Crop & Orientation）** | 支持交互式 **裁切（自由/原比例）**、任意微调 **旋转角度** 以及快速 **左旋/右旋 90°**。 |
| **畸变矫正强度（Distortion Correction）** | 当检测到文件内嵌镜头畸变配置（Sony ARW `0x7037` / Adobe DNG `WarpRectilinear`）时，按 `0.0–1.0` 进行矫正。 |
| **输出色彩空间（Output Color Space）** | 选择预览与导出的目标色域：**sRGB**、**Display P3** 或 **Rec.2020**。 |
| **后台导出队列与全格式输出** | 后台非阻塞排队导出（Android 显示通知栏进度），支持 **JPG**、**PNG**、**8-bit / 16-bit TIFF** 与 **Ultra HDR GainMap JPG**，支持独立开关保留 **EXIF** 与 **GPS**。 |

---

## 3. 底片工程、Android 专业相机、相册管理与应用内更新

### 底片工程（Raw Engineer）与多重曝光辅助拍摄
- **多层底片多重曝光拼图**：在主页多选图片即可创建**底片工程**（支持最多 50 张底片与 3 层嵌套编组），可在底片工程编辑中分层摆放/翻转底片、调节能量曲线、添加**组滤镜**与支持反向选区及羽化/渐变的交互式笔迹**镂空**，并在后台导出新的 32-bit 浮点 `.pmdng` 底片至 `PMCamera/`。
- **多重曝光辅助拍摄**：在编辑页可直接以当前预览画面进入多重曝光辅助取景拍摄。

### Android Camera2 RAW & HDR 专业相机
- **实时光片取景与光谱丝带**：拍摄时实时渲染封装光片副预览（可调帧率），拖动光谱丝带即可在取景界面微调风格类光片的感光特性；单击副预览切换 **右手/左手模式**；**长按任意光片卡片**可将其设为相机默认光片。
- **专业手动控制、闪光灯与前置屏幕补光**：多物理镜头切换、精确 **快门 / ISO / EV** 数学联动、**AF/AE 拆分锁定**（单击临时锁定、长按永久锁定）、独立**闪光灯按钮**（后置执行 AE/AF 预备并闪光拍摄，前置支持开启**屏幕补光**）、每张拍摄完成震动反馈以及音量键触发快门。
- **多帧 HDR 合成与 32-bit `.pmdng` 底片**：内置基于 **Hasinoff et al. (SIGGRAPH Asia 2016)** 思路的多帧金字塔对齐与 8×8 DCT 融合管线，支持输出带内嵌预览图的 32-bit IEEE 浮点 `.pmdng` 底片存放于 `PMCamera/`（改后缀为 `.dng` 即可查看预览）；对于仅支持 JPG 输出的传感器，开启 HDR 时亦通过包围曝光合成高位深 `.pmdng` 文件以获得完整底片处理能力。
- **相机设置与性能控制**：支持 **导出像素（无 / 半 / 全）** 开关（可关闭自动导出以获得最高连拍/连续拍摄性能）与 **重置相机设置**（恢复该版本默认值且保留相机镜头校准参数）。
- **自动镜头校准与 Debug 诊断**：首次打开相机默认仅启用主摄（规避未校准前多摄兼容问题），内置自动校准工具自动探测并校准各镜头白平衡、影调、快门延迟与畸变信息，支持导出完整 Debug 诊断报告。
  > **机型适配说明**：相机功能目前仅在个别三星、小米与 vivo 机型实测，无法保证适配所有 Android 机型（特别是非高通平台机型）。若需反馈相机问题，请附带校准后的 Debug 诊断数据。

### 非破坏性相册、统一目录生态与应用内更新
- **多格式导入与统一目录储存**：支持 `RAW/DNG/.pmdng`、`HEIC/HEIF`、`JPG/PNG/TIFF` 导入与 Android 系统分享直达；Windows 端工程文件与导出图片现已统一存放于软件设置的导出目录。主页缩略图下方显示文件名（缓存被外部清理后自动重建缩略图）；将照片放入导出目录的 `PMCamera/` 文件夹后，下次打开或回到主页时自动扫描导入：缩略图左下角 **绿灯** 表示 RAW/`.pmdng` 原片、**红灯** 表示源自 `PMCamera/`（注意：在主页删除红灯文件会同步永久删除原图；其他导入照片原图若丢失会拒绝打开，但编辑参数仍保留供复制粘贴）。导出目录默认区分 `Lightplates/` 与 `PMCamera/` 两个子目录。
- **Android 桌面快捷方式与双语应用名**：支持长按桌面图标直接进入「相机」快捷方式；Android 桌面显示的应用名称随系统语言自动切换为「光子流星」或 `Photon Meteor`。
- **应用内 GitHub 版本检查与更新**：可在设置中自动检查 GitHub Releases 版本（内置多镜像线路回退），支持直达 GitHub 仓库主页、自由选择历史或最新版本并显示下载进度、取消与更新说明；Android 端直接安装更新 APK，Windows 端通过后台无黑窗替换脚本自动更新并重启。

---

## 4. 自主编译与一键打包

光子流星采用 **Rust (`photon_core` + `photon_gpu` / `wgpu` + `photon_ffi`)** 高性能计算核心与 **Flutter** 跨平台界面构建。

### 环境依赖
- **Rust 工具链**（`cargo`、`rustup`）+ Android 目标 `aarch64-linux-android` + `cargo-ndk`（如需编译 Android）
- **Flutter SDK**（已启用 Windows 桌面端与 Android 支持）
- **Visual Studio 2022**（MSVC C++ x64 工具集与 CMake，用于编译 Windows）
- **Android SDK & NDK**（用于编译 Android APK）

### 一键编译与打包脚本（Windows PowerShell）
项目在 `scripts/` 下提供了开箱即用的自动化脚本：
- `scripts/build_all.ps1`：自动执行 Rust 单元测试、编译 Android (`arm64-v8a`) 与 Windows (`x64`) 原生 `photon_ffi` 动态库、运行 Flutter 测试，并产出 Debug APK、Release APK 与 Windows Release。
- `scripts/package_release.ps1`：自动读取 `app/pubspec.yaml` 版本号（也可通过 `-Version` 覆盖），一键编译并将成品整理输出至 `dist/v<Version>/` 目录，同时生成 `SHA256SUMS.txt`。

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

打包完成后，成品统一位于 `dist/v1.3.4/`：
- `Photon-Meteor-v1.3.4-android-arm64.apk`
- `Photon-Meteor-v1.3.4-windows-x64.zip`（解压后双击 `photon_meteor.exe` 即可运行）
- `SHA256SUMS.txt`

---

## 5. 许可证与署名说明

本项目采用 **知识共享 署名-非商业性使用-相同方式共享 4.0 国际许可协议（[CC BY-NC-SA 4.0](LICENSE)）**。

- **严禁商业用途**：未经作者明确书面授权，严禁将光子流星（包括源码、编译产物及衍生作品）用于任何商业用途或盈利性场景。
- **引用必须署名作者**：如在研究、衍生项目、分享或文章中引用本项目，请清晰标注作者与来源：
  > **光子流星 (Photon Meteor)** by **Garland** ([github.com/Garland677](https://github.com/Garland677)) — [https://github.com/Garland677/Photon-Meteor](https://github.com/Garland677/Photon-Meteor)
- 完整版权与署名声明请参阅 [NOTICE](NOTICE)。
