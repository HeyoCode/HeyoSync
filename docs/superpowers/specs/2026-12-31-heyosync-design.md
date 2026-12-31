# HeyoSync 设计方案文档（Windows 到电视局域网投屏系统）

- **日期**：2026-12-31
- **状态**：设计方案与 UI 方案一（灵动空间）已全部定稿，进入实施计划确认阶段
- **目标版本**：V1.0（聚焦影视播放与办公/内容演示）

---

## 1. 项目定位与背景（Intent & Why）

Windows 原生投屏（Miracast）强依赖 Wi-Fi Direct 无线直连，存在两大核心痛点：
1. **有线局域网场景完全不可用**：台式机未配无线网卡、或电脑与电视均接入有线以太网时无法发起 Miracast 投屏。
2. **复杂无线环境稳定性差**：无线直连易受干扰，出现高延迟、花屏、断连且难以控制单窗口隐私与独立音频。

**HeyoSync** 旨在打造一款**小巧、简便、稳定、功能强大、界面美观**的 Windows 到电视局域网投屏工具，彻底消除对无线网卡的依赖（支持有线-有线、有线-无线、无线-无线同局域网互通），并通过**“零安装通吃 + ADB 一键部署增强接收端”**的双轨策略，兼顾“市面电视开箱即投”与“深度低延迟、高画质、全能本地影视解码体验”。

---

## 2. 目标、非目标与反目标

### 2.1 首期目标（Goals - V1）
- **纯局域网互通**：不依赖电脑无线网卡与外网服务器，只要发送端与电视处于同一局域网即可投屏（含跨组播隔离时的手动 IP 直连兜底）。
- **三层渐进式电视兼容**：
  1. **免装·影视原画直推（DLNA）**：零安装兼容市面绝大多数智能电视，直接推送电脑本地视频文件给电视原生硬解播放，电脑近乎零占用，支持播放、暂停、进度拖动、音量调节。
  2. **免装·实时屏幕投屏**：
     - *首选网页极速接收*：电视内置浏览器打开局域网短地址（或扫码），约 `200~800ms` 延迟实现实时桌面/窗口演示与音频播放。
     - *兜底 DLNA 实时流*：无需打开电视浏览器，实时推送 MPEG-TS 直播流（受协议缓冲机制限制约 `2~5s` 延迟，界面明确提示适用场景）。
  3. **增强·HeyoSync TV 原生接收端 + 新老全协议 ADB 一键远程部署**：
     - 提供基于原生 Kotlin + Jetpack Media3（含裁剪版音频软解扩展）的 Android TV 接收端：实时投屏延迟 `50~150ms`、音画精准同步、硬解高码率、断线无感重连；本地影视直推支持常见高清封装（含 MKV/AVI）、AC3/EAC3/DTS/FLAC 等音轨兼容、多音轨与内封/外挂字幕（`.srt` / `.ass`）切换渲染。
     - 采用**轻量前台待机 + ADB 自动远程拉起**模式，平时不常驻后台耗资源；已授权过 ADB 的电视在电脑一键投屏时可自动拉起接收端，免去反复寻找遥控器。
     - Windows 主程序内置纯协议 **ADB 远程安装向导**，一步到位同时支持 **传统 5555 端口（Android 7~10 及主流国产电视）** 与 **Android 11+ / Google TV 无线调试（6 位配对码 + SPAKE2 + TLS 动态端口）**，无需 U 盘即可推送安装、版本升级与自动拉起。
- **聚焦两大核心场景**：
  - **影视场景**：本地高清视频原画直推（解决 MKV 多音轨/AC3/DTS 有画无声与外挂字幕痛点）+ 高帧率高码率实时屏幕/窗口播片、音画精准同步、按需隔离无关系统通知音。
  - **演示场景**：整屏镜像、多显示器选择、单窗口隐私投屏（只投目标应用，不泄露桌面与聊天弹窗）、一键画面暂停/黑屏遮罩（现场切资料不穿帮）。
- **轻量、按需防回声与高颜值体验**：
  - **V1 即内置“仅电视发声（防回声）”双层音频方案**：在具备物理声卡的 Win10 20H1+/Win11 机器上优先采用**零驱动 Process Loopback 上游截获 + 本地静音**；在无物理音箱台式机或少数特殊 OEM 声卡上无缝回退至**虚拟音频端点**（合规检测本机已装合法虚拟声卡或引导用户从官网自装，正式发行获 EV/WHQL 签名后可切换自有裁剪 `SysVAD` 驱动，严禁未授权捆绑第三方闭源驱动）。
  - 桌面独立发布包（含内嵌全能音频扩展 TV APK）控制在 `20~28MB` 以内（TV 端双 ABI APK 强制开启 R8 裁剪并仅含 ARMv7/ARM64，控制在 `8~14MB` 内），无需用户额外安装 .NET/Java 运行时。
  - **内存控制口径** `[工程默认决策]`：收至系统托盘后自动销毁 WebView2 窗口进程，后台常驻整应用总内存 `< 50MB`；1080p 投屏期间 Rust 核心引擎进程内存 `< 120MB`。
  - 现代简约原生感 UI（支持深浅色自适应、设备状态清晰、托盘静默常驻）。

### 2.2 非目标（Non-Goals - 留待 V2+ 演进）
- 虚拟扩展副屏（Virtual Display / IDD 虚拟显卡驱动安装与签名）——留待 V2 演进，V1 抓屏采集层预留统一扩展源接口。
- 游戏级极限超低延迟（`< 30ms`）、120Hz/HDR10 透传、键鼠与手柄反控、以及多显卡原生 HEVC SDK（NVENC/QSV/AMF 独立接入）。
- 电视端后台常驻保活服务与 Android 悬浮窗强行抢屏接管。
- 跨公网/外网中继投屏、账号体系或云端服务。
- macOS / Linux 发送端，以及非 Android 电视平台（如三星 Tizen、LG webOS、Apple TV）的原生专用接收端（此类电视统一通过免装 DLNA / 网页接收模式覆盖）。
- 在线视频站内容抓取、解析或聚合。

### 2.3 反目标（Anti-Goals - 失败红线）
- **禁止臃肿**：不引入 Electron、桌面端不塞入完整版 FFmpeg 静态大包或外置整套 Android Platform-Tools；TV 端仅裁剪引入音频软解扩展（绝不塞入重量级视频全量软解库）。
- **禁止版权与合规踩线**：严禁未经授权打包、静默抓取或代装第三方闭源虚拟声卡驱动（如 VB-Cable）；TV 端裁剪版 FFmpeg 音频扩展严禁开启 `--enable-gpl` / `--enable-nonfree`，必须以 LGPL 2.1 动态链接库（`.so`）方式集成并随附开源合规声明。
- **禁止高门槛前置操作**：主程序无需安装驱动即可直接启动使用；仅在需要虚拟声卡兜底且自有 WHQL 驱动就绪时通过一键向导配置，严禁要求用户手动敲命令（如 `pnputil`）、开启 Windows Test Signing 测试模式、手动找 U 盘拷贝 APK 或预装 .NET/Java 运行时。
- **禁止破坏稳定、系统音频与隐私**：单窗口投屏不得泄露其他应用画面；投屏正常结束或异常崩溃后，**严禁把用户电脑默认输出永久锁死在虚拟声卡导致电脑无声**（必须具备自动还原与重启自救机制）；网络轻微波动不得导致程序崩溃或画面永久卡死；不得包含广告、弹窗或无故驻留后台服务。
- **禁止静默失败**：防火墙拦截、电视未开 ADB、或免装实时流兼容性不足时，必须给出直白可执行的中文引导，而非笼统报错。

---

## 3. 约束与运行环境基线

### 3.1 目标运行环境
- **Windows 发送端**：
  - 操作系统：Windows 10 20H1（Build 19041+）及 Windows 11 x64（保障 WGC 单窗口捕获、WASAPI 进程级音频隔离及 Media Foundation 硬件 MFT 可用）。
  - 兼容降级：若遇到 Win10 1903~1909 系统，音频自动降级为全局系统声音捕获并在界面提示不支持单应用音频隔离。
  - **WebView2 运行时策略** `[工程默认决策]`：正式将 Microsoft Edge WebView2 列为操作系统前置依赖（Win11 及绝大多数常规更新的 Win10 已自带）。NSIS 安装包配置缺失时自动在线引导补装；绿色便携 ZIP 不内嵌 `100MB+` 离线内核，在缺失 WebView2 的旧版/精简版离线 Win10 机器上启动前自动弹窗提示并附官方独立安装器获取指引。
  - **实时硬件编码策略** `[工程默认决策]`：V1 实时投屏统一以 **Windows Media Foundation H.264 硬件编码** 为主线（自动调度 NVIDIA NVENC / Intel QSV / AMD AMF），覆盖 720p / 1080p@60fps / 4K@30fps 并兼容全部三条投屏通路；协议层预留 HEVC (H.265) 协商字段，仅在系统恰好已安装微软 HEVC 扩展时作为可选实验项，V1 不额外集成三家显卡原生 SDK；无可用硬编时降级至轻量软件 H.264 编码器兜底。
  - **实时音频与虚拟音频防回声合规策略（审计强化）**：
    - V1 完整支持 **“仅电视发声（电脑静音防回声）”**、**“双端同时发声”**、**“仅电脑发声（关闭电视声）”**三种音频路由模式，并支持单窗口进程级音频隔离与无音箱台式机有声投屏。
    - **双层防回声实现（免驱优先 + 虚拟声卡合规兜底）**：
      1. *免驱优先层*：利用 Windows 10 20H1+/Win11 `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`（`EXCLUDE_TARGET_PROCESS_TREE` 排除自身抓全系统声，或 `INCLUDE` 抓单窗口进程）工作在系统主音量与进程静音**上游**的特性，在有物理声卡的主机上优先免驱实现“本机静音、电视发声”（启动前自动做短暂静音回采探活校验，确认该声卡支持上游截获后即生效）。
      2. *虚拟音频驱动合规兜底层*：针对无物理播放设备的台式机或少数静音后回采归零的 OEM 声卡，底层提供统一 `VirtualAudioSink` 抽象层。鉴于 Windows 64 位内核驱动强制签名（DSE）及 VB-Cable 等第三方闭源软件禁止未经商业授权随包静默分发的许可红线：**在尚未采购 EV 代码签名证书并完成自有裁剪 `SysVAD` 驱动（`< 500KB`）的微软 WHQL/Attestation 签名前，仅自动检测并复用用户本机已安装的合法虚拟音频端点（如用户自行从官网安装的 VB-Cable / Steam Streaming Speakers 等），缺失时仅提供打开官网下载页的手动安装指引与第三方版权署名；待自有 WHQL 驱动就绪后零业务改动无缝切换为安装包内一键静默装卸**。
    - **多网卡过滤与物理局域网优选**：系统自动过滤 WSL、Hyper-V、Docker、VMware、VPN/TUN 等虚拟网卡，优先选取与目标电视同子网掩码的物理网卡 IP 作为广播与 HTTP 媒体链接地址（并允许用户在设置中手动锁定绑定网卡）。
  - **电视接收端与音频扩展合规**：
    - 免装模式：支持标准 DLNA/UPnP（`AVTransport:1` / `RenderingControl:1`）或具备现代浏览器（支持 MSE / WebSocket）的智能电视及机顶盒。
    - 增强接收端（HeyoSync TV）：Android 7.0+（API 24+）智能电视 / Android TV / Google TV / 电视盒子，强制开启 R8 混淆资源裁剪并仅保留 `armeabi-v7a` + `arm64-v8a` 双 ABI；视频依赖 `MediaCodec` 硬解，音频结合系统硬解 + **以 LGPL 2.1 动态库（`.so`）编译的裁剪版 FFmpeg 音频解码扩展**（仅含 `ac3/eac3/dca/flac/vorbis/opus/mp3/aac/pcm`，禁用 `--enable-gpl`/`--enable-nonfree`；注：若未来面向公众开展商业发行，需单独评估 Dolby AC3/EAC3 与 DTS 的区域专利授权边界）。
- **网络与 ADB 现实前提**：
  - 发送端与电视须处于局域网 IP 可达状态；当路由器启用 AP 隔离或跨子网阻断组播（SSDP/mDNS）时，通过手动输入电视 IP（及无线调试端口/配对码）完成直连并持久化记忆。
  - **ADB 远程安装前提**：
    - 传统 5555 模式：电视首次开启“ADB 调试”，首次连接在电视弹窗勾选“一律允许”并确认；
    - Android 11+ / Google TV 无线调试模式：电视开启“无线调试”，首次使用在电脑输入电视显示的 `IP:配对端口` 与 6 位配对码完成一次性证书配对；
    - 完成首次授权/配对后，后续一键升级、自动拉起均无需再操心。对于厂商彻底锁死 ADB 的封闭电视，提供局域网二维码手动下载同网托管 APK 或引导使用免装模式。

### 3.2 本机开发与构建环境实测基线
经核查当前开发主机（Windows 11 Build 26300，显卡 NVIDIA GeForce GTX 1660 SUPER）：
- **已就绪组件**：Visual Studio 18 BuildTools（MSVC C++ 工具链）、Node.js `v24.19.0`、pnpm `10.13.1`、Adoptium JDK `21.0.12`、Git、本机对照调试用 `C:\adbtool\adb.exe`、`rustup.exe`（已配置 `stable-x86_64-pc-windows-msvc`）。
- **开工前需修复/补齐的三项环境前置**：
  1. `%USERPROFILE%\.cargo\bin\rustc.exe` 当前为 `0` 字节损坏代理文件，需通过 `rustup` 重建工具链代理恢复编译能力。
  2. 系统尚未配置 `ANDROID_HOME` / `ANDROID_SDK_ROOT` 且未安装 Android SDK，需补装轻量级 **Android Command-line Tools**（`platform-tools`、`build-tools`、`platforms;android-34`）以支持命令行 Gradle 构建电视端 APK（无需安装完整 Android Studio）。
  3. 需准备 Android NDK（可随 sdkmanager 安装）或引入成熟的 Media3 音频解码预编译依赖（如 Jellyfin/Media3 FFmpeg Audio Decoder 仅含音频 codec 产物），用于组装裁剪版音频软解扩展。

---

## 4. 架构方案对比与选型决策（Approaches）

在确立方案前，直接淘汰了 **Electron**（安装包 120MB+、闲置内存 200~300MB，与“小巧”冲突）和 **Python 桌面框架**（打包体量大、难以承接低延迟实时硬编与高吞吐局域网流控）。

无论 Windows 端选择哪条路线，**电视增强接收端均采用纯原生 Android TV（Kotlin + `MediaCodec` + `SurfaceView` + Media3/音频软解扩展）**，并直接内嵌进 Windows 安装包中实现离线局域网 ADB 推送。

针对 Windows 主程序评估了三条有效路线：

| 方案 | 核心架构 | 核心优势 | 主要权衡 |
|---|---|---|---|
| **方案 A（已选定）** | **Rust 核心引擎 + Tauri 2（WebView2 现代 UI）** | 桌面自身仅 `6~10MB`（含内嵌全能音频 TV APK 总包 `20~28MB`）、免 .NET/Java 运行时；Web 前端视觉与微交互上限极高；Rust 零 GC 抖动、内存安全、异步网络栈与底层音视频控制力俱佳 | 初期用 Rust 调用 Windows COM（WGC/MF/WASAPI）接口编码复杂度略高于 C#；仓库包含 Rust、TS、Kotlin 三种语言 |
| 方案 B | C# (.NET 8/9) + WinUI 3 / WPF | 微软原生 API 契合度极高、开发快、贴近 Win11 原生样式 | 独立绿色发布包达 `70~110MB+`（含 TV APK）；若瘦身则强迫用户预装 .NET 运行时，违背“简便小巧” |
| 方案 C | C++20 核心引擎 + 轻量 WebView2 壳 | 极限体量、最低内存占用，V2 做驱动级扩展屏全栈统一 | C++ 维护 SSDP/HTTP/WS/ADB(含 SPAKE2+TLS) 协议栈与跨库构建复杂度高，迭代周期最长 |

**最终决策**：用户选定 **方案 A（Rust + Tauri 2 + Kotlin 原生 Android TV 接收端）**，并针对核心边界明确决策如下：
1. **影视原画全能优先**：放宽 APK 至 `8~14MB`（桌面总包 `20~28MB`），TV 端直推支持 AC3/EAC3/DTS 音频软解、AVI/MKV 容器、多音轨切换与内封/外挂字幕。
2. **V1 即引入虚拟音频驱动防回声**：完整支持软件一键“仅电视发声（电脑本机静音）”及无音箱台式机有声投屏，通过抽象层兼顾开发期合法已签名驱动即用与正式版自有 WHQL 裁剪驱动无缝升级，同时保留绿色便携版按需 UAC 提权安装体验。
3. **TV 端轻量前台待机 + ADB 自动远程拉起**：不常驻后台强抢屏幕，已授权 ADB 的电视投屏时电脑端自动远程拉起接收端。
4. **ADB 协议一步到位**：V1 同时内置传统 5555 端口与 Android 11+ / Google TV 无线调试（6 位配对码 + SPAKE2 + TLS 动态端口）。

---

## 5. 系统总体架构与仓库组织

### 5.1 系统架构总览

```mermaid
flowchart LR
    subgraph WIN["Windows 主程序 (Tauri 2 + Rust)"]
        UI["现代化 UI (WebView2 / TS · 托盘自动休眠销毁)"]
        CORE["会话状态机 & 配置管理 (heyosync-core)"]
        CAP["抓屏 DXGI/WGC + WASAPI/虚拟声卡路由 (heyosync-capture)"]
        ENC["MF 硬件 H.264 + AAC 编码 (heyosync-codec)"]
        DISC["SSDP + mDNS + ADB无线服务发现与去重 (heyosync-discovery)"]
        DLNA["DLNA 控制 + Range 文件服务 + 实时 TS (heyosync-dlna)"]
        STREAM["低延迟私有流 + Web fMP4 服务 (heyosync-stream)"]
        ADB["纯 Rust ADB 客户端: 5555 + TLS/SPAKE2 (heyosync-adb)"]
        APK["内嵌 HeyoSync TV APK (含裁剪音频软解)"]

        UI <--> CORE
        CORE --> CAP --> ENC
        CORE --> DISC
        ENC --> DLNA
        ENC --> STREAM
        CORE --> DLNA
        CORE --> STREAM
        CORE --> ADB
        APK --> ADB
    end

    subgraph LAN["同局域网 (有线以太网 / Wi-Fi 互通)"]
        NET["TCP / UDP / HTTP / WebSocket / TLS"]
    end

    subgraph TV["电视目标端"]
        TV_DLNA["任意智能电视 (免装 DLNA)"]
        TV_WEB["电视内置浏览器 (免装 Web 接收)"]
        TV_APP["HeyoSync TV (Kotlin + MediaCodec + Media3音频扩展)"]
    end

    DLNA --> NET --> TV_DLNA
    STREAM --> NET --> TV_WEB
    STREAM --> NET --> TV_APP
    ADB --> NET --> TV_APP
    DISC <--> NET
```

### 5.2 单仓库（Monorepo）目录规划

```text
HeyoSync/
├── apps/
│   ├── desktop/                    # Tauri 2 桌面宿主 + 现代化前端界面 (React + TS + Vite)
│   │   ├── src/                    # 前端页面、组件、状态与本地化
│   │   └── src-tauri/              # Tauri 命令桥接、托盘/WebView2销毁重建、防火墙检测、内嵌 TV APK
│   └── tv-android/                 # Android TV 原生接收端 (Kotlin + Gradle)
│       └── app/src/main/           # mDNS发现、低延迟解码渲染、Media3影视原画播放、遥控器大屏 UI
├── crates/
│   ├── heyosync-core/              # 统一设备画像、投屏会话状态机、配置、持久化状态与日志管理
│   ├── heyosync-capture/           # DXGI 桌面复制、WGC 单窗口捕获、WASAPI 采集与虚拟音频路由/自救
│   ├── heyosync-codec/             # Media Foundation 硬件 H.264/AAC 编码、码率自适应、软编兜底
│   ├── heyosync-discovery/         # SSDP、mDNS(_heyosync / _adb-tls-*)、同IP去重融合、手动IP探活
│   ├── heyosync-dlna/              # UPnP SOAP 客户端、Range HTTP 媒体服务、实时 MPEG-TS 复用
│   ├── heyosync-stream/            # 私有低延迟 TCP 媒体服务端、WebSocket-fMP4 网页接收端服务
│   └── heyosync-adb/               # 纯 Rust ADB 协议：传统5555(RSA AUTH) + Android 11+(SPAKE2+TLS) + SYNC
├── drivers/
│   └── virtual-audio/              # 虚拟音频驱动集成配置、安装/卸载脚本与自有 SysVAD 驱动预留目录
├── docs/
│   ├── superpowers/specs/          # 设计方案文档
│   ├── protocols/                  # 私有流协议与状态码规范
│   └── ui-preview/                 # 独立高保真 UI 效果图预览文件
├── Cargo.toml                      # Rust Workspace 根配置
└── package.json                    # 前端工作区与联合构建脚本
```

---

## 6. 核心子系统详细设计

### 6.1 设备发现与统一能力画像（`heyosync-discovery`）
同一台智能电视在局域网上可能同时暴露四类信号：SSDP（DLNA）、mDNS（`_heyosync._tcp.local.` 表示增强接收端正在前台运行）、传统 TCP `5555` 端口、以及 Android 11+ mDNS 无线调试服务（`_adb-tls-pairing._tcp.local.` / `_adb-tls-connect._tcp.local.`）。
- **合并去重规则**：以规范化 IPv4 地址为主键（辅以 UDN / 设备序列号校验），将多源发现结果合并为**单张电视设备卡片**，避免同一台电视重复出现。
- **能力徽章呈现**：卡片清晰展示当前设备能力——`增强接收端在线`、`可自动唤醒（已授权 ADB）`、`DLNA 免装`、`可 ADB 安装`。
- **智能无缝唤起策略**：
  - 当用户点击一台“**已安装且已授权 ADB，但当前接收端未打开**”的电视发起增强投屏或直推视频时，桌面端自动先通过 `heyosync-adb` 发送 `am start` 远程拉起电视端 HeyoSync TV，等待其 mDNS/端口上线（通常 `1~3s`）后无缝衔接开投，实现媲美常驻后台的“一键开投”体验而零后台内存消耗！
  - 若设备未安装接收端，清晰呈现“一键 ADB 安装增强接收端 / 免装 DLNA / 网页极速投屏”入口。
- **组播受限兜底**：支持手动输入电视 IP（及可选的无线调试端口），直接探测并持久保存至“常用设备”。

### 6.2 画面与音频采集、硬件编码流水线（`heyosync-capture` & `heyosync-codec`）
- **采集源抽象（统一 Trait，为 V2 虚拟扩展屏预留接口）**：
  - **整屏 / 多显示器**：基于 DirectX 11 的 `DXGI Desktop Duplication API`，仅在帧变化时产出纹理，静态演示页面 CPU/GPU 极低占用。
  - **单窗口隐私投屏**：基于 `Windows.Graphics.Capture (WGC)` 按目标 `HWND` 捕获，窗口被遮挡、系统弹出通知或其他软件弹窗时均不会泄露至电视；在 Windows 11（Build 22000+）上默认调用 `IsBorderRequired(false)` 隐藏黄色捕获边框（设置中可手动开启提示框），Win10 自动降级兼容；监听目标窗口最小化或关闭事件优雅提示/切黑屏。
- **GPU 零拷贝转换、HDR 色彩映射与硬件编码**：
  - 捕获到的 `ID3D11Texture2D` 若检测到显示器开启 Windows HDR（`FP16 scRGB` 线性空间），先经轻量 D3D11 像素着色器执行 **HDR → SDR Tone Mapping（Reinhard / ACES）** 防止电视画面惨白过曝，再经 `ID3D11VideoProcessor` 在显存内完成缩放与 `BGRA -> NV12` 转换，直接喂入 Windows Media Foundation **硬件 H.264 编码器**（自动调度 NVENC / QSV / AMF）。
  - 仅在系统无可用硬件编码器时自动降级为内置轻量软件 H.264 编码器（如 OpenH264），并在状态栏柔和提示当前为软编模式。
  - 协议能力协商预留 HEVC 字段，仅在系统恰好自带 MF HEVC 编码器时作为实验开关提供。
- **音频采集、防回声路由与系统自愈**：
  - 统一将采集到的 PCM 重采样为 `48kHz / Stereo`，经 Media Foundation AAC-LC 编码（`128~192kbps`），实现**一次编码、通吃私有低延迟流 / Web fMP4 / DLNA TS 三条链路**。
  - 提供三种清晰可控的音频输出路由模式：
    1. **仅电视发声（默认推荐·防回声）**：
       - *路径 A（免驱优先）*：在有物理声卡的 Win10 20H1+/Win11 主机上，利用 `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`（整屏排除自身进程，单窗口仅含目标窗口进程）在音频管线上游抓取原声，并同步对本地物理输出或目标会话静音；启动前做短帧回采校验以规避少数不支持上游截获的 OEM 声卡。
       - *路径 B（虚拟音频端点强兜底）*：无物理音箱台式机或路径 A 校验不通过时，自动记录并持久化用户当前默认物理播放设备 ID，仅通过稳定的 `IPolicyConfig` 将系统默认播放设备切换至可用虚拟音频端点（**明确放弃易随 Windows 版本更新崩溃的未公开按进程路由 `IAudioPolicyConfigFactory` vtable**），再结合 `WASAPI Loopback` / `Process Loopback` 采集发往电视。
    2. **双端同时发声**：不静音本地也不切换播放设备，常规 `WASAPI Loopback`（单窗口下默认启用 `Process Loopback` 隔离聊天/系统提示音）采集发送。
    3. **仅电脑发声（电视静音）**：暂停音频采集与音频帧发送，降低带宽与延迟。
  - **防“电脑失声”三级安全保障**：
    - 静音或切换虚拟声卡前将原始静音状态/物理设备 ID 持久化落盘；
    - 停止投屏、主动断开或主程序正常退出时立即还原原物理设备与音量状态；
    - 若发生强制杀进程/蓝屏断电等异常，下次启动程序自动检测“滞留在静音/虚拟声卡且无活跃投屏”并立即自动恢复；同时在系统托盘右键常设**“一键恢复电脑声音”**急救按钮。
- **场景化预设档位（面向影视与演示）**：
  - **演示清晰**（默认演示档）：`1080p @ 30fps`，码率 `6~10Mbps`，静态帧低码率保文字锐利，关键帧间隔 `1s`。
  - **影视流畅**（默认影视档）：`1080p @ 60fps`（可选 `30fps` 或高配 `4K @ 30fps`），码率 `10~18Mbps`，恒定帧间隔与音画精确对齐。
  - **流畅优先（弱网）**：`720p @ 30fps`，码率 `3~5Mbps`，弱网不断连。
- **演示辅助控制**：
  - **一键暂停画面 / 黑屏遮罩**：发送端冻结最后一帧或推送纯黑静帧+静音，电脑本地可自由切换 PPT/查找私密文件，点击恢复后无缝续播。

### 6.3 三条投屏传输通路设计

#### 通路一：本地视频原画直推（`heyosync-dlna` & HeyoSync TV Media3 引擎）
- **交互**：拖拽视频文件至主窗口或点击选择文件（支持 `MP4 / MKV / MOV / TS / AVI / WebM`；自动识别同目录外挂 `.srt / .ass / .ssa` 字幕，也支持手动挂载字幕文件）。
- **HTTP Range 媒体服务**：内置高性能异步 HTTP 1.1 服务器，支持 `Accept-Ranges: bytes` 断点拖动与并发连接；每次投送生成一次性会话随机 Token 路径（如 `/media/<token>/video.mkv` 与 `/media/<token>/sub.srt`），停止投屏立即失效。
- **增强模式播放（推送至 HeyoSync TV，首选影视体验）**：
  - TV 端基于 **Jetpack Media3 (ExoPlayer) + 裁剪版 FFmpeg 音频软解扩展（仅含 AC3 / EAC3 / DTS / FLAC / Vorbis / Opus / PCM 等音频解码，视频坚持 `MediaCodec` 硬件解码）** 直接拉取局域网 HTTP 原画流。
  - 彻底攻克国产电视播 MKV 高清电影常见的 **AC3/EAC3/DTS 有画无声** 问题，同时支持：
    - **MKV 内封多音轨切换**（例如原声 / 国配一键切换）；
    - **MKV 内封字幕 + 外挂 `.srt` / `.ass`（常规文本与基础样式）渲染与切换**；
    - **无损快进快退、倍速播放（`0.5x~2.0x`）、桌面与遥控器双向同步进度与音量**。
- **免装模式播放（推送至任意 DLNA 电视）**：
  - 实现标准 UPnP `AVTransport` 与 `RenderingControl`（含 DIDL-Lite 与 `CaptionInfoEx` 扩展头兼容常见电视）。
  - 受电视自带固件解码能力限制，若用户推给免装 DLNA 电视的影片含电视不支持的音轨（如 DTS）或无法加载外挂字幕，界面友好提示：可一键通过 ADB 安装 HeyoSync TV 获得原画全音轨/字幕支持，或一键改用“电脑播放 + 实时投屏”。

#### 通路二：免装实时投屏（`heyosync-stream` Web 接收 + `heyosync-dlna` 实时 TS）
- **Web 极速接收端（免装演示首选，延迟 `200~800ms`）**：
  - Windows 端内置单页轻量接收网页（压缩后 `< 30KB`）并生成基于物理局域网网卡 IP 的短地址与二维码。
  - **Autoplay 声音解锁与浏览器兼容**：页面打开后首屏呈现醒目的遥控器友好按钮（“按确认键全屏开始播放”），以用户手势触发全屏并解除浏览器静音/自动播放策略限制；封装强制输出高兼容 `avc1.42E01F` + `mp4a.40.2` 标准 ISO BMFF fMP4，经 WebSocket 推入 `MediaSource (MSE)` 并内置超 `500ms` 自动跳至最新关键帧追帧；检测到老旧浏览器不支持 MSE 时直接提示改用 DLNA 或安装 HeyoSync TV。
- **DLNA 实时画面流（零交互尽力兼容兜底，延迟 `2~5s`）**：
  - 将实时 H.264 + AAC 复用为标准 MPEG-TS（固定 `188` 字节包，每 `1s` 携带 PAT/PMT 与 IDR 关键帧加速起播），按电视固件差异提供 `transferMode.dlna.org: Streaming`、`DLNA.ORG_FLAGS` 字节流标志与兼容伪定长开关。UI 明确标注其为“受电视固件差异与缓冲影响的尽力兼容兜底（延迟约 2~5 秒）”。

#### 通路三：HeyoSync TV 实时低延迟协议（延迟 `50~150ms`）
- **发现与运行模型**：前台启动即开启监听并通过 mDNS（`_heyosync._tcp.local.`）+ UDP 广播声明在线；退出即彻底释放内存，无常驻后台与悬浮窗抢屏；支持设置中开启“开机自动进入待机页”以及配合电脑端 ADB 自动远程拉起。
- **控制信令通道（TCP + 长度前缀 JSON 帧）**：
  - `HELLO / HELLO_ACK`：协议版本、分辨率、硬解能力（H.264/HEVC）、音频扩展支持与配对校验；
  - `STREAM_START / STREAM_STOP / STREAM_PAUSE`：切换实时屏幕流、黑屏遮罩、或 Media3 本地视频原画直推 URL（含音轨/字幕控制指令）；
  - `CLOCK_PING / CLOCK_PONG`：每 `2s` 测算 RTT 与时钟偏移；
  - `TELEMETRY`：电视端上报解码帧率、丢帧数、缓冲深度与当前音轨/字幕轨道列表。
- **媒体数据通道（TCP 低延迟直连）**：
  - 使用 `TCP_NODELAY` + 紧凑二进制定长头（`magic + type + flags + pts_us + payload_len`）承载 H.264 Annex-B 与 AAC 帧。
  - **拥塞感知与防卡死**：发送端有界队列上限 `300ms`；一旦队列积压即刻丢弃待发非关键 P 帧、触发编码器即时 IDR 并阶梯下调码率（`-25%`），网络平稳 10 秒后平滑回升，做到零花屏且不累积秒级延迟。
- **接收端硬解与音画同步**：
  - 实时投屏态采用异步 `MediaCodec` 直连 `SurfaceView`（零额外渲染拷贝）+ `AudioTrack` 主时钟基准微调（偏差超 `60ms` 平滑追帧/等待），确保影视播放口型精准同步。

### 6.4 纯 Rust 新老全协议 ADB 远程部署引擎（`heyosync-adb`）
不依赖任何外部 `adb.exe` 或 DLL，以纯 Rust 实现覆盖两代 Android 电视的完整无线 ADB 客户端：

1. **传统 ADB-TCP 模式（Android 7~10 及绝大多数国产电视，固定 `5555` 端口）**：
   - 实现 `CNXN`、`AUTH`（SHA-1 Token 的 RSA-2048 签名及首次公钥提交）、`OPEN / WRTE / OKAY / CLSE` 与 `sync:` 文件传输协议。
   - 在 `%LOCALAPPDATA%\HeyoSync\adb\` 生成并持久化专属 RSA-2048 密钥对；电视端首次点“一律允许”后，后续重连、拉起与升级均静默直通。
2. **Android 11+ / Google TV 无线调试模式（BoringSSL 兼容 SPAKE2 + `A_STLS` + TLS Exporter）**：
   - **自动发现与手动录入**：通过 `heyosync-discovery` 监听 mDNS `_adb-tls-pairing._tcp.local.`（配对服务）与 `_adb-tls-connect._tcp.local.`（连接服务），并支持用户对照电视“使用配对码配对设备”界面输入 `IP:端口` 与 `6位配对码`。
   - **协议栈复用与互操作保证（审计强化）**：严禁拿通用 `spake2` crate 盲写；明确评估复用或对齐经 Android 11+ 真机验证的纯 Rust ADB 协议实现（如 `libadb` 的 `pairing` + `tls` 能力或 `DroidMux` 握手细节），严格实现 **TLS 1.3 + `A_STLS` 升级 + RFC 8446 Exporter (`EXPORTER-adb-tls-pairing`) + BoringSSL 参数 SPAKE2 + AES-128-GCM PeerInfo 交换**，并以本机 `C:\adbtool\adb.exe` 真机对测作为 Phase 3 强制门禁。
   - **动态端口自动连接（Connect）**：配对一次持久化客户端 X.509 证书与私钥后，后续通过 mDNS 解析 `_adb-tls-connect._tcp` 动态端口走 TLS 1.3 双向认证直连，与传统模式复用同一套上层推包安装指令流。
3. **统一部署与升级状态机（含完整性与清理保障）**：
   - `定位电视（自动发现或输入IP）` → `判断协议分支（5555 直连 或 Android 11+ 配对码引导）` → `若端口均未开则展开分品牌图文开启指南（小米/海信/TCL/创维/索尼/Google TV）` → `检测已装版本（dumpsys package com.heyosync.tv）` → `通过 sync:SEND 流式推送内嵌 APK 至 /data/local/tmp/heyosync-tv.apk（实时进度百分比）` → `推送后校验文件 SHA-256 防中途截断` → `pm install -r 安装（无论成败在 finally 路径强制 rm -f 清理临时 APK）` → `am start 拉起 HeyoSync TV 并等待 mDNS 上线验收`。
4. **受限固件容错**：精准识别需遥控器二次确认或禁止静默安装的返回码并给予中文指引；针对彻底封锁 ADB 的电视，一键展示局域网二维码供电视浏览器/U 盘直接从本机下载同网托管 APK。

### 6.5 UI/UX 交互与视觉规格

#### Windows 主程序（方案一定稿：灵动空间 · 极简悬浮连接台）
- **定稿视觉原型**：[v1-spatial.html](file:///f:/source/HeyoSync/docs/ui-preview/v1-spatial.html)（经对比三版现代方案后用户选定）。
- **设计哲学**：大幅削减静态解释性文字，用**视觉隐喻 + GSAP 3 物理微动效 + 悬浮 Tooltip 轻提示 + 3 步聚光灯交互式引导（Coachmark Tour）**取代传统工具的繁琐表单。
- **WebView2 生命周期与内存架构** `[工程默认决策]`：
  - 所有会话状态、设备发现缓存、投屏流水线和进度遥测全部驻留于 Rust 后端（`heyosync-core`）；前端仅为无状态/可瞬时水合的展示与控制层。
  - 关闭或最小化主窗口至系统托盘时，**销毁 WebView2 窗口进程**以彻底释放 Chromium 渲染/GPU 内存（整应用常驻 `< 50MB`）；点击托盘图标时约 `150ms` 内重建窗口并瞬时拉取后端 `AppStateSnapshot` 恢复界面。
  - 投屏期间的实时画面预览默认采用 `3fps` 轻量抽帧且支持折叠。
- **窗体与空间布局**（紧凑小巧 `800×448` 黄金比例窗体，取消沉重传统侧边栏，浅/深色自适应，严格遵守 `prefers-reduced-motion`）：
  - **顶栏**：左为 HeyoSync 标志；居中为**灵动电视选择胶囊（Dynamic TV Pill）**（展示原厂品牌矢量 Logo + 电视简名 + 呼吸脉冲信号灯 + 实时延迟，点击经 GSAP 弹性下拉展开局域网电视列表并支持一键刷新与手动添加 IP）；右为 3 枚极简工具圆钮（ADB 闪电装端 / `?` 3 步聚光灯引导 / 深浅色主题，全部配备悬停轻提示）。
  - **顶部流动信号光束**：投屏或直推激活时沿顶栏底缘流光脉动，直观传递局域网传输状态。
  - **中央大舞台（4 态平滑过渡）**：
    1. *首页待机态*：三枚零废话大视觉模式磁贴——**投画面**（整屏·单窗口）、**推影片**（4K 原画·字幕）、**网页码**（免装·跨系统），悬停具备物理轻浮微动效；
    2. *选源态*：3 列直观画面微缩卡（自动隔离隐私、Win11 隐黄框、HDR 自动校准）+ 底部极简胶囊切换音频三态（`仅电视声 / 双端发声 / 静音`）与画质档位 + 唯一实心 **`开始投屏`** 按钮；
    3. *实时投屏态*：大画幅轻量实时预览舞台 + GSAP 下滑**黑屏遮罩幕布** + 底部悬浮控制坞（Floating Dock：仅 `黑屏遮罩 / 声音三态 / 切画面 / 停止` 四键，详细遥测与解释藏于悬停轻提示）；
    4. *本地影视直推 / 网页免装态*：磁吸视频拖拽区（支持播放进度条、MKV 多音轨与 `.ass/.srt` 字幕胶囊直切）或大号局域网二维码与短地址一键复制。
  - **原厂矢量电视品牌 Logo 静态精简库（`< 15 KB`、完全离线）**：按需从 **Simple Icons** + **Custom Brand Icons (`cbi`)** + **Wikimedia Commons 官方商标 SVG** 经 SVGO 精简归一化入库，覆盖 18~20 个主流国内外电视/盒子品牌（小米、索尼、海信、LG、TCL、三星、创维、华为、荣耀、飞利浦、松下、东芝、夏普、康佳、长虹、极米、当贝、NVIDIA/Google TV/Apple TV），由后端解析 SSDP `<manufacturer>` 或 ADB `ro.product.brand` 自动映射，未匹配回退至通用电视图标。
  - **ADB 极简弹层与 3 步聚光灯引导**：点击顶栏闪电按钮弹出双模式（传统 `5555` / Android 11+ `6 位配对码`）一键推送安装弹卡与实时进度条；点击 `?` 随时启动 3 步聚光灯交互引导，随时可跳过且记住完成状态。

#### HeyoSync TV 接收端（极简 10 英尺大屏交互）
- **视觉基调**：深色防刺眼大屏背景、大字号高对比度排版、全程支持遥控器方向键/确认/返回焦点操作。
- **待机界面**：居中展示电视名称、局域网 IP、就绪呼吸灯与极简连接引导；右上角精简设置入口（开机自动进入待机页、画面等比/铺满切换、硬件解码/音频扩展状态、版本号）。
- **投屏界面**：全屏无干扰显示；按遥控器菜单/确认键唤出 4 秒自动隐退的半透明底部 HUD（实时模式展示分辨率/帧率/延迟与断开；影视直推模式支持遥控器直接快进快退、切换多音轨、切换字幕、倍速与调音量）。

---

## 7. 安全、隐私、防火墙与稳定性机制

1. **纯局域网安全边界与接口加固（审计强化）**：
   - 所有 HTTP 媒体文件、Web 接收端与流媒体监听均仅绑定经物理网卡优选器选定的局域网私网接口，不申请任何公网端口映射（UPnP IGD）。
   - **HTTP 媒体服务白名单防穿越**：严格维护内存表 `RandomToken -> 规范化单文件路径` 映射，禁止任何目录拼接与 `..` 穿越，仅开放 `GET / HEAD` 方法；严禁响应通配 `Access-Control-Allow-Origin: *`，所有非只读控制与 WebSocket 接口强制校验 `Host`/`Origin` 与会话 Token，防 CSWSH 与 DNS Rebinding；停投立即吊销 Token 并释放文件句柄。
   - **ADB 密钥 ACL 保护**：`%LOCALAPPDATA%\HeyoSync\adb\` 中的 RSA 私钥与 TLS 证书配置当前 Windows 用户独占 NTFS ACL 权限，不上传、不共享。
   - **共享局域网防未授权投屏抢占**：HeyoSync TV 默认采用**“首次新电脑连接需 4 位 PIN / 遥控器点击允许 → 加入信任设备白名单，之后永久一键秒连”**的安全策略，防止办公/宿舍同网段陌生设备恶意投屏（私有家庭网络可在 TV 设置中一键关闭确认）。
2. **Windows 防火墙自动检测与一键放行引导**：
   - 启动及投屏前自动检查 Windows Defender 防火墙在当前网络配置文件下对 HeyoSync 的入站放行状态；如被拦截则在顶部醒目提示并提供“一键申请管理员权限放行局域网入站规则”按钮。
3. **稳定性、系统音频保护与诊断机制**：
   - 采集、编码、发送严格异步解耦，采用有界队列背压丢帧，彻底杜绝内存泄漏。
   - **虚拟声卡状态自愈与干净卸载**：任何正常/异常退出路径均保障还原用户原有默认物理播放设备，安装包卸载时同步干净移除 HeyoSync 虚拟音频驱动，不在系统“声音设置”残留无效设备。
   - 心跳超时触发 `15s` 窗口内指数退避自动重连；目标窗口关闭或显卡驱动重置（`DXGI_ERROR_DEVICE_REMOVED`）时安全重建或友好停投。
   - 滚动本地诊断日志（单文件 `2MB`，保留最近 5 份），支持设置页“一键导出脱敏诊断包”。

---

## 8. 留待实现阶段确定的技术细节（What's Left to the Builder）

以下工程细节不改变产品范围与用户体验，留待编码实施阶段结合实测择优落地：
- 前端样式方案选型（轻量 Tailwind CSS 或原生 CSS 变量令牌体系），约束为前端静态构建产物 `< 500KB` 且严格还原经用户批准的视觉效果图。
- Rust 生态具体 crate 版本锁定（如 `windows`、`tokio`、`mdns-sd`、`rsa`、`rustls`、`spake2`、`rcgen`、`tauri` 2.x 插件集）。
- Android TV 端 `Media3` 裁剪音频扩展的具体引入方式（直接基于官方 Media3 FFmpeg Extension 源码仅编入音频 decoder，或采用经核验的精简音频模块，确保双 ABI APK `≤ 14MB`）及 `MediaCodec` / `AudioTrack` 追帧阈值微调。
- NSIS 安装器（含 WebView2 缺失在线引导）与绿色免安装 ZIP 包的自动化联合打包脚本编排。

---

## 9. 分阶段开发与落地方案（Implementation Roadmap）

本项目按**“先验环境与核心体验、渐进交付可用里程碑”**原则拆分为 5 个阶段（总计约 **21~27 个工作日**）：

### Phase 0：环境修复与工程基线（预计 1 天）
- **环境修复**：修复本机 0 字节 `rustc.exe` 代理并验证 MSVC 编译；安装轻量 Android Command-line Tools（配置 `ANDROID_HOME`，安装 `platform-tools`、`build-tools`、`platforms;android-34` 及必要 NDK/音频扩展构建环境）。
- **仓库搭建**：初始化 Git 仓库与 Rust Cargo Workspace + Tauri 2 + Android Gradle Monorepo 骨架；实现桌面端最小窗体及“关闭至托盘销毁 WebView2 + 唤醒重建”框架验证；打通 Android TV 最小 APK 构建。
- **验收标准**：桌面端 EXE 与 TV 端 APK 均可一条命令干净构建，托盘销毁 WebView2 后整应用内存实测 `< 30MB`。

### Phase 1：UI 视觉效果图确认 + 设备发现与免装影视直推（MVP-1，预计 3~4 天）
- **视觉先行**：在 `docs/ui-preview/` 产出桌面端高保真交互效果图（覆盖深浅色、设备融合卡片、投屏控制、ADB 传统/无线配对双模式向导），交付用户审阅确认后再开发正式前端页面。
- **核心能力**：实现 `heyosync-discovery`（SSDP + mDNS 基础框架 + 手动 IP）与 `heyosync-dlna`（Range HTTP 文件服务器 + UPnP AVTransport/RenderingControl 播放控制）；落地 Windows 防火墙状态检测与一键放行。
- **验收标准**：电视零安装任何 App 时，从 Windows 拖拽本地 MP4/MKV 视频即可在电视流畅原画播放，暂停/拖动/音量控制正常，停投后文件链接立即失效。

### Phase 2：硬件抓屏编码 + 虚拟音频防回声 + 单窗口演示 + 免装实时投屏（MVP-2，预计 6~9 天）
- **核心能力**：
  - 实现 `heyosync-capture`（DXGI 整屏/多屏、WGC 单窗口捕获、WASAPI 全局与单进程音频隔离、以及 `VirtualAudioSink` 虚拟音频路由管理器：自动切换虚拟端点、持久化备份原设备、退出自动还原、异常重启自愈与托盘一键恢复）。
  - 实现虚拟音频驱动检测与一键安装引导（开发与未获自有 WHQL 签名证书阶段无缝兼容合法已签名免费虚拟声卡端点，同时完成驱动抽象封装以支持正式版无缝替换自有签名裁剪 SysVAD）。
  - 实现 `heyosync-codec`（Media Foundation 硬件 H.264 + AAC 编码、演示/影视/弱网三档预设、轻量软编兜底）。
  - 实现 `heyosync-stream` 的 WebSocket-fMP4 网页极速接收端（短链接 + 二维码 + 自动追帧）以及 `heyosync-dlna` 实时 MPEG-TS 兜底流；实现“一键暂停画面/黑屏遮罩”。
- **验收标准**：
  - 电视浏览器打开短地址即可观看实时画面与声音，端到端延迟稳定在 `200~800ms`；
  - 启用“仅电视发声”模式时电脑物理音箱完全无声、电视清晰发声无回声；停止投屏或强制终止进程后重启，电脑原有物理扬声器/耳机自动恢复正常发声；
  - 单窗口投屏时弹出其他窗口不穿帮，开启“仅投此应用声音”时微信/系统提示音不传入电视；
  - 连续 1080p 投屏 30 分钟 Rust 核心引擎内存稳定 `< 120MB`、无泄漏与画面冻结。

### Phase 3：HeyoSync TV 原生接收端（含全能音频直推）+ 新老全协议 ADB 一键部署（MVP-3，预计 8~10 天）
- **Android TV 端**：
  - 开发原生 Kotlin 接收端（前台待机与可选开机自启、mDNS/UDP 服务广播、遥控器大屏 UI 与 4 秒自动隐退 HUD）；
  - 实现低延迟实时接收通路（TCP + `MediaCodec` + `SurfaceView` + `AudioTrack` 主时钟音画同步）；
  - 集成 Jetpack Media3 + 裁剪版音频软解扩展（AC3/EAC3/DTS/FLAC），打通 MKV/AVI 本地原画直推、多音轨切换、内封与外挂 `.srt/.ass` 字幕渲染及桌面/遥控器双向播放控制。
- **纯 Rust ADB 全协议模块（`heyosync-adb`）**：
  - 落地传统 `5555` 端口（RSA-2048 持久化密钥 `AUTH`）与 Android 11+ / Google TV 无线调试（mDNS 发现 + 6 位配对码 SPAKE2 + TLS 1.3 双向证书认证与动态端口连接）；
  - 完成带进度条的 SYNC APK 推送、`pm install` 安装与升级检测、`am start` 自动远程拉起无缝衔接投屏、品牌开启指引与二维码兜底下载。
- **内嵌构建集成**：将构建好的 `heyosync-tv.apk` 自动嵌入桌面端资源目录，实现纯内网离线部署。
- **验收标准**：
  - 分别在传统 5555 端口与 Android 11+ 无线调试配对码两种模式下验证“零 U 盘一键推送安装 → 自动拉起 → 自动切入增强投屏”；
  - 增强通道实时投屏延迟控制在 `50~150ms` 内，影视口型同步无明显漂移；
  - 本地推送含 AC3/DTS 音轨与外挂 `.srt/.ass` 字幕的高清 MKV 视频至 HeyoSync TV，画面流畅硬解、声音正常、音轨与字幕可实时切换；
  - 已授权 ADB 且接收端未开启时，电脑一键发起投屏可自动远程拉起电视端完成接管。

### Phase 4：稳定性打磨、兼容验收与正式打包发布（V1.0，预计 3~4 天）
- **强韧性补强**：完善拥塞丢帧降码率与 15 秒自动重连机制、显卡驱动异常恢复、系统托盘快捷控制菜单（含“一键恢复电脑声音”急救项）、脱敏诊断日志一键导出、缺失 WebView2 启动前引导提示、NSIS 安装/卸载时对虚拟音频驱动的按需集成与干净清理。
- **红线验收与自动化门禁**：
  - **体积门禁（构建脚本硬断言）**：TV 端强制开启 R8 混淆资源裁剪与 `abiFilters("armeabi-v7a", "arm64-v8a")`，双 ABI APK `≤ 14MB`；Windows 独立发布包（含内嵌 TV APK）`≤ 28MB`，超限构建直接失败。
  - **资源校验**：托盘休眠态整应用内存 `< 50MB`；1080p 投屏中 Rust 核心引擎进程内存 `< 120MB`，开启硬编时 CPU 占用 `< 10%`（主流桌面平台）。
  - **兼容与安全矩阵测试**：覆盖纯有线局域网、电脑有线+电视 Wi-Fi、多虚拟网卡并存主机；验证 4K MKV 多音轨/字幕直推、HDR 桌面投屏不发灰、网页影视全屏 Autoplay 声音解锁、“仅电视发声”无回声（含免驱与虚拟声卡兜底）及强杀进程重启自愈、PPT 单窗口无黄框隐私演示、陌生设备 PIN 拦截及拔网线 15 秒内恢复。
- **交付产物**：Windows 绿色便携 ZIP 包 + NSIS 轻量安装器（含缺失 WebView2 在线引导与虚拟音频驱动可选一键装卸）+ 独立可分发 `heyosync-tv.apk` + 中文使用与电视 ADB 开启排障指南。
