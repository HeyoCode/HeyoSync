# HeyoSync V1.0 详细实施执行计划（方案一 · 灵动空间定稿版）

- **关联设计方案**：[2026-12-31-heyosync-design.md](file:///f:/source/HeyoSync/docs/superpowers/specs/2026-12-31-heyosync-design.md)
- **定稿 UI 基准**：[v1-spatial.html](file:///f:/source/HeyoSync/docs/ui-preview/v1-spatial.html)（紧凑 `800×448` 灵动悬浮小窗 · 零长句极简交互 · GSAP 3 动效 · Hover 轻提示 · 3 步聚光灯引导 · 原厂品牌矢量标）
- **核心技术栈**：Rust Core Workspace + Tauri 2 (React 19 + TypeScript + Vite + GSAP 3) + 原生 Android TV (Kotlin + Jetpack Media3 + LGPL 动态库裁剪版 FFmpeg 音频扩展)
- **预计总工期**：**21~26 个工作日**（5 阶段 · 22 个原子级可执行任务）

---

## 一、硬性验收红线与合规门禁

| 维度 | 验收标准 | 自动化/实机校验方式 |
|---|---|---|
| **TV 双 ABI APK 体积** | `≤ 14 MB`（强制 R8 混淆资源裁剪 + 仅 `armeabi-v7a` / `arm64-v8a`） | `scripts/build-embed-apk.ps1` 硬字节断言 |
| **Windows 独立发布包** | `≤ 28 MB`（含内嵌 `heyosync-tv.apk`、不含 WebView2 离线大包） | `scripts/release-windows.ps1` 硬字节断言 |
| **前端静态资源 + 品牌库** | 前端产物 `< 500 KB`，18+ 电视品牌 SVG 离线精简集 `< 15 KB` | Vite build 产物清单检查 |
| **桌面托盘休眠内存** | 关闭/收起窗口自动销毁 WebView2，常驻总内存 `< 50 MB` | PowerShell `Get-Process` 进程树核验 |
| **1080p 投屏引擎内存** | 连续投屏 30 分钟 Rust 核心进程 `< 120 MB`，无泄漏增长 | 30 分钟定时 RSS 采样脚本 |
| **实时端到端延迟** | HeyoSync TV `50~150 ms`；网页免装端 `200~800 ms` | 毫秒秒表同屏拍照 + 时钟 Ping RTT |
| **许可与驱动合规** | FFmpeg 禁 GPL/nonfree 且仅动态 `.so`；严禁未授权捆绑第三方闭源虚拟声卡 | 构建产物检查 + `THIRD_PARTY_NOTICES.md` |
| **安全与系统音频保护** | HTTP 单文件 Token 白名单防穿越；TV 首次 4 位 PIN 信任白名单；强杀进程重启自动恢复电脑扬声器 | 单元测试 + `taskkill /F` 恢复实测 |

---

## 二、先定契约：核心数据结构、IPC 接口与私有协议

在写任何业务模块前，先把跨边界契约锁定在 `crates/heyosync-core` 与 `docs/protocols/heyosync-v1.md`，避免前后端及 TV 端联调返工。

### 2.1 Rust 核心领域模型（`crates/heyosync-core/src/model.rs`）

```rust
pub enum BrandSlug {
    Xiaomi, Sony, Hisense, Lg, Tcl, Samsung, Skyworth,
    Huawei, Honor, Philips, Panasonic, Toshiba, Sharp,
    Konka, Changhong, Xgimi, Dangbei, GoogleTv, AppleTv, Generic,
}

pub struct TvDevice {
    pub id: String,                  // 规范化 IPv4 或 UDN 派生稳定 ID
    pub name: String,                // 友好展示名
    pub ip: std::net::Ipv4Addr,
    pub brand: BrandSlug,            // 由 SSDP <manufacturer> / ADB ro.product.brand 归一化
    pub link_hint: String,           // 如 "有线" / "局域网"
    pub has_tv_app: bool,            // 已确认安装 HeyoSync TV
    pub app_online: bool,            // mDNS _heyosync._tcp 当前在线
    pub app_version: Option<String>,
    pub adb_legacy_port: Option<u16>,// 如 Some(5555)
    pub adb_tls_pair: Option<u16>,   // Android 11+ _adb-tls-pairing 动态端口
    pub adb_tls_conn: Option<u16>,   // Android 11+ _adb-tls-connect 动态端口
    pub adb_authorized: bool,        // 本地已有配对证书或曾通过 5555 信任
    pub dlna_av_transport: Option<String>,
    pub dlna_rendering_ctrl: Option<String>,
    pub pinned: bool,
}

pub enum AudioRouteMode { TvOnly, Both, PcOnly }
pub enum QualityPreset { Presentation, Cinema, LowBandwidth }
pub enum CastMode { Idle, ScreenLive, MediaDirect, WebReceiver }
```

### 2.2 Tauri 2 前后端 IPC 契约（`apps/desktop/src-tauri/src/commands.rs`）

| 命令 / 事件 | 类型 | 参数与返回值 | 用途 |
|---|---|---|---|
| `get_state_snapshot` | Command | `() -> AppStateSnapshot` | **关键**：托盘重建 WebView2 后 `150ms` 内瞬时水合全部状态 |
| `scan_devices` | Command | `() -> Vec<TvDevice>` | 触发 SSDP + mDNS + 5555 刷新扫描 |
| `add_manual_ip` | Command | `(ip: String) -> TvDevice` | 组播受限兜底：手动探活并持久化记忆 |
| `list_capture_sources` | Command | `() -> Vec<CaptureSourceDto>` | 返回显示器与可见窗口列表（含轻量 base64 缩略图） |
| `start_screen_cast` | Command | `(req: StartScreenReq) -> ()` | 启动抓屏/音频防回声/编码推流（若已授权 ADB 且未开则先自动 `am start`） |
| `set_privacy_mask` | Command | `(masked: bool) -> ()` | 一键暂停画面/黑屏遮罩（驱动幕布动效） |
| `set_audio_route` | Command | `(mode: AudioRouteMode, isolate_app: bool) -> AudioStatus` | 实时切换声音三态与单窗口音频隔离 |
| `recover_system_audio` | Command | `() -> ()` | 一键急救：强制恢复原默认物理扬声器与音量 |
| `push_local_media` | Command | `(tv_id: String, path: String, sub_path: Option<String>) -> MediaSession` | 分配一次性随机 Token 路径，推送原画至 TV Media3 或 DLNA |
| `control_media` | Command | `(cmd: MediaControlCmd) -> ()` | 播放/暂停/Seek/音量/切音轨/切字幕/倍速 |
| `start_web_receiver` | Command | `(source_id: String) -> WebSessionInfo` | 开启 WebSocket-fMP4 网页接收端，返回物理网卡短链与一次性 Token |
| `stop_session` | Command | `() -> ()` | 停止任何投屏、销毁全部临时 Token、还原系统音频 |
| `adb_deploy_tv_app` | Command | `(req: AdbDeployReq) -> ()` | 异步启动 5555 或 Android 11+ 6 位配对码一键推送安装与拉起 |
| `check_and_fix_firewall` | Command | `(apply: bool) -> FirewallStatus` | 检测专用/公用网络入站规则，按需一次 UAC 精准放行 |
| `export_diag_bundle` | Command | `() -> String` | 导出脱敏诊断 ZIP 并返回文件路径 |
| `heyosync://state-patch` | Event | `StatePatch` | Rust 推送设备变化、连接态变化、延迟/码率遥测（1Hz） |
| `heyosync://preview-frame` | Event | `PreviewFrame` | 投屏中 `3 fps` 轻量 JPEG 缩略图帧（预览折叠时自动停发） |
| `heyosync://adb-progress` | Event | `AdbProgressEvent` | 实时推送 ADB 5 步状态机与 SYNC 字节百分比 |

### 2.3 HeyoSync 私有低延迟协议（`docs/protocols/heyosync-v1.md`）
- **控制信道（TCP `19840`，4 字节大端长度 + UTF-8 JSON）**：
  - 握手：`HELLO`（客户端 ID、电脑名、协议版本、支持编解码）→ 未信任电脑触发 `PIN_REQUIRED`（TV 端展示 4 位随机码 + 遥控器确认），信任后写入白名单返回 `HELLO_ACK`（TV 分辨率、硬解能力、音频软解扩展能力）。
  - 会话：`STREAM_START` / `STREAM_PAUSE(black_mask)` / `STREAM_STOP` / `MEDIA_PUSH(url, sub_url, title)` / `MEDIA_CMD(play|pause|seek|volume|track|subtitle|speed)`。
  - 时钟与遥测：`CLOCK_PING(t0)` ↔ `CLOCK_PONG(t0, tv_ts)`（2s 间隔）、`TELEMETRY(fps, drop, buffer_ms, tracks)`（1s 间隔）。
- **媒体信道（TCP `19841`，`TCP_NODELAY = true`）**：
  - 20 字节定长二进制帧头：`magic[4]="HYSC"` + `stream_type[1]`（`1=H264_AnnexB, 2=AAC_ADTS, 3=HEVC_Reserved`）+ `flags[1]`（`bit0=KEYFRAME, bit1=CONFIG_SPS_PPS`）+ `reserved[2]` + `pts_us[8]`（大端微秒）+ `payload_len[4]`（大端字节数）。

---

## 三、阶段依赖与并行路线图

```mermaid
flowchart LR
    P0["Phase 0\n环境修复与 Monorepo 基线\n(1 天)"]
    P1A["Phase 1A\nDiscovery + DLNA + 防火墙\n(2 天)"]
    P1B["Phase 1B\n方案一前端壳 + 品牌矢量库\n(2 天)"]
    P2A["Phase 2A\nDXGI/WGC + 防回声音频 + MF硬编\n(4 天)"]
    P2B["Phase 2B\nWeb-fMP4 + DLNA-TS + 实时UI\n(3 天)"]
    P3A["Phase 3A\nAndroid TV 端 (MediaCodec + Media3)\n(5 天)"]
    P3B["Phase 3B\n纯 Rust ADB (5555 + TLS/SPAKE2)\n(4 天)"]
    P3C["Phase 3C\n自动拉起闭环 + APK 内嵌打包\n(1.5 天)"]
    P4["Phase 4\n流控重连 + 合规门禁 + 实机发布\n(3.5 天)"]

    P0 --> P1A
    P0 --> P1B
    P1A --> P2A
    P1B --> P2B
    P2A --> P2B
    P2B --> P3A
    P2B --> P3B
    P3A --> P3C
    P3B --> P3C
    P3C --> P4
```

---

## 四、分阶段逐项施工清单（22 个可执行任务）

### Phase 0：本机环境修复与 Monorepo 工程基线（预计 1 天）

#### Task 0.1 · 修复本机 0 字节 `rustc.exe` 代理并校验 MSVC 编译
- **背景**：实测 `%USERPROFILE%\.cargo\bin\rustc.exe` 为 `0` 字节，`rustup.exe` 与 `VS 18 BuildTools` 完好。
- **操作**：
  1. 执行 `rustup self update` 与 `rustup toolchain install stable-x86_64-pc-windows-msvc --force` 重建代理；
  2. 新建临时 hello test 验证链接 MSVC `link.exe` 无报错。
- **验收命令**：
  ```powershell
  rustc --version; cargo --version; (Get-Item "$env:USERPROFILE\.cargo\bin\rustc.exe").Length
  ```
  *通过标准*：输出稳定版版本号且 `rustc.exe` 字节数 `> 1000000`。

#### Task 0.2 · 安装轻量 Android Command-line Tools 与 SDK（免 Android Studio）
- **操作**：
  1. 下载官方 Android Command-line Tools 解压至 `C:\Android\Sdk\cmdline-tools\latest`；
  2. 设置用户级 `ANDROID_HOME=C:\Android\Sdk`，并将 `cmdline-tools\latest\bin` 与 `platform-tools` 加入 `PATH`；
  3. 同意协议并安装最小必需包：`platform-tools`、`build-tools;34.0.0`、`platforms;android-34`、`ndk;26.3.11579264`。
- **验收命令**：
  ```powershell
  sdkmanager --list_installed | Select-String "platforms;android-34|build-tools|ndk"
  ```

#### Task 0.3 · 初始化 Git 仓库与 Monorepo 工程骨架
- **新建文件**：
  - `.gitignore`、`Cargo.toml`（Workspace 含 7 个 crate + `apps/desktop/src-tauri`）、`package.json`（pnpm workspace 根脚本）；
  - `crates/heyosync-{core,capture,codec,discovery,dlna,stream,adb}/Cargo.toml` 与 `src/lib.rs`；
  - `apps/desktop/`（Tauri 2 + Vite + React 19 + TypeScript + `gsap`）；
  - `apps/tv-android/`（Gradle Kotlin DSL + `./gradlew` + `app/build.gradle.kts` 锁定 `abiFilters("armeabi-v7a", "arm64-v8a")` 与 R8 裁剪）；
  - `drivers/virtual-audio/README.md` 与 `docs/protocols/heyosync-v1.md`。
- **验收命令**：
  ```powershell
  git status -sb; cargo check --workspace; .\apps\tv-android\gradlew.bat -p apps\tv-android assembleRelease
  ```

#### Task 0.4 · 落地托盘销毁/重建 WebView2 真轻量架构
- **核心文件**：
  - `apps/desktop/src-tauri/src/tray.rs`：拦截窗口 `CloseRequested` 事件，执行 `window.destroy()` 彻底释放 `msedgewebview2.exe` 进程组；托盘左键/菜单“打开 HeyoSync”通过 `WebviewWindowBuilder` 重建 `800×448` 窗体并在前端挂载时调 `get_state_snapshot` 瞬时水合；托盘右键内置“恢复电脑默认声音”与“退出”。
  - `apps/desktop/src-tauri/src/main.rs`：单实例锁（`tauri-plugin-single-instance`），重复双击 exe 直接唤醒已有托盘实例。
- **验收标准**：关闭窗口至托盘后，通过 PowerShell 检查 `heyosync` 主进程内存 `< 30 MB` 且无归属本进程的 `msedgewebview2.exe`；点击托盘图标 `≤ 200ms` 恢复窗体。

---

### Phase 1：方案一前端外壳 + 设备发现融合 + 免装影视直推（MVP-1，预计 3~4 天）

#### Task 1.1 · 构建离线原厂电视品牌矢量库（`< 15 KB`）
- **核心文件**：
  - `scripts/fetch-brand-logos.mjs`（一次性离线抽取与 SVGO 精简脚本，记录来源与许可）；
  - `apps/desktop/src/assets/tv-brands/index.ts`：静态导出 18~20 个主流国内外品牌标准化单色 SVG（小米/索尼/三星/华为/荣耀/松下/东芝/NVIDIA/Google TV/Apple TV 来自 `simple-icons`；LG 来自 `cbi`；海信/TCL/创维/康佳/长虹/极米/当贝/飞利浦/夏普来自 Wikimedia 官方 SVG + 通用电视图标）；
  - `crates/heyosync-discovery/src/brand_match.rs`：编写品牌关键词归一化匹配器（兼容 `Xiaomi/Mi/Redmi/XiaoMi`、`Hisense/Vidda`、`TCL/FFALCON`、`Sony/BRAVIA`、`LG/LGE`、`Skyworth/Coocaa` 等常见固件字段）并附完整单元测试。
- **验收命令**：`cargo test -p heyosync-discovery brand_match` 全绿；检查 `tv-brands` 编译后体积 `< 15 KB`。

#### Task 1.2 · `crates/heyosync-discovery`（多虚拟网卡过滤 + SSDP/mDNS 融合）
- **核心文件**：
  - `crates/heyosync-discovery/src/net_iface.rs`：过滤环回、WSL、Hyper-V、Docker、VMware、Clash/VPN TUN 虚拟网卡，实现 `pick_lan_ip_for_target(target_ip)` 精确按子网掩码择优（支持用户设置页手动绑定网卡）；
  - `crates/heyosync-discovery/src/ssdp.rs`：异步组播 `M-SEARCH` + 并发解析 UPnP `deviceDescription.xml`（提取 `friendlyName`、`manufacturer`、`AVTransport`、`RenderingControl` 控制 URL）；
  - `crates/heyosync-discovery/src/mdns.rs`：基于 `mdns-sd` 监听 `_heyosync._tcp.local.`、`_adb-tls-pairing._tcp.local.`、`_adb-tls-connect._tcp.local.`；
  - `crates/heyosync-discovery/src/registry.rs`：按 IPv4 合并去重为统一 `TvDevice` 列表，支持手动输入 IP 探测与常用设备落盘 `%LOCALAPPDATA%\HeyoSync\devices.json`。
- **验收命令**：`cargo test -p heyosync-discovery` 覆盖虚拟网卡屏蔽、同 IP 多协议合并去重；真机局域网扫出电视并正确映射品牌 Logo。

#### Task 1.3 · `crates/heyosync-dlna`（安全 HTTP Range 媒体服务 + UPnP 播放控制）
- **核心文件**：
  - `crates/heyosync-dlna/src/media_server.rs`：仅绑定物理局域网网卡 IP 的异步 HTTP 1.1 服务；内存 `DashMap<RandomToken, CanonicalFileEntry>` 白名单映射，仅允许 `GET/HEAD`，严格禁止路径拼接与 `..` 穿越，禁用通配 `Access-Control-Allow-Origin: *`，完整支持 `Range: bytes=...` 返回 `206 Partial Content`，停投立即清除映射；
  - `crates/heyosync-dlna/src/didl.rs`：构建高兼容 DIDL-Lite XML 与 `CaptionInfoEx` 外挂字幕头；
  - `crates/heyosync-dlna/src/soap.rs`：`SetAVTransportURI`、`Play`、`Pause`、`Stop`、`Seek`、`GetPositionInfo`、`GetTransportInfo`、`GetVolume`、`SetVolume`、`SetMute`。
- **验收命令**：`cargo test -p heyosync-dlna` 验证 Range 分片、越权路径返回 `404`、停投吊销 Token；在未装 App 的电视上拖拽本地 MP4/MKV 实现原画播放、拖动与调音量。

#### Task 1.4 · Windows Defender 防火墙检测与一键精准放行
- **核心文件**：`apps/desktop/src-tauri/src/firewall.rs`（基于 `INetFwPolicy2` COM 查询当前可执行文件在专用/公用网络下的入站规则状态；缺失时通过单次 UAC 执行 `netsh advfirewall firewall add rule` 放行本进程，严禁关闭系统防火墙）。

#### Task 1.5 · 方案一《灵动空间》React + GSAP 3 前端首期落地
- **精准还原 [v1-spatial.html](file:///f:/source/HeyoSync/docs/ui-preview/v1-spatial.html) 模块拆解**：
  - `apps/desktop/src/styles/tokens.css`（浅色冰白透明层 / 深色黑曜石令牌 + `prefers-reduced-motion`）；
  - `apps/desktop/src/components/TopBar.tsx` + `TvPill.tsx`（居中灵动电视选择胶囊 + 呼吸脉冲灯 + GSAP 弹性下拉列表 + 手动加 IP）；
  - `apps/desktop/src/components/TooltipProvider.tsx`（全局统一延迟防抖悬浮轻提示，承载所有技术解释，保持界面极简零长句）；
  - `apps/desktop/src/components/SpotlightTour.tsx`（3 步聚光灯交互引导，首次运行可选展示，持久化 `tour_completed` 并可由 `?` 随时重播）；
  - `apps/desktop/src/views/HomeStage.tsx`（`投画面 / 推影片 / 网页码` 三大视觉磁贴 + GSAP 物理轻浮与交错入场）；
  - `apps/desktop/src/views/CinemaView.tsx`（本地视频磁吸拖拽区 + 进度条 + 音轨/字幕/音量胶囊，接入 `push_local_media` 与 `control_media`）；
  - `apps/desktop/src/store/appStore.ts`（监听 `heyosync://state-patch`，挂载即调 `get_state_snapshot` 实现托盘销毁重建瞬时恢复）。
- **Phase 1 验收**：打开紧凑 `800×448` 灵动小窗，选电视 → 点“推影片”拖入本地 4K 视频 → 电视零安装流畅原画播放、拖动音量正常；点右上角 `?` 走完 3 步引导；关闭窗口收至托盘内存 `< 50 MB`。

---

### Phase 2：硬件抓屏编码 + 双层防回声音频 + 单窗口演示 + 免装实时投屏（MVP-2，预计 6~8 天）

#### Task 2.1 · `crates/heyosync-capture` 视频采集与 HDR 校准管线
- **核心文件**：
  - `crates/heyosync-capture/src/source.rs`：定义统一 `VideoCaptureSource` Trait（为 V2 虚拟扩展屏预留口子）；
  - `crates/heyosync-capture/src/dxgi.rs`：多显示器枚举 + `IDXGIOutputDuplication` 零拷贝抓帧 + `DXGI_ERROR_ACCESS_LOST` / `DEVICE_REMOVED` 重建通知；
  - `crates/heyosync-capture/src/wgc.rs`：`Windows.Graphics.Capture` 窗口列表枚举（过滤不可见系统窗，输出轻量缩略图）+ 单窗口捕获；在 Win11 Build 22000+ 默认设置 `IsBorderRequired(false)` 隐藏黄框；监听目标窗口最小化/关闭事件；
  - `crates/heyosync-capture/src/video_proc.rs`：D3D11 视频处理管线 + 轻量 HLSL 像素着色器——自动检测显示器 HDR（`DXGI_FORMAT_R16G16B16A16_FLOAT`）并执行 **HDR → SDR Tone Mapping（ACES/Reinhard）**，再经 `ID3D11VideoProcessor` 显存内缩放及 `BGRA -> NV12` 输出。
- **验收标准**：在 Win11 开启系统 HDR 时采集输出无惨白过曝；单窗口捕获 PPT 时在上方弹出聊天窗口不穿帮、无黄框。

#### Task 2.2 · `crates/heyosync-capture` 双层防回声音频路由与三级防失声保护
- **核心文件**：
  - `crates/heyosync-capture/src/audio_loopback.rs`：封装 `WASAPI Loopback` 与 Win10 20H1+ `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`（整屏采用 `EXCLUDE_TARGET_PROCESS_TREE` 排除自身进程，单窗口采用 `INCLUDE` 仅采目标应用进程；Win10 1903~1909 自动降级全局捕获）；
  - `crates/heyosync-capture/src/audio_router.rs`：
    - **免驱防回声优先层**：检测到物理声卡时，先尝试 Process Loopback + 本地物理输出软静音，并执行 `200ms` 非零信号回采探活；通过则零驱动生效；
    - **合规虚拟音频兜底层（`VirtualAudioSink` Trait）**：针对无音箱台式机或探活归零的特殊 OEM 声卡，自动枚举本机已有合法已签名虚拟声卡端点（如用户自行安装的 VB-Cable / Steam Streaming Speakers / 未来自有 WHQL 裁剪 `SysVAD`）；仅通过稳定的 `IPolicyConfig` 切全局默认播放设备（**彻底禁用易崩的未公开按进程路由 `IAudioPolicyConfigFactory` vtable**）；缺失时前端展示官网手动安装指引，绝不未授权捆绑闭源驱动；
  - `crates/heyosync-capture/src/audio_guard.rs`：**三级防失声保障**——切换/静音前将原默认设备 ID 与静音状态落盘至 `%LOCALAPPDATA%\HeyoSync\audio_recovery.json`；停投/退出立即还原；进程重启时检测残留状态且无活跃投屏立刻自动恢复；同步绑定托盘右键“恢复电脑默认声音”与底栏“声音正常”急救按钮。
- **验收标准**：实测“仅电视发声”电脑无回声、微信提示音不漏传；投屏中执行 `taskkill /F /IM heyosync.exe` 后重新启动软件，电脑扬声器自动恢复正常发声。

#### Task 2.3 · `crates/heyosync-codec`（Media Foundation H.264 + AAC 硬件编码）
- **核心文件**：
  - `crates/heyosync-codec/src/mf_h264.rs`：枚举启用 MF 硬件 H.264 MFT（自动调度 NVENC/QSV/AMF），绑定 `IMFDXGIDeviceManager` 接收 GPU NV12 表面；配置 `CODECAPI_AVLowLatencyMode`、演示清晰（`1080p@30, 6~10Mbps`）/ 影视流畅（`1080p@60, 10~18Mbps`）/ 弱网优先（`720p@30, 3~5Mbps`）三档预设，暴露 `set_bitrate()` 与 `force_keyframe()` 接口；
  - `crates/heyosync-codec/src/sw_h264.rs`：无可用硬件编码器时自动降级 OpenH264 轻量软编兜底；
  - `crates/heyosync-codec/src/mf_aac.rs`：统一 48kHz Stereo AAC-LC（128~192kbps）编码，输出带单调微秒 PTS 的统一 `EncodedPacket` 供三条传输通路零重编分发。
- **验收标准**：本机 GTX 1660 SUPER 成功启用 NVENC H.264 硬编，1080p@60fps 编码耗时 `< 6 ms/帧`，CPU 占用 `< 10%`。

#### Task 2.4 · 免装实时投屏（WebSocket-fMP4 网页极速端 + DLNA 实时 TS 兜底）
- **核心文件**：
  - `crates/heyosync-stream/src/fmp4_muxer.rs`：实时封装高兼容 ISO BMFF `ftyp/moov`（`avc1.42E01F` + `mp4a.40.2`）与极短分片 `moof/mdat`；
  - `crates/heyosync-stream/src/web_server.rs` & `crates/heyosync-stream/assets/web-receiver.html`（`< 30 KB` 内嵌单页）：校验一次性会话 Token 与 `Host`/`Origin`（防 CSWSH/DNS Rebinding）；首屏提供遥控器友好的大号“按确认键全屏开始播放”以解锁浏览器 Autoplay 声音策略；MSE 缓冲区超 `500ms` 自动跳最新关键帧防延迟累积；不支持 MSE 时给出清晰降级指引；
  - `crates/heyosync-dlna/src/ts_muxer.rs`：188 字节标准 MPEG-TS 实时复用器（每 `1s` 携带 PAT/PMT + IDR），附 `transferMode.dlna.org: Streaming` 及按固件兼容伪定长开关。
- **验收标准**：电视或另一台设备浏览器打开局域网短链点击确认即可有声观看实时画面，延迟稳定 `200~800 ms`；停投刷新网页立即返回 `404`。

#### Task 2.5 · 方案一前端接入画面演示、实时舞台、幕布遮罩与网页码
- **核心文件**：
  - `apps/desktop/src/views/ScreenSelectView.tsx`（3 列直观画面微缩卡 + 悬浮音频三态与画质胶囊 + `开始投屏`）；
  - `apps/desktop/src/views/LiveStageView.tsx`（顶栏信号流光束 + `3 fps` 轻量预览舞台 + GSAP `liveCurtain` 黑屏遮罩下滑/升起动效 + 底部悬浮控制坞 `FloatingDock`）；
  - `apps/desktop/src/views/WebQrView.tsx`（纯矢量二维码 + 一键复制与刷新一次性 Token）。
- **Phase 2 验收**：连续 1080p 实时投屏 30 分钟，Rust 核心引擎内存稳定 `< 120 MB`、无画面冻结；黑屏遮罩幕布切换丝滑、电视同步黑屏静音。

---

### Phase 3：HeyoSync TV 原生接收端 + 新老全协议纯 Rust ADB 部署（MVP-3，预计 8~10 天）

#### Task 3.1 · `apps/tv-android` 基础骨架、10 英尺遥控器 UI 与 PIN 安全白名单
- **核心文件**：
  - `MainActivity.kt`：纯前台单 Activity + `FLAG_KEEP_SCREEN_ON`，深色防刺眼待机页（展示品牌铭牌、电视名称、局域网 IP、呼吸就绪灯、硬解/音频扩展状态与遥控器菜单设置入口，退出即彻底释放内存）；
  - `BootReceiver.kt`：可选“开机自动进入待机页”（默认关闭，严禁常驻后台服务与悬浮窗抢屏权限）；
  - `DiscoveryBroadcaster.kt`：NSD/mDNS 注册 `_heyosync._tcp.` + 局域网 UDP 存活广播（携带 `versionCode`、`brand`、硬解能力）；
  - `TrustStore.kt`：首次陌生电脑接入弹出 4 位 PIN 遥控器确认框，确认后永久记录客户端公钥指纹免再打扰（支持家庭私有网络在设置页一键关闭验证）。

#### Task 3.2 · `apps/tv-android` 低延迟实时解码渲染管线（`50~150 ms`）
- **核心文件**：
  - `StreamServer.kt`：监听 TCP `19840`（信令）与 `19841`（媒体），实现时钟 Ping-Pong 对时、1Hz 解码遥测上报与黑屏遮罩指令响应；
  - `LowLatencyVideoDecoder.kt`：异步 `MediaCodec`（H.264 硬解）直连 `SurfaceView`（零额外渲染拷贝），按 PTS 与音频主时钟偏差控制输出时机（落后 `> 60 ms` 丢弃非参考帧追帧）；
  - `LowLatencyAudioPlayer.kt`：`MediaCodec` AAC 解码 + `AudioTrack` 低延迟输出，提供单调播放时钟基准。
- **验收标准**：千兆有线局域网下 PC → 电视端到端延迟实测 `50~150 ms`，播放电影对话口型同步无明显漂移。

#### Task 3.3 · `apps/tv-android` 本地影视原画直推（Jetpack Media3 + LGPL 裁剪音频扩展）
- **核心文件与脚本**：
  - `scripts/build-tv-ffmpeg-audio.ps1`：基于官方 AndroidX Media3 `decoder_ffmpeg` 构建脚本，**强制禁用 `--enable-gpl` 与 `--enable-nonfree`**，仅编译 `ac3,eac3,dca,flac,vorbis,opus,mp3,aac,pcm` 为动态库 `.so`（仅 `armeabi-v7a` + `arm64-v8a`），同步生成 `THIRD_PARTY_NOTICES.md`；
  - `DirectMediaController.kt`：封装 Media3 `ExoPlayer` + `DefaultRenderersFactory`（优先硬件音频、不支持自动无缝接管 FFmpeg 音频扩展），支持局域网 HTTP Range 原画拉流、MKV 内封多音轨与内外挂 `.srt / .ass` 字幕解析渲染、倍速与桌面/遥控器双向同步进度音量；
  - `HudOverlay.kt`：遥控器确认/方向键唤出、4 秒无操作自动隐退的半透明极简底部 HUD。
- **验收标准**：推送含 DTS-HD / AC3 多音轨与外挂 `.ass` 字幕的 4K MKV 影片，视频硬解流畅、声音正常不丢音、音轨与字幕可实时切换；Release 双 ABI APK 体积 `≤ 14 MB`。

#### Task 3.4 · `crates/heyosync-adb` 纯 Rust 新老全协议 ADB 客户端
- **核心文件**：
  - `crates/heyosync-adb/src/keys.rs`：生成并持久化 RSA-2048 密钥对与自签名 X.509 客户端证书至 `%LOCALAPPDATA%\HeyoSync\adb\`，并通过 Windows Security Descriptor API 设置仅当前用户可读写的 NTFS ACL；
  - `crates/heyosync-adb/src/legacy_tcp.rs`：传统 `5555` 端口 `CNXN / AUTH / OPEN / WRTE / OKAY / CLSE` 与 `sync:` 流式发送；
  - `crates/heyosync-adb/src/wireless_tls.rs`：复用/对齐经 Android 11+ 真机验证的纯 Rust 实现（评估 `libadb` `pairing`+`tls` 架构），严格实现 `A_STLS` 升级 + TLS 1.3 + RFC 8446 Exporter (`EXPORTER-adb-tls-pairing`) + BoringSSL 参数 SPAKE2 + AES-128-GCM PeerInfo 交换，以及配对后的 `_adb-tls-connect` 动态端口双向 TLS 连接；
  - `crates/heyosync-adb/src/deployer.rs`：统一状态机——`dumpsys package com.heyosync.tv` 版本检测 → 带字节百分比回调的 `sync:SEND` 推送 → 远端 `sha256sum` 完整性核验 → `pm install -r` 安装（识别需遥控器二次确认的受限固件并提示）→ `finally` 路径无论成败强制 `rm -f /data/local/tmp/heyosync-tv.apk` → `am start` 拉起并等待 mDNS 上线验收。
- **强制对测门禁**：在传统 5555 与 Android 11+ 无线调试真机上，与本机 `C:\adbtool\adb.exe` 行为对照验收 100% 互通。

#### Task 3.5 · 自动拉起闭环 + 方案一 ADB 弹层 + 内嵌 APK 联合构建
- **核心文件**：
  - `crates/heyosync-core/src/session.rs`：打通“点击已装且已授权 ADB 但未运行的电视 → 静默 `am start` 远程拉起 → 等待 mDNS 上线（`1~3s`）→ 自动起播”闭环；
  - `apps/desktop/src/components/AdbModal.tsx`：按方案一极简弹层样式接入传统 5555 / Android 11+ 6 位配对码双页签、实时进度条、分品牌简明指引及“固件锁死 ADB 改用扫码手动下载 APK”兜底；
  - `scripts/build-embed-apk.ps1`：自动执行 `gradlew assembleRelease` → 断言双 ABI APK `≤ 14 MB` → 写入 `apps/desktop/src-tauri/resources/heyosync-tv.apk`。

---

### Phase 4：稳定性打磨、合规安全终检与 V1.0 发布（预计 3~4 天）

#### Task 4.1 · 弱网拥塞流控、自动重连与诊断包
- `crates/heyosync-stream/src/congestion.rs`：发送队列上限 `300 ms` 拥塞感知（队列满立即丢弃待发非关键 P 帧 + 请求编码器即时 IDR + 码率阶梯下调 `25%`，连续平稳 `10 s` 平滑回升）；
- `crates/heyosync-core/src/reconnect.rs`：心跳 `3 s` 超时触发 `15 s` 窗口内指数退避无感重连；处理 `DXGI_ERROR_DEVICE_REMOVED` 重建；
- `crates/heyosync-core/src/diag.rs`：滚动本地日志（`2 MB × 5`）与路径/文件名脱敏诊断包一键导出。

#### Task 4.2 · 许可合规、安全渗透自检与 WebView2 缺失兜底
- 完善 `THIRD_PARTY_NOTICES.md`（FFmpeg LGPL 2.1 声明与构建脚本说明、Simple Icons CC0 / CBI / Wikimedia 品牌商标归属声明、无未授权闭源虚拟声卡捆绑核查）；
- 编写安全自动化测试：验证 HTTP 路径穿越拦截、通配 CORS 禁用、WebSocket Origin/Token 校验、ADB 临时文件 `finally` 清理；
- 配置缺失 WebView2 时的绿色 ZIP 启动前原生 Win32 中文引导弹窗（避免老旧离线 Win10 无响应静默退出）。

#### Task 4.3 · 一键发布构建脚本与体积红线门禁
- `scripts/release-windows.ps1`：串联 `build-embed-apk.ps1` → `cargo test --workspace` → `pnpm build` → `tauri build` → 产出 **绿色便携 ZIP** + **NSIS 安装器（含缺失 WebView2 在线引导）** + **独立 `heyosync-tv.apk`** → 断言 APK `≤ 14 MB`、桌面总包 `≤ 28 MB`（超限直接中止构建）。

#### Task 4.4 · V1.0 实机验收矩阵执行与排障指南交付
- 逐项跑通并记录实测证据（绝不凭构建成功替代实机验收）：
  1. 纯有线局域网（台式机有线 + 电视有线）与混合局域网（台式机有线 + 电视 Wi-Fi + 本机虚拟网卡并存）；
  2. 本地 4K MKV（含 DTS-HD/AC3 多音轨 + 外挂 `.ass` 字幕）直推 HeyoSync TV 硬解与切轨；
  3. 免装 DLNA 原画直推及进度/音量控制；
  4. Win11 开 HDR 桌面实时投屏色彩校准无过曝；
  5. 单窗口 PPT 隐私演示（无黄框、弹窗不穿帮、微信提示音不漏传、黑屏幕布顺滑）；
  6. “仅电视发声”无回声实测 + `taskkill /F` 强杀重启自动还原电脑扬声器；
  7. 网页免装端 Autoplay 解锁声音与 `200~800 ms` 延迟；
  8. HeyoSync TV 实时投屏 `50~150 ms` 延迟 + 陌生电脑首次 4 位 PIN 拦截；
  9. 传统 5555 与 Android 11+ 6 位配对码双模式零 U 盘远程安装、升级与一键自动拉起；
  10. 拔网线 10 秒内插回自动无感重连；
  11. 托盘休眠 `< 50 MB`、30 分钟 1080p 投屏 Rust 核心 `< 120 MB`、产物双体积门禁实测记录。
- 交付《HeyoSync 使用与主流电视 ADB 开启排障指南》（`docs/user-guide.md`）。

---

## 五、高风险环节预案

| 潜在风险 | 提前预案 |
|---|---|
| 部分显卡/驱动 Media Foundation H.264 MFT 初始化异常 | `heyosync-codec` 启动即探测并自动降级 OpenH264 软编，日志记录详细 MFT 属性，不阻断投屏 |
| 极少数 OEM 声卡对 Process Loopback 静音后仍输出全零 | `audio_router` 启动前做 `200ms` 非零信号探活，检测归零自动无缝切入 `VirtualAudioSink` 虚拟声卡分支并提示 |
| 某些国产封闭电视拒播无长度 DLNA 实时 TS 流 | `heyosync-dlna` 提供 `Streaming` 头与兼容伪定长开关；同时前端引导优先使用“网页免装端”或“ADB 装端” |
| Android 11+ 无线 ADB 加密握手细节差异 | Phase 3.4 强制以本机 `C:\adbtool\adb.exe` 为黄金参照做真机对测，提前复用经验证的纯 Rust `A_STLS`/SPAKE2 实现 |
