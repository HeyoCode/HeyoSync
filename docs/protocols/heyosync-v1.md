# HeyoSync V1 私有低延迟与直推协同协议规范

- **协议版本**：`1`
- **服务发现**：mDNS `_heyosync._tcp.local.` + 局域网 UDP 广播（端口 `19839`）
- **控制信道**：TCP 端口 `19840`
- **媒体信道**：TCP 端口 `19841`（强制 `TCP_NODELAY = true`）

---

## 1. 控制信道帧格式（TCP `19840`）

每条消息采用 **4 字节无符号大端长度头 + UTF-8 JSON 负载**（单帧上限 `64 KB`）：

```text
+------------------+----------------------------------+
| length (u32 BE)  | UTF-8 JSON Payload (length bytes)|
+------------------+----------------------------------+
```

### 1.1 握手与首次 4 位 PIN 信任白名单

1. 发送端连接后发送 `HELLO`（可选携带 `lang` 让电视端自动跟随电脑端语言，连首次 PIN 配对弹窗也同步生效）：
   ```json
   {
     "type": "HELLO",
     "protocol": 1,
     "client_id": "uuid-v4",
     "client_name": "DESKTOP-WORKSTATION",
     "pubkey_fp": "sha256-hex",
     "lang": "zh-CN"
   }
   ```
2. 若接收端开启信任验证且 `client_id + pubkey_fp` 不在白名单中，电视端弹出 4 位随机 PIN 与遥控器确认框，并返回：
   ```json
   { "type": "PIN_REQUIRED", "expires_sec": 60 }
   ```
   用户可在电脑输入 4 位 PIN（发送 `PIN_VERIFY`；输错返回 `PIN_ERROR`，拒绝返回 `AUTH_DENIED`）或直接用遥控器点击“允许并永久信任”，通过后写入白名单并返回 `HELLO_ACK`：
   ```json
   {
     "type": "HELLO_ACK",
     "device_name": "客厅 小米电视 4",
     "app_version": "0.1.5",
     "version_code": 6,
     "sdk_int": 23,
     "max_width": 3840,
     "max_height": 2160,
     "max_blocks_per_sec": 972000,
     "video_codecs": ["h264"],
     "audio_ext": ["aac", "mp3", "pcm"]
   }
   ```

### 1.2 会话控制指令

- `STREAM_START`：`{ "type": "STREAM_START", "video": "h264", "width": 2560, "height": 1440, "fps": 30, "audio": "aac", "sample_rate": 48000, "channels": 2, "sps_b64": "...", "pps_b64": "..." }`
- `STREAM_READY`（TV 端 Surface 就绪或恢复后上行，请求立即补发 IDR）：`{ "type": "STREAM_READY" }`
- `STREAM_PAUSE`：`{ "type": "STREAM_PAUSE", "black_mask": true }`
- `STREAM_STOP`：`{ "type": "STREAM_STOP" }`
- `MEDIA_PUSH`：`{ "type": "MEDIA_PUSH", "url": "http://192.168.1.10:19850/media/<token>/movie.mkv", "sub_url": "http://192.168.1.10:19850/media/<token>/sub.ass", "title": "Movie" }`
- `MEDIA_CMD`：`{ "type": "MEDIA_CMD", "action": "play|pause|seek|volume|audio_track|sub_track|speed", "value": "..." }`
- `MEDIA_SEEK_REQ`（TV 遥控器在转码流下上行快进/后退请求）：`{ "type": "MEDIA_SEEK_REQ", "delta_sec": 15 }`
- `SET_LANGUAGE`（电脑端切换界面语言时实时同步电视端，不断流原地刷新）：`{ "type": "SET_LANGUAGE", "lang": "zh-CN|en" }`
- `CLOCK_PING` / `CLOCK_PONG`（每 `2s`）：`{ "type": "CLOCK_PING", "t0_us": 123456789 }` → `{ "type": "CLOCK_PONG", "t0_us": 123456789, "tv_us": 987654321 }`
- `TELEMETRY`（TV 端每 `1s` 上报）：`{ "type": "TELEMETRY", "decode_fps": 60.0, "dropped": 0, "buffer_ms": 24, "position_ms": 0, "duration_ms": 0, "audio_tracks": [], "sub_tracks": [] }`

---

## 2. 媒体信道帧格式（TCP `19841`）

每帧固定 **20 字节二进制头 + 原始媒体负载**：

| 偏移 | 字节 | 字段 | 说明 |
|---|---|---|---|
| `0..4` | 4 | `magic` | ASCII `"HYSC"` (`0x48 0x59 0x53 0x43`) |
| `4` | 1 | `stream_type` | `1 = H.264 Annex-B`，`2 = AAC ADTS`，`3 = HEVC (V2 预留)` |
| `5` | 1 | `flags` | `bit0 = KEYFRAME (IDR)`，`bit1 = CONFIG (SPS/PPS)`，`bit2 = DISCONTINUITY` |
| `6..8` | 2 | `reserved` | 置 `0` |
| `8..16` | 8 | `pts_us` | `u64` 大端单调微秒时间戳 |
| `16..20` | 4 | `payload_len` | `u32` 大端负载字节长度（单帧上限 `4 MB`） |
| `20..` | `payload_len` | `payload` | 编码裸帧数据 |

## 3. 拥塞与断线重连约定

- 发送端维护上限 `300 ms` 的有界发送队列；队列满时立即丢弃待发非关键 P 帧、触发编码器即时 IDR 并将码率阶梯下调 `25%`，连续平稳 `10 s` 后平滑回升。
- 任意一端连续 `3 s` 未收到心跳或数据即判定链路断开，发送端在 `15 s` 窗口内按 `0.5s / 1s / 2s / 4s` 指数退避自动重建连接并续播。
