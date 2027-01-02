<div align="center">

<p>
  <a href="README.md">English</a> | <strong>简体中文</strong>
</p>

<img src="docs/assets/hero-banner.jpg" alt="HeyoSync Hero Banner" width="100%" />

<h1>HeyoSync</h1>

<p>
  <strong>打破 Miracast 无线局限 · 全 GPU 零回读 4K@60fps HEVC 与无损 LPCM 局域网投屏引擎</strong>
</p>

<p>
  有线连有线 · 有线连无线 · 无线连无线 —— 同一局域网即可秒连 4K@60fps 大屏与 60GB 4K 蓝光原盘，兼顾「免装即投」与「原生超低延迟」
</p>

<p>
  <a href="https://github.com/HeyoCode/HeyoSync/releases/latest"><img src="https://img.shields.io/github/v/release/HeyoCode/HeyoSync?style=flat-square&label=Release&color=0071E3" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20(x64)-0078D6?style=flat-square&logo=windows&logoColor=white" alt="Windows 10/11" />
  <img src="https://img.shields.io/badge/Core-Rust%20%2B%20Tauri%20v2-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust + Tauri v2" />
  <img src="https://img.shields.io/badge/Video-Full--GPU%20HEVC%204K%4060-7C3AED?style=flat-square" alt="全 GPU HEVC 4K@60" />
  <img src="https://img.shields.io/badge/Audio-48kHz%20Lossless%20LPCM-0EA5E9?style=flat-square" alt="48kHz 无损 LPCM" />
  <img src="https://img.shields.io/badge/TV%20Receiver-Android%205.0%2B%20(Kotlin)-3DDC84?style=flat-square&logo=android&logoColor=white" alt="Android TV 5.0+" />
  <img src="https://img.shields.io/badge/Portable%20ZIP-4.15%20MB-2EA44F?style=flat-square" alt="Portable ZIP 4.15 MB" />
  <img src="https://img.shields.io/badge/TV%20APK-1.06%20MB-2EA44F?style=flat-square" alt="TV APK 1.06 MB" />
  <img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="MIT License" />
</p>

<p>
  <a href="#-立即下载"><strong>📦 立即下载</strong></a> •
  <a href="#-核心特性">核心特性</a> •
  <a href="#-对比-miracast">对比 Miracast</a> •
  <a href="#-系统架构与实测基线">架构与实测</a> •
  <a href="#-快速上手">快速上手</a> •
  <a href="#-从源码构建">从源码构建</a> •
  <a href="docs/user-guide.md">使用与排障指南</a>
</p>

</div>

---

## 🎯 为什么做 HeyoSync？

Windows 内置的 **Miracast** 强依赖电脑和电视的 Wi-Fi Direct 无线直连——台式机插网线、电视插千兆网口、或者跨越路由器有线/无线混合组网时根本无法使用；而市面上常见的投屏软件又往往臃肿（上百 MB）、充斥广告、强迫电视端装包或限制画质。

**HeyoSync** 用 **Rust 原生音视频引擎 + Tauri v2 轻量外壳 + Kotlin Android TV 接收端** 从零构建，做到：
- **极小体积**：完整绿色便携包（含桌面端与内嵌双 ABI 电视 APK）仅 **`4.15 MB`**，电视端 APK 仅 **`1.06 MB`**；
- **极低开销**：《灵动空间》极简悬浮窗设计，关窗自动销毁 WebView2 进程，以 **`< 35 MB`** 内存静默驻留系统托盘；
- **全能兼容**：支持免装 DLNA 原画推片、免装网页码跨端实时投屏，也提供功能更强的原生 Android TV 接收端，并支持电脑端 **纯 Rust 零依赖 ADB 一键远程安装**；
- **双语联动**：内置 **简体中文 / English** 一键切换，且 **Android TV 接收端与网页端会根据正在连接的电脑端语言自动免重启热切换**（连首次 4 位 PIN 配对弹窗都同步生效）。

---

## ✨ 核心特性

<div align="center">
  <img src="docs/assets/feature-showcase.jpg" alt="HeyoSync 三通道投屏特性" width="100%" />
</div>

### 1. 🖥️ 实时投画面 · 全 GPU 显存零回读 4K@60fps HEVC 与无损 LPCM
- **全 GPU D3D11 显存零回读管线**：DXGI / WGC → `ID3D11VideoProcessor`（显存内 BT.709 NV12 转换，实测仅 `~3.5 µs/帧`）→ `MFTEnum2` 同卡硬件 MFT（`IMFDXGIDeviceManager`），全程 **零 PCIe 回读**。
- **硬件 HEVC (4K@60fps) + H.264 High Profile 双栈协商**：直连支持硬解 HEVC 的电视自动启用硬件 **HEVC (H.265)**，解锁原生 **`3840×2160@60fps`（24 Mbps，各画质档较 H.264 省流 30%–40%）** 并注入精确 **BT.709 SPS VUI** 色彩元数据，老电视与浏览器无缝回退 H.264。
- **DWM 脏帧感知 VFR + 双环抗抖动流控**：静止桌面自动收敛至 `4 fps` 心跳保活（省流 95%+），画面一动下一帧 0ms 满血恢复 `60 fps`；双环 RTT 梯度 + 写阻塞流控显著抑制 Wi-Fi 抖动卡顿。
- **48kHz 16-bit 无损 LPCM 10ms 极速直通 + 多相 Sinc 抗混叠**：32 抽头 × 256 相位多相 Sinc 重采样 + TPDF 抖动，直推无压缩 LPCM 至电视端并配合 2ms 交叉淡变唇音锁相（误差锁死 ±25 ms 内）。
- **Win11 HDR 64KB LUT 自动校准与隐私防回声**：
  - 实时 HDR10/FP16 → SDR ACES 肩部色调映射，彻底消除 HDR 投屏发灰与过曝；
  - 支持 **单窗口隐私投屏**（隐藏系统黄框、聊天弹窗不穿帮）、**一键黑屏遮罩**，以及 Windows 免驱进程回环 + **三级防电脑失声自愈机制**。

### 2. 🎬 影院引擎 v2 · 60GB 4K 蓝光原盘秒推秒跳
- **智能 4 级硬件决策与无感自愈（自动模式）**：实时读取片源轨道（`ffprobe`，含横竖屏旋转矩阵与像素格式预筛）与已连接电视的真实点播硬解画像（独立核验 HEVC、10-bit、HDR10、Dolby Vision 与横竖屏 4K），自动匹配 **原画直推 (DirectPlay)**、**仅转音频 (DirectStream)** 或 **按需点播 CMAF fMP4 HLS (VodHls)**；支持推流瞬间异步首片预热、3.5 秒零请求防火墙/AP 隔离精准自检与阶梯无感降级续播。
- **按需点播 CMAF fMP4 HLS 秒跳与 4K HEVC 全 GPU 零拷贝**：4 秒强制硬编 IDR 切片，支持 `CUDA + HEVC` 10-bit/8-bit 显存零拷贝缩放、60fps 视频动态升 H.264 Level 4.2、24 分片前向背压流控与磁盘单向自动清理，60GB 4K 原盘任意进度秒跳不断流、不爆盘。
- **Vulkan `libplacebo` 全 GPU HDR10 / HLG / 杜比视界 Profile 5 色调映射**：优先启用零拷贝 Vulkan `libplacebo` 色彩映射（自动平滑回退 `CUDA / NVENC` 与 `zscale + hable`），并支持 **320 kbps 5.1/7.1 中置人声增强**，彻底杜绝老电视播 HDR/DV 发灰偏紫。
- **Media3 HLS 接收端、防乱码字幕与断点续播**：`HeyoSync TV v0.1.9` 升级 **Jetpack Media3 HLS** 原生 4K 点播硬解能力上报、5 秒快速连通探测与结构化故障码，配合内存自适应大缓冲（24 / 48 / 80 MB）、多音轨、倍速、遥控器 ±15s 回传、本地断点续播记忆与全编码防乱码 WebVTT 字幕（UTF-8 / GBK / GB18030 / UTF-16 与 60GB MKV 60 秒分段内嵌字幕提取）。

### 3. 🌐 网页码极速端 · 跨系统零安装
- 无需在电视、平板、投影仪或另一台电脑上安装任何软件，扫码或输入局域网短链即可通过浏览器 **WebSocket + fMP4 (MSE)** 低延迟全屏有声观看。
- 内置离线 SVG 二维码生成、一次性动态 Token 与跨站防劫持校验（CSWSH 防护），停投即刻销毁链接返回 `404`。

### 4. ⚡ 纯 Rust 双协议 ADB 远程一键装端与两步引导向导
- **前置权限防呆向导与无侵入端口预检**：自动识别当前电视品牌并联动展示 **11 套中英双语分步开启路径**（小米/澎湃、海信/Vidda、TCL/雷鸟、创维/酷开、华为/荣耀鸿蒙、索尼/Google TV、当贝、极米等），支持无侵入 TCP 端口连通检测（已开启设备自动绿灯直达推送），并对非 Android 封闭系统（LG webOS / 三星 Tizen / Apple tvOS）智能拦截引导至免装通道。
- 电脑端无需预先安装任何 `adb.exe` 工具，内置纯 Rust 实现的双协议 ADB 客户端：
  - **传统 `5555` 模式**：RSA 公私钥自动生成与持久化，兼容小米、海信、TCL、索尼、当贝等绝大多数安卓电视（最低支持 **Android 5.0 / API 21**）；
  - **Android 11+ / Google TV 无线调试**：完整纯 Rust 实现 **TLS 1.3 + SPAKE2** `6` 位配对码协议（支持已配对设备免配对码直连），一次性完成配对、推送安装与自动拉起。
- **安全信任白名单**：电视接收端首次连接弹出 **4 位随机 PIN 配对码**（亦可用遥控器直接点「允许并永久信任」），拒绝局域网陌生设备误投。

### 5. 🛡️ 智能设备发现、原生网卡过滤与安全在线更新
- **多协议融合发现与精准在线态**：协同流式并发 SSDP（支持单播兜底与 SSRF/体积防护）、物理网卡隔离 mDNS、常驻 **UDP `19839` 电视信标** 与 TCP `5555`/`19840` 实时探活；内置 **UPnP UDN 跨 IP 自动去重**（DHCP 换 IP 不留重影）、用户友好名保护、在线/离线明确区分与一键移除历史设备。
- 基于 Windows 原生 `GetAdaptersAddresses` 自动剔除未连接适配器及 **WSL / Hyper-V / Docker / VMware / Clash VPN / 加速器 TAP** 虚拟网卡，精准锁定真实物理局域网网卡，内置 6 项并发一键排查与端口毫秒级避让。
- **自动检查更新 + 镜像加速**：启动自动检查新版本并提示，支持直连 GitHub 官方源、3 个精选加速镜像及自定义 HTTPS 镜像前缀，下载后强制 **SHA-256 逐字节校验** 并自动热替换重启。
- **全端中英双语自动跟随**：电脑端切换语言后，托盘菜单与正在连接的电视端即时热刷新，不断流、不重启。

---

## 🆚 对比 Miracast

| 能力维度 | Windows Miracast | **HeyoSync** |
| :--- | :---: | :---: |
| **有线网口互通（有线↔有线 / 有线↔无线）** | ❌ 仅限 Wi-Fi Direct 无线直连 | ✅ **同局域网任意有线/无线拓扑全互通** |
| **原生 2K / 4K 高码率清晰度** | ⚠️ 易掉帧糊屏，抗干扰差 | ✅ **全 GPU 零回读 HEVC 4K@60fps (24 Mbps) + BT.709 VUI** |
| **音频保真度与延迟** | ⚠️ 有损压缩、延迟高 | ✅ **48kHz 16-bit 无损 LPCM 10ms + 多相 Sinc + 唇音锁相** |
| **Win11 HDR 桌面色彩校准** | ❌ 常见发灰 / 过曝 | ✅ **64KB 查表 LUT 实时防发灰校准** |
| **本地 60GB 4K Remux 推片与外挂字幕** | ❌ 只能镜像重编码，耗电卡顿 | ✅ **智能 4 级决策 + CMAF fMP4 HLS 秒跳 + Vulkan HDR/DV5 + 字幕续播** |
| **单窗口隐私投屏（防聊天弹窗穿帮）** | ❌ 仅支持整屏复制/扩展 | ✅ **单窗口隐私采集 + 一键黑屏遮罩** |
| **无接收端免装投屏** | ⚠️ 需电视支持 Miracast | ✅ **DLNA 推片 + 浏览器网页码双免装通道** |
| **电视端一键远程部署（无 U 盘）** | — | ✅ **纯 Rust 5555 & Android 11+ ADB 远程装端** |
| **全端双语自动跟随（PC → TV）** | — | ✅ **中/英实时热切换，不断流、不重启** |
| **体量与后台资源占用** | 系统内置 | ✅ **便携包 `4.15 MB` · TV APK `1.06 MB` · 托盘 `< 35 MB`** |

---

## 🏛️ 系统架构与实测基线

HeyoSync 采用清晰的 **Rust Workspace 多 Crate 分层架构**，所有核心 GPU 采集、硬件编码、流控、发现与 ADB 协议均沉淀为独立可测试模块：

```mermaid
flowchart LR
    subgraph Win["Windows 桌面端 · HeyoSync v0.3.2 (Rust + Tauri v2 + React 19)"]
        UI["灵动空间 UI (GSAP 3 + 双语 i18n)<br/>关窗销毁 WebView2 驻留托盘"]
        DISC["heyosync-discovery<br/>SSDP + mDNS + UDP 19839 信标 + UDN 去重 + 原生网卡过滤"]
        CAP["heyosync-capture & codec<br/>DXGI/WGC → D3D11 GPU VP (~3.5 µs)<br/>MFTEnum2 HEVC 4K@60 / H.264 + BT.709 VUI<br/>WASAPI 多相 Sinc → 48kHz LPCM / AAC"]
        DLNA["heyosync-dlna (影院引擎 v2)<br/>智能 4 级决策 + 4MB Range / DirectStream<br/>CMAF fMP4 HLS + Vulkan libplacebo HDR/DV5"]
        STREAM["heyosync-stream<br/>TCP 19840/19841 + 双环抗抖动流控<br/>DWM 脏帧 VFR + WS-fMP4 网页端"]
        ADB["heyosync-adb<br/>纯 Rust 5555 RSA &<br/>Android 11+ TLS/SPAKE2"]
    end

    subgraph TV["局域网大屏接收端（三通道自适应）"]
        TVAPP["HeyoSync TV v0.1.9 (Android 5.0+)<br/>HEVC/H.264 双硬解 + LPCM 唇音锁相 (±25 ms)<br/>Media3 HLS 4K 影院 · 1.06 MB · 自动跟随电脑语言"]
        DMR["任意品牌电视原生 DLNA<br/>零安装即推即播"]
        WEB["任意电视/平板/投影浏览器<br/>一次性短链 MSE 极速播放"]
    end

    UI --> DISC
    UI --> CAP
    UI --> DLNA
    UI --> ADB
    CAP --> STREAM
    STREAM -->|"TCP 19840/19841<br/>4K@60 HEVC + 10ms LPCM + 双语"| TVAPP
    STREAM -->|"WS-fMP4 (H.264 + AAC)<br/>一次性 Token"| WEB
    DLNA -->|"HTTP Range / DirectStream / fMP4 HLS<br/>4K 原画或 Vulkan HDR/DV5 转码"| TVAPP
    DLNA -->|"UPnP SOAP + DIDL"| DMR
    ADB -.->|"无 U 盘远程推送安装<br/>与开投自动唤醒"| TVAPP
```

### ⚡ 实测性能、体积与端口门禁基线

| 维度 | 规格 / 实测数值（`v0.3.2`） |
| :--- | :--- |
| **D3D11 全 GPU 零回读缩放 + BT.709 NV12**（`2560×1440 → 1080p`） | **`~3.5 µs / 帧`**（`0` PCIe 回读） |
| **硬件 HEVC 4K@60fps 带宽效率** | **`24 Mbps`** 4K@60 / `18 Mbps` 4K@30（同画质档较 H.264 省流 `30%–40%`） |
| **DWM 脏帧感知 VFR 静态节能** | 静止桌面自动收敛 **`4 fps`**（省流 **`95%+`**，一动 `0 ms` 恢复 `60 fps`） |
| **无损音频与唇音同步** | **48 kHz 16-bit 无损 LPCM `10 ms`** + 32 抽头多相 Sinc + 2 ms 交叉淡变（**`±25 ms`**） |
| **影院引擎 v2（60GB 4K Remux）** | **智能 4 级决策** · **CMAF fMP4 HLS**（0ms 首片预热 + CUDA+HEVC 零拷贝）· **Vulkan `libplacebo`** HDR/DV5 |
| **绿色便携发行包**（含桌面单文件 `6.67 MB` + 内嵌 TV APK） | **`4.15 MB`**（硬性门禁 `≤ 28 MB`） |
| **Android TV 接收端 APK**（`v0.1.9` · `armeabi-v7a` + `arm64-v8a` + R8） | **`1.06 MB`**（硬性门禁 `≤ 14 MB`，`minSdk = 21`） |
| **桌面前端静态产物**（React 19 + GSAP + 15 品牌 SVG + 11 套 ADB 教程 + 双语） | **`487.73 KB`** |
| **自动化质量门禁** | **99 / 99** 全仓单元测试 · **0** Clippy 警告 · 20 轮并发硬编压测零崩溃 |
| **核心服务端口段**（占用自动毫秒级避让） | 信标 `19839` · TV 控制/数据 `19840 / 19841` · 影片 `19850~19869` · 网页端 `19870~19889` · DLNA 实时流 `19890~19909` |

---

## 📦 立即下载

前往 **[GitHub Releases 最新版本页面](https://github.com/HeyoCode/HeyoSync/releases/latest)**，或直接点击下方链接下载免安装绿色发行包：

| 发行文件 | 体积 | 适用环境与说明 | 直接下载 |
| :--- | :---: | :--- | :---: |
| **Windows 绿色便携包（推荐）** | `4.15 MB` | Windows 10/11 (x64)，解压即用；已内嵌电视端 APK（`v0.1.9`），支持电脑端 ADB 一键装端 | [**下载 Portable ZIP**](https://github.com/HeyoCode/HeyoSync/releases/download/v0.3.2/HeyoSync-v0.3.2-win-x64-portable.zip) |
| **Android TV 独立接收端** | `1.06 MB` | Android 5.0+（`armeabi-v7a` + `arm64-v8a`），供未开启 ADB 时 U 盘手动安装 | [**下载 TV APK**](https://github.com/HeyoCode/HeyoSync/releases/download/v0.3.2/HeyoSync-TV-v0.3.2.apk) |
| **SHA-256 校验清单** | `274 B` | 用于核验下载包完整性 | [**查看 SHA256SUMS.txt**](https://github.com/HeyoCode/HeyoSync/releases/download/v0.3.2/SHA256SUMS.txt) |

---

## 🚀 快速上手

1. **启动桌面端**：运行便携包中的 `HeyoSync.exe`；若首次出现防火墙提示条，点击 **「一键放行」**（仅放行专用/域网络入站）。
2. **选择局域网电视**：顶部「灵动胶囊」会自动扫描同网段电视（自动匹配小米、海信、TCL、索尼、LG、三星、创维等 15+ 品牌图标）；若路由器屏蔽组播，可在下拉底部输入电视 IP 直接添加。
3. **按需选择投屏模式**：
   - **推影片**：将本地电影直接拖入窗口即可播放——默认「智能」模式自动判断原画直推、仅转音频（DirectStream）或秒跳 CMAF fMP4 HLS（含 Vulkan HDR/DV5 色调映射、防乱码字幕与断点续播）；
   - **投画面**：选定整屏或单个窗口，按需开启「仅电视声」防回声或「黑屏遮罩」，点击即可投出全 GPU 原生 4K@60fps HEVC 超清画面与无损 LPCM 音频；
   - **网页码**：用电视/平板浏览器打开一次性局域网短链即可免装观看；
   - **装电视端（可选推荐）**：点击顶栏右侧 **⚡ 闪电图标** 打开 **两步式品牌教程与权限引导向导**（支持一键端口预检），通过传统 `5555` 或 Android 11+ `6` 位配对码安装并拉起 `HeyoSync TV`（`v0.1.9`），解锁原生 4K@60fps HEVC、无损 LPCM 唇音同步、Media3 HLS 影院引擎 v2 与多语言自动跟随。

> 更多主流电视开启网络 ADB 教程、端口冲突排查与防失声急救说明，请查阅完整文档：[使用、端口排查与主流电视 ADB 开启指南](docs/user-guide.md)。

---

## 🛠️ 从源码构建

### 环境要求
- **Windows 10 / 11 (x64)** + Visual Studio Build Tools（MSVC C++ 工具链）
- **Rust** `stable-x86_64-pc-windows-msvc`
- **Node.js** `20+` 与 **pnpm** `10+`
- **JDK 17 / 21** + **Android SDK**（构建 `apps/tv-android` APK 所需；如需自定义 Gradle 路径可设置环境变量 `HEYOSYNC_GRADLE_BIN`）
- **可选**：将 `ffmpeg.exe` / `ffprobe.exe` 加入 `PATH`（用于大体积非标影片按需 GPU 兼容转码）

### 常用开发与发布命令

```powershell
# 1. 安装前端依赖
pnpm install

# 2. 运行全量 Rust Workspace 单元测试
cargo test --workspace

# 3. 启动桌面端开发调试模式（热更新）
pnpm dev:desktop

# 4. 一键执行完整发布流水线（构建 TV APK -> 全量单测 -> 前端构建 -> Release 编译 -> 组装绿色便携 ZIP + SHA-256 校验）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/release-windows.ps1
```

<details>
<summary><strong>📂 查看完整仓库目录结构</strong></summary>

```text
HeyoSync/
├── apps/
│   ├── desktop/                    # Tauri v2 + React 19 + GSAP 3 桌面端（《灵动空间》双语 UI）
│   │   ├── src/                    # 前端视图、组件、11 套品牌/系统 ADB 教程库、双语引擎、15 品牌 SVG 库
│   │   └── src-tauri/              # Tauri Rust 桥接、无侵入 ADB 端口预检、防火墙、6 项体检、更新与托盘
│   └── tv-android/                 # Kotlin Android TV 接收端 v0.1.9（minSdk 21, HEVC/H.264 双硬解 + 无损 LPCM 唇音锁相 + Media3 HLS + 自动跟随语言）
├── crates/
│   ├── heyosync-core/              # 领域模型、端口避让、协议定义、脱敏诊断日志
│   ├── heyosync-discovery/         # SSDP / mDNS 发现、物理网卡智能筛选、电视品牌识别
│   ├── heyosync-capture/           # DXGI/WGC 采集、D3D11 全 GPU 零回读 (gpu_vp.rs)、HDR LUT、多相 Sinc + TPDF WASAPI 防回声
│   ├── heyosync-codec/             # Media Foundation HEVC 4K60 / H.264（MFTEnum2 同卡 LUID + BT.709 VUI）与 AAC 硬编
│   ├── heyosync-dlna/              # 影院引擎 v2：智能 4 级决策、4MB HTTP Range / DirectStream、CMAF fMP4 HLS 与 Vulkan libplacebo HDR/DV5
│   ├── heyosync-stream/            # TCP 19840/19841 极速推流、双环抗抖动流控、CLIENT_STOP/media_seq、WS-fMP4 网页端
│   └── heyosync-adb/               # 纯 Rust 5555 RSA & Android 11+ TLS 1.3/SPAKE2 远程装端引擎
├── docs/
│   ├── assets/                     # README 视觉素材
│   ├── protocols/heyosync-v1.md    # HeyoSync v1 局域网传输与控制协议规范
│   └── user-guide.md               # 使用、端口排查与主流电视 ADB 开启指南
├── drivers/virtual-audio/          # 合规虚拟声卡适配说明（不捆绑闭源第三方驱动）
├── scripts/                        # TV APK 构建、品牌 SVG 生成、一键发布与红线门禁脚本
├── THIRD_PARTY_NOTICES.md          # 第三方开源组件与合规声明
└── LICENSE                         # MIT License
```

</details>

---

## 📜 开源协议与合规声明

- 本项目本体基于 **[MIT License](LICENSE)** 开源发布。
- **虚拟声卡合规红线**：HeyoSync 不包含、不捆绑、不静默下载任何闭源第三方虚拟声卡驱动；优先使用 Windows 原生免驱进程回环截获方案。
- **在线更新安全红线**：桌面端内置在线更新引擎，支持直连 GitHub 官方源、3 个精选国内加速镜像与自定义 HTTPS 镜像前缀，下载后强制执行 **SHA-256 逐字节完整性校验** 与热替换回滚保护。
- 完整的第三方组件许可、Media3 LGPL 音频扩展重编脚本与商标归属声明详见 **[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)**。
- 传输层与控制信令细节详见 **[HeyoSync v1 协议规范](docs/protocols/heyosync-v1.md)**。

---

## 👨‍💻 作者与社区

- **作者**：**Heyo**（[@HeyoCode](https://github.com/HeyoCode)）
- **GitHub 主页**：[https://github.com/HeyoCode/HeyoSync](https://github.com/HeyoCode/HeyoSync)
- **版本发布**：[GitHub Releases](https://github.com/HeyoCode/HeyoSync/releases)
- **问题反馈与建议**：[GitHub Issues](https://github.com/HeyoCode/HeyoSync/issues)

如果 HeyoSync 帮你解决了局域网有线/无线投屏的痛点，欢迎点一颗 ⭐ **Star** 支持！
