# HeyoSync V1 私有低延迟与直推协同协议规范

- **协议版本**：`1`（能力协商向下兼容全版本接收端）
- **服务发现**：mDNS `_heyosync._tcp.local.` + 局域网 UDP 广播（端口 `19839`）
- **控制信道**：TCP 端口 `19840`
- **媒体信道**：TCP 端口 `19841`（强制 `TCP_NODELAY = true` + `2 MB` 收发套接字窗口，仅接受已通过控制信道鉴权的客户端 IP）

---

## 1. 控制信道帧格式（TCP `19840`）

每条消息采用 **4 字节无符号大端长度头 + UTF-8 JSON 负载**（单帧上限 `64 KB`）：

```text
+------------------+----------------------------------+
| length (u32 BE)  | UTF-8 JSON Payload (length bytes)|
+------------------+----------------------------------+
```

### 1.1 握手、4 位 PIN 信任白名单与音视频硬解能力协商

1. 发送端连接后在 `8s` 握手窗口内发送 `HELLO`（携带 `lang` 让电视端自动跟随电脑端语言，首次 PIN 配对弹窗也立即同步生效；未通过鉴权前绝不中断当前正在播放的受信会话）：
   ```json
   {
     "type": "HELLO",
     "protocol": 1,
     "client_id": "pc-a1b2c3d4e5f60718",
     "client_name": "DESKTOP-WORKSTATION",
     "pubkey_fp": "sha256-hex",
     "lang": "zh-CN"
   }
   ```
2. 若接收端开启信任验证且 `client_id + pubkey_fp` 不在白名单中，电视端弹出 4 位随机 PIN 与遥控器确认框，并返回：
   ```json
   { "type": "PIN_REQUIRED", "expires_sec": 60 }
   ```
   用户可在电脑输入 4 位 PIN（发送 `PIN_VERIFY`；输错返回 `PIN_ERROR` 且保持同一 TCP 连接不换码；遥控器拒绝返回 `AUTH_DENIED`）或直接用遥控器点击“允许并永久信任”，通过后写入白名单并返回 `HELLO_ACK`：
   ```json
   {
     "type": "HELLO_ACK",
     "device_name": "客厅 小米电视 4",
     "app_version": "0.1.7",
     "version_code": 8,
     "sdk_int": 28,
     "max_width": 3840,
     "max_height": 2160,
     "max_blocks_per_sec": 972000,
     "hevc_max_width": 3840,
     "hevc_max_height": 2160,
     "hevc_max_blocks_per_sec": 1944000,
     "video_codecs": ["h264", "hevc"],
     "audio_ext": ["lpcm", "aac", "mp3", "pcm", "flac"]
   }
   ```
   - **向下兼容约定**：若接收端为老款 Android 5.0+ 电视无硬件 HEVC（或旧版 TV APK），`video_codecs` 仅含 `["h264"]`、`audio_ext` 不含 `"lpcm"`，发送端自动 100% 回退 `H.264 High Profile + 192kbps AAC-LC`。

### 1.2 会话控制指令

- `STREAM_START`：
  ```json
  {
    "type": "STREAM_START",
    "video": "hevc|h264",
    "width": 3840,
    "height": 2160,
    "fps": 60,
    "audio": "lpcm|aac",
    "sample_rate": 48000,
    "channels": 2,
    "vps_b64": "...",
    "sps_b64": "...",
    "pps_b64": "..."
  }
  ```
- `STREAM_READY`（TV 端 `SurfaceView` 就绪、恢复或硬解自愈重建后上行，请求发送端立即补发 IDR/IRAP 关键帧）：`{ "type": "STREAM_READY" }`
- `STREAM_PAUSE`：`{ "type": "STREAM_PAUSE", "black_mask": true }`
- `STREAM_STOP`：`{ "type": "STREAM_STOP" }`
- `MEDIA_PUSH`：`{ "type": "MEDIA_PUSH", "url": "http://192.168.1.10:19850/media/<token>/video.mkv", "sub_url": "http://192.168.1.10:19850/media/<token>/sub.ass", "title": "Movie" }`
- `MEDIA_CMD`：`{ "type": "MEDIA_CMD", "action": "play|pause|toggle|seek|volume|audio_track|sub_track|speed|stop", "value": "..." }`
- `MEDIA_SEEK_REQ`（TV 遥控器在无固定时长的实时兼容转码流下上行相对快进/后退请求）：`{ "type": "MEDIA_SEEK_REQ", "delta_sec": 15 }`
- `SET_LANGUAGE`（电脑端切换界面语言时实时同步电视端，不断流原地刷新）：`{ "type": "SET_LANGUAGE", "lang": "zh-CN|en" }`
- `CLOCK_PING` / `CLOCK_PONG`（每 `2s`）：`{ "type": "CLOCK_PING", "t0_us": 123456789 }` → `{ "type": "CLOCK_PONG", "t0_us": 123456789, "tv_us": 987654321 }`
- `TELEMETRY`（TV 端每 `1s` 上报实时解码或直推播放器状态）：
  ```json
  {
    "type": "TELEMETRY",
    "decode_fps": 60,
    "dropped": 0,
    "position_ms": 125000,
    "duration_ms": 7420000,
    "buffered_pct": 18,
    "playing": true,
    "playback_state": "PLAYING",
    "player_error": null
  }
  ```

---

## 2. 媒体信道帧格式（TCP `19841`）

每帧固定 **20 字节定长大端二进制头 + 原始媒体负载**（关键帧严格拆分为独立 `FLAG_CONFIG` 纯配置帧 + `FLAG_KEYFRAME` 图像关键帧）：

| 偏移 | 字节 | 字段 | 说明 |
|---|---|---|---|
| `0..4` | 4 | `magic` | `0x48 0x59 0x53 0x43` (`"HYSC"`) |
| `4` | 1 | `stream_type` | `1 = H.264 Annex-B`，`2 = AAC ADTS`，`3 = HEVC Annex-B`，`4 = 48kHz 16-bit S16LE LPCM` |
| `5` | 1 | `flags` | `bit0 = KEYFRAME (IDR/IRAP)`，`bit1 = CONFIG (VPS/SPS/PPS)`，`bit2 = DISCONTINUITY` |
| `6..8` | 2 | `reserved` | `0x00 0x00` 保留对齐 |
| `8..16` | 8 | `pts_us` | `u64` 大端单调微秒时间戳 |
| `16..20` | 4 | `payload_len` | `u32` 大端负载字节长度（非空，范围 `1..=4 MB`） |
| `20..` | `payload_len` | `payload` | 编码视频裸帧 / ADTS 音频帧 / 10ms 无损 S16LE LPCM 块 |

## 3. 双环拥塞流控、静态 VFR 与唇音同步约定

- **双环梯度拥塞流控**：发送端每 `250 ms` 融合 `min_rtt_ms` 队列膨胀梯度、TCP `19841` 写阻塞耗时与电视 `dropped` 增量。轻度无线缓冲膨胀平滑微调码率 `-15%` 且不强制发送 IDR（彻底根治弱网 IDR 风暴卡顿）；仅真实丢帧时下调 `-25%` 并请求 IDR 修复参考链；网络连续平稳 `3 s` 后每 `2 s` 快速回升 `+20%`。
- **DWM 脏帧感知 VFR**：桌面静止无像素更新时自动收敛至 `4 fps` 低功耗保活心跳（省流 `95%+`），一旦画面变化下一帧 `0 ms` 满血恢复 `60 fps`。
- **±25ms 唇音锁相**：TV 端 `LowLatencyAudioPlayer` 实时对比音频帧 `pts_us` 与 `LowLatencyVideoDecoder.latestRenderedPtsUs`，若滞后 `> 85 ms` 自动淘汰旧块并施加 `96` 采样点线性交叉淡变无爆音追帧。
