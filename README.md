<div align="center">

<p>
  <strong>English</strong> | <a href="README.zh-CN.md">简体中文</a>
</p>

<img src="docs/assets/hero-banner.jpg" alt="HeyoSync Hero Banner" width="100%" />

<h1>HeyoSync</h1>

<p>
  <strong>Beyond Miracast · Full-GPU Zero-Copy 4K@60fps HEVC &amp; Lossless LPCM Windows → TV LAN Casting Engine</strong>
</p>

<p>
  Ethernet ↔ Ethernet · Ethernet ↔ Wi-Fi · Wi-Fi ↔ Wi-Fi — Cast razor-sharp 4K@60fps displays &amp; 60GB 4K remux movies across any LAN topology, with both Zero-Install modes and an ultra-low-latency Android TV receiver.
</p>

<p>
  <a href="https://github.com/HeyoCode/HeyoSync/releases/latest"><img src="https://img.shields.io/github/v/release/HeyoCode/HeyoSync?style=flat-square&label=Release&color=0071E3" alt="Latest Release" /></a>
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20(x64)-0078D6?style=flat-square&logo=windows&logoColor=white" alt="Windows 10/11" />
  <img src="https://img.shields.io/badge/Core-Rust%20%2B%20Tauri%20v2-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust + Tauri v2" />
  <img src="https://img.shields.io/badge/Video-Full--GPU%20HEVC%204K%4060-7C3AED?style=flat-square" alt="Full-GPU HEVC 4K@60" />
  <img src="https://img.shields.io/badge/Audio-48kHz%20Lossless%20LPCM-0EA5E9?style=flat-square" alt="48kHz Lossless LPCM" />
  <img src="https://img.shields.io/badge/TV%20Receiver-Android%205.0%2B%20(Kotlin)-3DDC84?style=flat-square&logo=android&logoColor=white" alt="Android TV 5.0+" />
  <img src="https://img.shields.io/badge/Portable%20ZIP-4.15%20MB-2EA44F?style=flat-square" alt="Portable ZIP 4.15 MB" />
  <img src="https://img.shields.io/badge/TV%20APK-1.06%20MB-2EA44F?style=flat-square" alt="TV APK 1.06 MB" />
  <img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="MIT License" />
</p>

<p>
  <a href="#-download"><strong>📦 Download</strong></a> •
  <a href="#-key-features">Key Features</a> •
  <a href="#-heyosync-vs-miracast">vs Miracast</a> •
  <a href="#-architecture--benchmarks">Architecture &amp; Benchmarks</a> •
  <a href="#-quick-start">Quick Start</a> •
  <a href="#-build-from-source">Build from Source</a> •
  <a href="docs/user-guide.md">User Guide (CN)</a>
</p>

</div>

---

## 🎯 Why HeyoSync?

Windows built-in **Miracast** strictly depends on Wi-Fi Direct — it fails completely on wired desktops, Ethernet-connected smart TVs, or mixed Ethernet/Wi-Fi home networks. Meanwhile, commercial casting tools are often bloated (100+ MB), ad-ridden, or throttle video quality behind paywalls.

**HeyoSync** is engineered from scratch with a **native Rust media engine + Tauri v2 desktop shell + Kotlin Android TV receiver**:
- **Featherweight Footprint**: Complete portable Windows package (including the embedded dual-ABI TV APK) is only **`4.15 MB`**; the Android TV receiver APK is just **`1.06 MB`**.
- **Near-Zero Idle Overhead**: Closing the floating window destroys the WebView2 process completely, staying resident in the system tray at **`< 35 MB` RAM**.
- **Zero-Install + Native Pro Receiver**: Push local 4K movies via native DLNA or mirror to any browser via Web Cast with nothing installed on the TV — or deploy our **1.06 MB** Android TV receiver in 1 click over LAN using our built-in pure-Rust ADB client.
- **Bilingual Auto-Sync**: Full **English / 简体中文** UI — switching language on your PC **instantly hot-switches the connected Android TV receiver & Web Receiver** without interrupting playback (even on the first-time 4-digit PIN pairing dialog).

---

## ✨ Key Features

<div align="center">
  <img src="docs/assets/feature-showcase.jpg" alt="HeyoSync Three-Channel Casting Showcase" width="100%" />
</div>

### 1. 🖥️ Live Screen Cast · Full-GPU Zero-Copy 4K@60fps HEVC & Lossless LPCM
- **Full-GPU D3D11 Zero-Copy Pipeline**: DXGI / WGC → `ID3D11VideoProcessor` (BT.709 NV12 in VRAM, `~3.5 µs/frame`) → `MFTEnum2` same-GPU hardware MFT (`IMFDXGIDeviceManager`) with **zero PCIe readback**.
- **Dual-Stack Hardware HEVC (4K@60fps) + H.264 High Profile**: Automatically negotiates hardware **HEVC (H.265)** on capable TVs to unlock native **`3840×2160@60fps` at 24 Mbps** (30%–40% lower bandwidth than H.264 across presets) with explicit **BT.709 SPS VUI** color metadata, while seamlessly falling back to H.264 on older TVs and browsers.
- **DWM Dirty-Frame VFR + Dual-Loop Congestion Control**: Automatically converges static desktops to `4 fps` heartbeat (cutting idle traffic by 95%+) and instantly resumes `60 fps` on motion; dual-loop gradient RTT + send-stall control stabilizes Wi-Fi jitter.
- **48kHz 16-bit Lossless LPCM 10ms Audio + Polyphase Sinc Resampling**: Direct uncompressed LPCM streaming to HeyoSync TV with 32-tap × 256-phase Sinc anti-aliasing resampling, TPDF dithering, and TV-side cross-fade A/V lip-sync lock (±25 ms).
- **Win11 HDR 64KB LUT Tone Mapping & Privacy Presentation**:
  - Real-time HDR10/FP16 to SDR ACES tone mapping eliminates washed-out gray screens on HDR monitors;
  - **Single-Window Privacy Mode** (borderless Win11 capture) + **1-Click Privacy Black Curtain** + driverless **TV-Only Audio** with **3-tier crash-safe self-recovery guard**.

### 2. 🎬 4K Cinema Engine v2 · 60GB Remux Ready
- **4-Tier Smart Hardware Planner (`Auto`) & Auto Self-Healing**: Probes both local media streams (`ffprobe`, including orientation/rotation & pixel formats) and the connected TV's real VOD hardware decoders (HEVC, 10-bit, HDR10, Dolby Vision, landscape & portrait 4K) to automatically pick **DirectPlay**, **DirectStream**, or **On-Demand CMAF fMP4 HLS** — with instant first-segment warmup, 3.5s zero-request firewall/AP-isolation detection, and seamless step-down auto-recovery.
- **Instant-Seek CMAF fMP4 HLS & Full-GPU 4K HEVC Zero-Copy**: Uses 4-second hardware-IDR-aligned fMP4 segments with `CUDA + HEVC` 10-bit/8-bit VRAM zero-copy scaling, dynamic H.264 Level 4.1/4.2 for 60fps videos, forward throttling (24-segment lookahead), and unidirectional disk eviction.
- **Vulkan `libplacebo` Full-GPU HDR10 / HLG / Dolby Vision Profile 5 Tone Mapping**: Prioritizes GPU `libplacebo` tone mapping (with automatic fallback to `CUDA / NVENC` and `zscale + hable`) paired with **320 kbps 5.1/7.1 center-dialog enhancement**.
- **Media3 HLS Receiver, Auto Subtitles & Resume**: `HeyoSync TV v0.1.9` upgrades to **Jetpack Media3 HLS** with native 4K VOD capability reporting, fast 5s probe & structured error codes, RAM-adaptive buffering (24 / 48 / 80 MB), multi-audio tracks, playback speed, remote ±15s sync, crash-safe local resume history, and auto-encoding WebVTT subtitles (UTF-8 / GBK / GB18030 / UTF-16 + 60s segmented extraction for 60GB MKV).

### 3. 🌐 Zero-Install Web Cast · Cross-OS Browser Receiver
- Cast live screen + audio to any TV, tablet, projector, or laptop browser over **WebSocket + fMP4 (MSE)** with `200–800 ms` latency.
- Offline SVG QR code, one-time dynamic token, same-origin CSWSH protection — stopping the cast immediately revokes the URL (`404`).

### 4. ⚡ Pure-Rust Dual-Protocol 1-Click ADB Deploy & Guided Wizard
- **2-Step Brand-Aware Permission Wizard & Live TCP Probe**: Automatically matches your TV to **11 bilingual brand/OS step-by-step ADB guides** (Xiaomi/HyperOS, Hisense/VIDAA, TCL/FFALCON, Skyworth/Coocaa, Huawei/HarmonyOS, Sony/Google TV, Dangbei, XGIMI, etc.), runs non-intrusive TCP port pre-checks (auto-skipping straight to deploy when ADB is already open), and smartly redirects non-Android systems (LG webOS / Samsung Tizen / Apple tvOS) to Zero-Install modes.
- No `adb.exe` installation required on your PC — built-in pure-Rust ADB supports:
  - **Legacy Port `5555` (RSA)**: Auto-generated persistent RSA keys compatible with Xiaomi, Hisense, TCL, Sony, Dangbei, and Android **5.0+ (API 21)** TVs;
  - **Android 11+ / Google TV Wireless Debugging**: Pure-Rust **TLS 1.3 + SPAKE2** 6-digit pairing code support (with pair-skip reconnect for already-paired TVs).
- **4-Digit PIN Trust Whitelist**: First-time connections prompt a 4-digit PIN (or 1-click "Allow & Trust Forever" on the TV remote) to block unauthorized LAN casting.

### 5. 🛡️ Smart LAN Discovery, Native NIC Filtering & SHA-256 Auto-Updater
- **Multi-Protocol LAN Discovery & Accurate Live Status**: Combines streaming SSDP (with unicast fallback & SSRF/size guards), physical-NIC-scoped mDNS, resident **UDP `19839` TV beacons**, and live TCP `5555`/`19840` probing — with **UPnP UDN cross-IP deduplication** (no ghost duplicates after DHCP changes), friendly-name preservation, clear online/offline states, and 1-click saved device removal.
- Automatically filters out disconnected adapters and **WSL / Hyper-V / Docker / VMware / Clash VPN / TAP accelerator** virtual NICs via Windows native `GetAdaptersAddresses`, paired with a **6-point concurrent diagnostics & auto port-avoidance engine**.
- **Auto-Update with Optional Mirror Acceleration**: Automatically checks GitHub Releases on startup, supports direct GitHub downloads, 3 curated acceleration mirrors, or custom `https://` prefixes — with **mandatory byte-for-byte SHA-256 verification** and automatic rollback protection.

---

## 🆚 HeyoSync vs Miracast

| Feature | Windows Miracast | **HeyoSync** |
| :--- | :---: | :---: |
| **Wired Ethernet / Mixed LAN Topology** | ❌ Wi-Fi Direct only | ✅ **Ethernet↔Ethernet, Ethernet↔Wi-Fi, Wi-Fi↔Wi-Fi** |
| **Native 2K / 4K High-Bitrate Sharpness** | ⚠️ Prone to blur & drops | ✅ **Full-GPU Zero-Copy HEVC 4K@60fps (24 Mbps) + BT.709 VUI** |
| **Audio Fidelity & Latency** | ⚠️ Lossy & high latency | ✅ **48kHz 16-bit Lossless LPCM 10ms + Polyphase Sinc + Lip-Sync** |
| **Win11 HDR Desktop Calibration** | ❌ Washed-out / gray | ✅ **Real-Time 64KB LUT HDR → SDR Mapping** |
| **60GB Local 4K Remux + Subtitles** | ❌ Re-encodes whole screen | ✅ **4-Tier Auto Planner + CMAF fMP4 HLS Seek + Vulkan HDR/DV5 + Subtitles** |
| **Single-Window Privacy Casting** | ❌ Full display mirror only | ✅ **Single-Window Privacy + 1-Click Black Curtain** |
| **Zero-Install TV Compatibility** | ⚠️ Requires Miracast TV | ✅ **Native DLNA Push + Browser Web Cast** |
| **1-Click Remote TV App Install** | — | ✅ **Pure-Rust 5555 & Android 11+ ADB Deploy** |
| **Bilingual Auto-Sync (PC → TV)** | — | ✅ **Live EN / 简体中文 Sync Without Interrupting Cast** |
| **Footprint & Tray RAM** | Built-in | ✅ **ZIP `4.15 MB` · APK `1.06 MB` · Tray `< 35 MB`** |

---

## 🏛️ Architecture & Benchmarks

HeyoSync is organized as a modular **Rust Workspace** with clean separation across discovery, GPU capture, hardware encoding, streaming, DLNA, and ADB deployment:

```mermaid
flowchart LR
    subgraph Win["Windows Desktop · HeyoSync v0.3.2 (Rust + Tauri v2 + React 19)"]
        UI["Spatial UI (GSAP 3 + Bilingual i18n)<br/>Destroys WebView2 on Close → Tray"]
        DISC["heyosync-discovery<br/>SSDP + mDNS + UDP 19839 Beacon + UDN Dedup + Native NIC Filter"]
        CAP["heyosync-capture & codec<br/>DXGI/WGC → D3D11 GPU VP (~3.5 µs)<br/>MFTEnum2 HEVC 4K@60 / H.264 + BT.709 VUI<br/>WASAPI Polyphase Sinc → 48kHz LPCM / AAC"]
        DLNA["heyosync-dlna (Cinema Engine v2)<br/>4-Tier Planner + 4MB HTTP Range / DirectStream<br/>CMAF fMP4 HLS + Vulkan libplacebo HDR/DV5"]
        STREAM["heyosync-stream<br/>TCP 19840/19841 + Dual-Loop Congestion<br/>DWM Dirty-Frame VFR + WS-fMP4 Web Receiver"]
        ADB["heyosync-adb<br/>Pure-Rust 5555 RSA &<br/>Android 11+ TLS/SPAKE2"]
    end

    subgraph TV["LAN Big-Screen Receivers (3 Adaptive Channels)"]
        TVAPP["HeyoSync TV v0.1.9 (Android 5.0+)<br/>Dual HW HEVC/H.264 + LPCM Lip-Sync (±25 ms)<br/>Media3 HLS 4K Cinema · 1.06 MB · Auto Language Sync"]
        DMR["Any Smart TV Built-in DLNA<br/>Zero-Install Direct Playback"]
        WEB["Any TV / Tablet / Projector Browser<br/>One-Time Token MSE Playback"]
    end

    UI --> DISC
    UI --> CAP
    UI --> DLNA
    UI --> ADB
    CAP --> STREAM
    STREAM -->|"TCP 19840/19841<br/>4K@60 HEVC + 10ms LPCM + i18n"| TVAPP
    STREAM -->|"WS-fMP4 (H.264 + AAC)<br/>One-Time Token"| WEB
    DLNA -->|"HTTP Range / DirectStream / fMP4 HLS<br/>4K Direct or Vulkan HDR/DV5 Transcode"| TVAPP
    DLNA -->|"UPnP SOAP + DIDL"| DMR
    ADB -.->|"1-Click Remote Install<br/>& Auto-Wake"| TVAPP
```

### ⚡ Performance, Footprint & Port Baselines

| Metric | Specification / Measured (`v0.3.2`) |
| :--- | :--- |
| **D3D11 GPU Zero-Copy Scale + BT.709 NV12** (`2560×1440 → 1080p`) | **`~3.5 µs / frame`** (`0` PCIe readback) |
| **Hardware HEVC 4K@60fps Efficiency** | **`24 Mbps`** 4K@60 / `18 Mbps` 4K@30 (`30%–40%` lower bandwidth vs H.264) |
| **Static Desktop VFR Bandwidth Saving** | Auto-converges to **`4 fps`** (**`95%+`** idle traffic saved, `0 ms` wake to `60 fps`) |
| **Lossless Audio & Lip-Sync** | **48 kHz 16-bit LPCM `10 ms`** + 32-tap Polyphase Sinc + 2 ms cross-fade (**`±25 ms`**) |
| **Cinema Engine v2 (60GB 4K Remux)** | **4-Tier Auto Planner** · **CMAF fMP4 HLS** (0ms warmup + CUDA+HEVC zero-copy) · **Vulkan `libplacebo`** HDR/DV5 |
| **Windows Portable ZIP** (Desktop `6.67 MB` + Embedded TV APK) | **`4.15 MB`** (Budget `≤ 28 MB`) |
| **Android TV APK** (`v0.1.9` · `armeabi-v7a` + `arm64-v8a` + R8) | **`1.06 MB`** (Budget `≤ 14 MB`, `minSdk = 21`) |
| **Desktop Web Assets** (React 19 + GSAP + 15 Brand SVGs + 11 ADB Guides + i18n) | **`487.73 KB`** |
| **Quality Gate** | **99 / 99** workspace tests · **0** Clippy warnings · 20-round multi-threaded MFT stress tested |
| **Service Port Ranges** (Auto-Avoids Conflicts) | Beacon `19839` · TV Ctrl/Media `19840 / 19841` · Cinema `19850–19869` · Web `19870–19889` · DLNA Live `19890–19909` |

---

## 📦 Download

Visit the **[GitHub Releases Latest Page](https://github.com/HeyoCode/HeyoSync/releases/latest)** or download directly below:

| Release Asset | Size | Notes | Direct Download |
| :--- | :---: | :--- | :---: |
| **Windows Portable ZIP (Recommended)** | `4.15 MB` | Windows 10/11 (x64), extract & run; includes embedded TV APK (`v0.1.9`) for 1-click ADB deploy | [**Download Portable ZIP**](https://github.com/HeyoCode/HeyoSync/releases/download/v0.3.2/HeyoSync-v0.3.2-win-x64-portable.zip) |
| **Android TV Standalone APK** | `1.06 MB` | Android 5.0+ (`armeabi-v7a` + `arm64-v8a`) for manual USB sideloading if ADB is disabled | [**Download TV APK**](https://github.com/HeyoCode/HeyoSync/releases/download/v0.3.2/HeyoSync-TV-v0.3.2.apk) |
| **SHA-256 Checksums** | `274 B` | Verify download integrity | [**View SHA256SUMS.txt**](https://github.com/HeyoCode/HeyoSync/releases/download/v0.3.2/SHA256SUMS.txt) |

---

## 🚀 Quick Start

1. **Launch HeyoSync**: Extract the portable ZIP and run `HeyoSync.exe`. If prompted by the firewall banner, click **Allow LAN** (adds a single Private/Domain inbound rule via UAC).
2. **Pick Your TV**: Click the top pill to auto-discover TVs on your LAN (15+ brand logos recognized automatically), or enter a TV IP manually if multicast is blocked.
3. **Choose a Casting Mode**:
   - **Push Movie**: Drop any local 4K movie into the window — **Auto** mode automatically picks DirectPlay, DirectStream (audio-only), or instant-seek CMAF fMP4 HLS with Vulkan HDR/DV5 tone mapping, subtitles, and resume memory.
   - **Cast Screen**: Select any display or single application window, toggle **TV Only** anti-echo audio or **Privacy Mask**, and start casting in Full-GPU 4K@60fps HEVC + lossless LPCM.
   - **Web Cast**: Open the one-time LAN link or QR code on any browser for zero-install playback.
   - **Deploy TV App (Recommended)**: Click the **⚡** icon in the top-right bar to open the **2-step brand-aware ADB wizard** (with live port pre-check) and push & launch `HeyoSync TV` (`v0.1.9`) via Legacy `5555` or Android 11+ pairing code — unlocking native 4K@60fps HEVC, lossless LPCM lip-sync, Media3 HLS cinema playback, and live bilingual sync.

---

## 🛠️ Build from Source

### Prerequisites
- **Windows 10 / 11 (x64)** + Visual Studio Build Tools (MSVC C++ workload)
- **Rust** `stable-x86_64-pc-windows-msvc`
- **Node.js** `20+` & **pnpm** `10+`
- **JDK 17 / 21** + **Android SDK** (for building `apps/tv-android`; optionally set `HEYOSYNC_GRADLE_BIN` to a local Gradle binary)
- **Optional**: `ffmpeg.exe` & `ffprobe.exe` in `PATH` for on-demand GPU compatible transcoding

### Commands

```powershell
# 1. Install frontend dependencies
pnpm install

# 2. Run full Rust workspace unit tests
cargo test --workspace

# 3. Start desktop development server
pnpm dev:desktop

# 4. Run full release pipeline (TV APK -> Workspace Tests -> Frontend Build -> Release Exe -> Portable ZIP + SHA256SUMS)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/release-windows.ps1
```

<details>
<summary><strong>📂 Repository Structure</strong></summary>

```text
HeyoSync/
├── apps/
│   ├── desktop/                    # Tauri v2 + React 19 + GSAP 3 desktop app (Bilingual Spatial UI)
│   │   ├── src/                    # Views, components, 11 brand/OS ADB guides, zero-dep i18n, 15 brand SVGs
│   │   └── src-tauri/              # Tauri bridge, ADB port probe, firewall, 6-point diagnostics, updater, tray
│   └── tv-android/                 # Kotlin Android TV receiver v0.1.9 (minSdk 21, dual HW HEVC/H.264 + LPCM lip-sync + Media3 HLS + Auto i18n)
├── crates/
│   ├── heyosync-core/              # Domain models, port avoidance, protocol headers, redacted logs
│   ├── heyosync-discovery/         # SSDP / mDNS discovery, physical NIC selector, brand matching
│   ├── heyosync-capture/           # DXGI/WGC capture, D3D11 GPU VP zero-copy (gpu_vp.rs), HDR LUT, Polyphase Sinc + TPDF WASAPI audio
│   ├── heyosync-codec/             # Media Foundation HEVC 4K60 / H.264 (MFTEnum2 LUID zero-copy + BT.709 VUI) & AAC encoders
│   ├── heyosync-dlna/              # Cinema Engine v2: 4-tier planner, 4MB HTTP Range / DirectStream, CMAF fMP4 HLS & Vulkan libplacebo HDR/DV5
│   ├── heyosync-stream/            # TCP 19840/19841 native stream, dual-loop congestion control, CLIENT_STOP/media_seq, WS-fMP4 web receiver
│   └── heyosync-adb/               # Pure-Rust 5555 RSA & Android 11+ TLS 1.3/SPAKE2 remote deploy
├── docs/
│   ├── assets/                     # README artwork
│   ├── protocols/heyosync-v1.md    # HeyoSync v1 LAN streaming & control protocol spec
│   └── user-guide.md               # User & TV ADB troubleshooting guide (CN)
├── drivers/virtual-audio/          # Compliant virtual audio driver guidelines
├── scripts/                        # TV APK build, brand SVG generator, Windows release gate scripts
├── THIRD_PARTY_NOTICES.md          # Third-party open-source notices & compliance
└── LICENSE                         # MIT License
```

</details>

---

## 📜 License & Compliance

- Released under the **[MIT License](LICENSE)**.
- **Virtual Audio Compliance**: HeyoSync never bundles or silently installs closed-source third-party virtual audio drivers; it prioritizes native driverless Windows process loopback capture.
- **Auto-Update Integrity**: All update downloads (direct or mirrored) are strictly verified against official **SHA-256** checksums with automatic rollback before replacing binaries.
- See **[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)** for full third-party license notices and **[HeyoSync v1 Protocol](docs/protocols/heyosync-v1.md)** for protocol specifications.

---

## 👨‍💻 Author & Community

- **Author**: **Heyo** ([@HeyoCode](https://github.com/HeyoCode))
- **Repository**: [https://github.com/HeyoCode/HeyoSync](https://github.com/HeyoCode/HeyoSync)
- **Releases**: [GitHub Releases](https://github.com/HeyoCode/HeyoSync/releases)
- **Issues & Feedback**: [GitHub Issues](https://github.com/HeyoCode/HeyoSync/issues)

If HeyoSync solved your wired/wireless LAN TV casting pain points, consider giving it a ⭐ **Star**!
