# HeyoSync 第三方组件与合规声明（THIRD_PARTY_NOTICES）

HeyoSync 本体采用 MIT 许可协议发布。以下列出本程序所集成或引用的第三方开源组件、图形标识与合规约束：

## 1. 桌面端与核心引擎（Rust / TypeScript）

| 组件 | 许可协议 | 用途 |
| :--- | :--- | :--- |
| Tauri v2 (`tauri`, `wry`, `tao`, `tray-icon`) | Apache-2.0 / MIT | Windows 轻量原生桌面外壳与系统托盘生命周期 |
| React 19 / TypeScript / Vite | MIT | 前端用户界面构建 |
| GSAP 3 (`gsap`) | Standard "No Charge" GreenSock License | 界面平滑动效与交互反馈 |
| Axum / Tokio / Reqwest / Hyper / Tower | MIT | 异步局域网 HTTP Range、WebSocket 与 UPnP SOAP 传输 |
| `windows-rs` (`windows` / `windows-core`) | Apache-2.0 / MIT | DXGI、WGC、WASAPI 与 Media Foundation 原生系统接口 |
| `rustls` / `ring` / `rsa` / `curve25519-dalek` / `aes-gcm` / `hkdf` / `rcgen` | Apache-2.0 / MIT / BSD / ISC | 纯 Rust Android 11+ ADB TLS 1.3 与 SPAKE2 协议加密 |
| `mdns-sd` / `if-addrs` / `socket2` / `quick-xml` / `qrcode` | Apache-2.0 / MIT | 局域网 mDNS/SSDP 发现与离线矢量二维码生成 |

## 2. Android TV 接收端（Kotlin / Android）

| 组件 | 许可协议 | 用途 |
| :--- | :--- | :--- |
| AndroidX Media3 (`media3-exoplayer`, `media3-ui`) | Apache-2.0 | 4K 本地影片直推、多音轨与内/外挂字幕播放 |
| Kotlin / Kotlinx Coroutines / AndroidX Core KTX | Apache-2.0 | TV 端核心语言与并发框架 |
| 可选 Media3 FFmpeg 音频软解扩展（经 `scripts/build-tv-ffmpeg-audio.ps1` 构建） | **LGPL v2.1** | 仅启用音频解码器（AC3/EAC3/DTS/FLAC/Vorbis/Opus/MP3/AAC/PCM），**严格禁用 `--enable-gpl` 与 `--enable-nonfree`**，采用动态链接库 `libffmpegJNI.so` 形式并保留用户自行重编替换的完整脚本与说明 |

## 3. 虚拟声卡合规声明

- HeyoSync **不包含、不捆绑、不静默下载或代装任何闭源第三方虚拟声卡驱动**（包括但不限于 VB-Cable Donationware）。
- 有物理声卡时默认走 Windows 原生免驱 `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` 上游截获 + 本地静音防回声；
- 无物理音箱台式机仅探测并复用用户本机已合法安装的签名虚拟声卡端点（或未来自研经 WHQL 签名的裁剪 `SysVAD` 驱动），缺失时仅展示说明由用户自主决定是否前往官网安装。

## 4. 电视品牌识别矢量标识声明

- 界面离线精简库 `apps/desktop/src/assets/tv-brands/index.ts` 中的品牌矢量图形来源为 Simple Icons（CC0 1.0）及 Wikimedia Commons 公开品牌标识矢量原稿。
- 所有商标与品牌图形均归各自原厂权利人所有，本程序仅将其用于局域网已发现设备的品牌直观识别，不代表任何形式的官方背书或合作关系。
