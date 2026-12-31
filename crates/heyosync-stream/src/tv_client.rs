//! HeyoSync V1 私有低延迟客户端（桌面端 -> HeyoSync TV：TCP 19840 控制信令 + TCP 19841 媒体帧流，50~150ms）

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use heyosync_codec::{
    build_annexb_sps_pps, inspect_h264_annexb, wrap_aac_adts, EncodedKind, EncodedPacket,
    VideoCodecConfig,
};
use heyosync_core::protocol::{MediaFrameHeader, StreamType, FLAG_CONFIG, FLAG_KEYFRAME};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::TcpStream;
use tokio::sync::{broadcast, Mutex};

pub const TV_CONTROL_PORT: u16 = 19840;
pub const TV_MEDIA_PORT: u16 = 19841;

#[derive(Debug, Error)]
pub enum TvClientError {
    #[error("无法连接 HeyoSync TV ({0})")]
    Connect(String),
    #[error("电视需要 4 位配对 PIN 验证")]
    PinRequired,
    #[error("PIN_WRONG:{0}")]
    PinWrong(String),
    #[error("电视端拒绝了本次连接请求")]
    AuthDenied,
    #[error("协议通信失败: {0}")]
    Protocol(String),
}

#[derive(Debug, Clone)]
pub struct TvHelloAck {
    pub device_name: String,
    pub app_version: String,
    pub version_code: u32,
    pub sdk_int: u32,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub max_blocks_per_sec: Option<u64>,
    pub audio_ext: Vec<String>,
}

/// 保持活跃的待配对 TCP 19840 会话：
/// 收到电视 `PIN_REQUIRED` 后绝不断开 TCP 连接，确保电视屏幕上的 4 位配对码稳定停留
pub struct PendingPinSession {
    pub tv_ip: Ipv4Addr,
    stream: TcpStream,
    created_at: Instant,
}

/// 遥控器侧轮询结果
pub enum RemotePinPoll {
    Waiting,
    Approved(Value),
    Denied,
}

impl PendingPinSession {
    pub fn is_expired(&self) -> bool {
        self.created_at.elapsed() >= Duration::from_secs(58)
    }

    pub async fn submit_pin(
        mut self,
        pin: &str,
    ) -> Result<TvStreamClient, (Option<Self>, TvClientError)> {
        if let Err(e) = write_json_frame(
            &mut self.stream,
            &json!({ "type": "PIN_VERIFY", "pin": pin.trim() }),
        )
        .await
        {
            return Err((None, e));
        }

        let resp = match tokio::time::timeout(
            Duration::from_secs(6),
            read_json_frame(&mut self.stream),
        )
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return Err((None, e)),
            Err(_) => {
                return Err((
                    Some(self),
                    TvClientError::PinWrong("等待电视校验超时，请核对 4 位配对码后重试".into()),
                ))
            }
        };

        match resp.get("type").and_then(Value::as_str) {
            Some("HELLO_ACK") => Ok(TvStreamClient::from_authed_stream(
                self.tv_ip,
                self.stream,
                &resp,
            )),
            Some("PIN_ERROR") => {
                let msg = resp
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("配对码错误，请核对电视屏幕上的 4 位数字")
                    .to_string();
                Err((Some(self), TvClientError::PinWrong(msg)))
            }
            _ => Err((None, TvClientError::AuthDenied)),
        }
    }

    pub async fn poll_remote_approval(&mut self) -> RemotePinPoll {
        let mut peek = [0u8; 4];
        match tokio::time::timeout(Duration::from_millis(80), self.stream.peek(&mut peek)).await {
            Err(_) => RemotePinPoll::Waiting,
            Ok(Ok(0)) | Ok(Err(_)) => RemotePinPoll::Denied,
            Ok(Ok(_)) => match tokio::time::timeout(
                Duration::from_secs(2),
                read_json_frame(&mut self.stream),
            )
            .await
            {
                Ok(Ok(msg)) => match msg.get("type").and_then(Value::as_str) {
                    Some("HELLO_ACK") => RemotePinPoll::Approved(msg),
                    Some("AUTH_DENIED") => RemotePinPoll::Denied,
                    _ => RemotePinPoll::Waiting,
                },
                _ => RemotePinPoll::Denied,
            },
        }
    }

    pub fn into_client(self, hello_ack_msg: &Value) -> TvStreamClient {
        TvStreamClient::from_authed_stream(self.tv_ip, self.stream, hello_ack_msg)
    }
}

pub enum TvConnectOutcome {
    Connected(TvStreamClient),
    PinPending(PendingPinSession),
}

/// 已建立信任握手的 HeyoSync TV 控制与低延迟媒体客户端
pub struct TvStreamClient {
    tv_ip: Ipv4Addr,
    ctrl_writer: Arc<Mutex<OwnedWriteHalf>>,
    pub hello_ack: TvHelloAck,
    rtt_ms: Arc<AtomicU32>,
    closed: Arc<AtomicBool>,
    media_stop: Arc<AtomicBool>,
    stream_ready_flag: Arc<AtomicBool>,
    send_congested: Arc<AtomicBool>,
    pending_seek_delta_sec: Arc<AtomicI64>,
    latest_telemetry: Arc<Mutex<Option<Value>>>,
}

impl TvStreamClient {
    pub async fn begin_connect(
        tv_ip: Ipv4Addr,
        client_id: &str,
        client_name: &str,
        pubkey_fp: &str,
        lang: &str,
    ) -> Result<TvConnectOutcome, TvClientError> {
        let addr = SocketAddr::from((tv_ip, TV_CONTROL_PORT));
        let mut stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(addr))
            .await
            .map_err(|_| TvClientError::Connect(format!("{addr} 连接超时")))?
            .map_err(|e| TvClientError::Connect(e.to_string()))?;
        let _ = stream.set_nodelay(true);

        write_json_frame(
            &mut stream,
            &json!({
                "type": "HELLO",
                "protocol": 1,
                "client_id": client_id,
                "client_name": client_name,
                "pubkey_fp": pubkey_fp,
                "lang": lang
            }),
        )
        .await?;

        let resp = tokio::time::timeout(Duration::from_secs(5), read_json_frame(&mut stream))
            .await
            .map_err(|_| TvClientError::Protocol("等待电视握手响应超时".into()))??;

        match resp.get("type").and_then(Value::as_str) {
            Some("HELLO_ACK") => Ok(TvConnectOutcome::Connected(Self::from_authed_stream(
                tv_ip, stream, &resp,
            ))),
            Some("PIN_REQUIRED") => Ok(TvConnectOutcome::PinPending(PendingPinSession {
                tv_ip,
                stream,
                created_at: Instant::now(),
            })),
            _ => Err(TvClientError::AuthDenied),
        }
    }

    pub async fn connect(
        tv_ip: Ipv4Addr,
        client_id: &str,
        client_name: &str,
        pubkey_fp: &str,
        lang: &str,
        pin_opt: Option<&str>,
    ) -> Result<Self, TvClientError> {
        match Self::begin_connect(tv_ip, client_id, client_name, pubkey_fp, lang).await? {
            TvConnectOutcome::Connected(c) => Ok(c),
            TvConnectOutcome::PinPending(pending) => {
                if let Some(pin) = pin_opt {
                    pending.submit_pin(pin).await.map_err(|(_, e)| e)
                } else {
                    Err(TvClientError::PinRequired)
                }
            }
        }
    }

    fn from_authed_stream(tv_ip: Ipv4Addr, stream: TcpStream, resp: &Value) -> Self {
        let app_version = resp
            .get("app_version")
            .and_then(Value::as_str)
            .unwrap_or("0.1.0")
            .to_string();
        let version_code = resp
            .get("version_code")
            .and_then(Value::as_u64)
            .map(|v| v as u32)
            .unwrap_or(1);
        let sdk_int = resp
            .get("sdk_int")
            .and_then(Value::as_u64)
            .map(|v| v as u32)
            .unwrap_or(0);
        let max_width = resp
            .get("max_width")
            .and_then(Value::as_u64)
            .map(|v| v as u32)
            .filter(|&w| w >= 1280);
        let max_height = resp
            .get("max_height")
            .and_then(Value::as_u64)
            .map(|v| v as u32)
            .filter(|&h| h >= 720);
        let max_blocks_per_sec = resp
            .get("max_blocks_per_sec")
            .and_then(Value::as_u64)
            .filter(|&b| b >= 100_000);

        let hello_ack = TvHelloAck {
            device_name: resp
                .get("device_name")
                .and_then(Value::as_str)
                .unwrap_or("HeyoSync TV")
                .to_string(),
            app_version,
            version_code,
            sdk_int,
            max_width,
            max_height,
            max_blocks_per_sec,
            audio_ext: resp
                .get("audio_ext")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        };

        let (mut reader, writer) = stream.into_split();
        let ctrl_writer = Arc::new(Mutex::new(writer));
        let rtt_ms = Arc::new(AtomicU32::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let stream_ready_flag = Arc::new(AtomicBool::new(false));
        let send_congested = Arc::new(AtomicBool::new(false));
        let pending_seek_delta_sec = Arc::new(AtomicI64::new(0));
        let latest_telemetry: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

        // 后台读取 CLOCK_PONG、TELEMETRY、STREAM_READY（Surface 就绪请求关键帧）与 MEDIA_SEEK_REQ（遥控器快进转码流）
        let rtt_clone = rtt_ms.clone();
        let closed_clone = closed.clone();
        let ready_clone = stream_ready_flag.clone();
        let seek_clone = pending_seek_delta_sec.clone();
        let tel_clone = latest_telemetry.clone();
        let start_epoch = Instant::now();
        tokio::spawn(async move {
            while !closed_clone.load(Ordering::Relaxed) {
                match read_json_frame(&mut reader).await {
                    Ok(msg) => match msg.get("type").and_then(Value::as_str) {
                        Some("CLOCK_PONG") => {
                            if let Some(t0) = msg.get("t0_us").and_then(Value::as_u64) {
                                let now_us = start_epoch.elapsed().as_micros() as u64;
                                let rtt = now_us.saturating_sub(t0) / 1000;
                                rtt_clone.store((rtt as u32).max(1), Ordering::Relaxed);
                            }
                        }
                        Some("STREAM_READY") => {
                            ready_clone.store(true, Ordering::Relaxed);
                        }
                        Some("MEDIA_SEEK_REQ") => {
                            if let Some(delta) = msg.get("delta_sec").and_then(Value::as_i64) {
                                seek_clone.fetch_add(delta, Ordering::Relaxed);
                            }
                        }
                        Some("TELEMETRY") => {
                            *tel_clone.lock().await = Some(msg);
                        }
                        _ => {}
                    },
                    Err(_) => {
                        closed_clone.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        });

        // 每 2 秒发送一次 CLOCK_PING 测量局域网真实 RTT
        let ping_writer = ctrl_writer.clone();
        let ping_closed = closed.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            loop {
                interval.tick().await;
                if ping_closed.load(Ordering::Relaxed) {
                    break;
                }
                let t0_us = start_epoch.elapsed().as_micros() as u64;
                let mut w = ping_writer.lock().await;
                if write_json_frame(&mut *w, &json!({ "type": "CLOCK_PING", "t0_us": t0_us }))
                    .await
                    .is_err()
                {
                    ping_closed.store(true, Ordering::Relaxed);
                    break;
                }
            }
        });

        Self {
            tv_ip,
            ctrl_writer,
            hello_ack,
            rtt_ms,
            closed,
            media_stop: Arc::new(AtomicBool::new(false)),
            stream_ready_flag,
            send_congested,
            pending_seek_delta_sec,
            latest_telemetry,
        }
    }

    pub fn rtt_ms(&self) -> u32 {
        self.rtt_ms.load(Ordering::Relaxed)
    }

    /// 消费电视端 `SurfaceView` 创建/恢复后回发的 `STREAM_READY` 请求，触发编码器立刻补发全新 IDR
    pub fn take_stream_ready(&self) -> bool {
        self.stream_ready_flag.swap(false, Ordering::Relaxed)
    }

    /// 消费 TCP 19841 媒体发送通道真实发生过的阻塞或广播落后标志（用于精准拥塞流控）
    pub fn take_send_congested(&self) -> bool {
        self.send_congested.swap(false, Ordering::Relaxed)
    }

    /// 消费电视端遥控器在兼容转码模式下发来的相对快进/快退秒数请求
    pub fn take_pending_seek_delta(&self) -> i64 {
        self.pending_seek_delta_sec.swap(0, Ordering::Relaxed)
    }

    pub async fn latest_telemetry(&self) -> Option<Value> {
        self.latest_telemetry.lock().await.clone()
    }

    /// 启动 TCP 19841 超低延迟实时画面与音频推送：
    /// - `STREAM_START` 直接携带真实 Base64 `sps_b64` / `pps_b64` 供电视端预填 `csd-0` / `csd-1`；
    /// - 关键帧严格先发独立纯 `SPS+PPS`（仅 `FLAG_CONFIG`），再发 IDR 图像帧（仅 `FLAG_KEYFRAME`），根治老电视 OMX 吞关键帧黑屏！
    pub async fn start_live_stream(
        &self,
        width: u32,
        height: u32,
        fps: u32,
        codec_cfg: Option<&VideoCodecConfig>,
        initial_idr: Option<Arc<EncodedPacket>>,
        packet_rx: broadcast::Receiver<Arc<EncodedPacket>>,
    ) -> Result<(), TvClientError> {
        self.start_live_stream_on_port(
            TV_MEDIA_PORT,
            width,
            height,
            fps,
            codec_cfg,
            initial_idr,
            packet_rx,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_live_stream_on_port(
        &self,
        media_port: u16,
        width: u32,
        height: u32,
        fps: u32,
        codec_cfg: Option<&VideoCodecConfig>,
        initial_idr: Option<Arc<EncodedPacket>>,
        mut packet_rx: broadcast::Receiver<Arc<EncodedPacket>>,
    ) -> Result<(), TvClientError> {
        let media_addr = SocketAddr::from((self.tv_ip, media_port));
        let mut media_stream =
            tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(media_addr))
                .await
                .map_err(|_| TvClientError::Connect(format!("连接媒体端口 {media_port} 超时")))?
                .map_err(|e| TvClientError::Connect(e.to_string()))?;
        let _ = media_stream.set_nodelay(true);

        let mut start_msg = json!({
            "type": "STREAM_START",
            "video": "h264",
            "width": width,
            "height": height,
            "fps": fps,
            "audio": "aac",
            "sample_rate": 48000,
            "channels": 2
        });
        if let Some(cfg) = codec_cfg {
            if !cfg.sps.is_empty() && !cfg.pps.is_empty() {
                start_msg["sps_b64"] = Value::String(B64.encode(&cfg.sps));
                start_msg["pps_b64"] = Value::String(B64.encode(&cfg.pps));
            }
        }

        {
            let mut w = self.ctrl_writer.lock().await;
            write_json_frame(&mut *w, &start_msg).await?;
        }

        let fallback_cfg_nal = codec_cfg
            .filter(|c| !c.sps.is_empty() && !c.pps.is_empty())
            .map(|c| build_annexb_sps_pps(&c.sps, &c.pps));

        let stop_flag = self.media_stop.clone();
        let closed_flag = self.closed.clone();
        let congested_flag = self.send_congested.clone();

        tokio::spawn(async move {
            let mut waiting_idr = true;
            let mut last_cfg_nal = fallback_cfg_nal;

            // 若桌面端预热已编出首帧 IDR，第一时间拆发纯配置帧 + 首帧 IDR
            if let Some(first_pkt) = initial_idr {
                if first_pkt.kind == EncodedKind::VideoH264 && first_pkt.is_keyframe {
                    if send_media_packet(
                        &mut media_stream,
                        &first_pkt,
                        &mut last_cfg_nal,
                        &congested_flag,
                    )
                    .await
                    .is_err()
                    {
                        return;
                    }
                    waiting_idr = false;
                }
            }

            while !stop_flag.load(Ordering::Relaxed) && !closed_flag.load(Ordering::Relaxed) {
                match packet_rx.recv().await {
                    Ok(pkt) => {
                        if waiting_idr {
                            if pkt.kind == EncodedKind::VideoH264 && pkt.is_keyframe {
                                waiting_idr = false;
                            } else {
                                continue;
                            }
                        }
                        if send_media_packet(
                            &mut media_stream,
                            &pkt,
                            &mut last_cfg_nal,
                            &congested_flag,
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // TCP 19841 真实发送滞后导致广播积压：标记真实网络拥塞并等待下一帧 IDR 同步
                        congested_flag.store(true, Ordering::Relaxed);
                        waiting_idr = true;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        Ok(())
    }

    pub async fn set_privacy_mask(&self, masked: bool) -> Result<(), TvClientError> {
        let mut w = self.ctrl_writer.lock().await;
        write_json_frame(
            &mut *w,
            &json!({ "type": "STREAM_PAUSE", "black_mask": masked }),
        )
        .await
    }

    /// 实时同步电脑端界面语言至电视端（不断流、不重启原地切换文案）
    pub async fn set_language(&self, lang: &str) -> Result<(), TvClientError> {
        let mut w = self.ctrl_writer.lock().await;
        write_json_frame(
            &mut *w,
            &json!({ "type": "SET_LANGUAGE", "lang": lang }),
        )
        .await
    }

    pub async fn push_direct_media(
        &self,
        url: &str,
        sub_url: Option<&str>,
        title: &str,
    ) -> Result<(), TvClientError> {
        let mut w = self.ctrl_writer.lock().await;
        write_json_frame(
            &mut *w,
            &json!({
                "type": "MEDIA_PUSH",
                "url": url,
                "sub_url": sub_url,
                "title": title
            }),
        )
        .await
    }

    pub async fn send_media_cmd(
        &self,
        action: &str,
        value: Option<String>,
    ) -> Result<(), TvClientError> {
        let mut w = self.ctrl_writer.lock().await;
        write_json_frame(
            &mut *w,
            &json!({
                "type": "MEDIA_CMD",
                "action": action,
                "value": value
            }),
        )
        .await
    }

    pub async fn stop(&self) {
        self.media_stop.store(true, Ordering::SeqCst);
        self.closed.store(true, Ordering::SeqCst);
        let mut w = self.ctrl_writer.lock().await;
        let _ = write_json_frame(&mut *w, &json!({ "type": "STREAM_STOP" })).await;
    }
}

/// 发送单个编码数据包到 TCP 19841：
/// 关键帧严格拆分为「独立纯 SPS+PPS (`FLAG_CONFIG`)」+「IDR 图像帧 (`FLAG_KEYFRAME`)」两帧发送
async fn send_media_packet(
    media_stream: &mut TcpStream,
    pkt: &EncodedPacket,
    last_cfg_nal: &mut Option<Vec<u8>>,
    congested_flag: &AtomicBool,
) -> std::io::Result<()> {
    let t0 = Instant::now();
    match pkt.kind {
        EncodedKind::VideoH264 => {
            if pkt.is_keyframe {
                let (sps, pps, _) = inspect_h264_annexb(&pkt.data);
                if let (Some(s), Some(p)) = (sps, pps) {
                    *last_cfg_nal = Some(build_annexb_sps_pps(&s, &p));
                }
                if let Some(ref cfg_bytes) = *last_cfg_nal {
                    let cfg_hdr = MediaFrameHeader {
                        stream_type: StreamType::H264AnnexB,
                        flags: FLAG_CONFIG,
                        pts_us: pkt.pts_us,
                        payload_len: cfg_bytes.len() as u32,
                    };
                    media_stream.write_all(&cfg_hdr.encode()).await?;
                    media_stream.write_all(cfg_bytes).await?;
                }
                let idr_hdr = MediaFrameHeader {
                    stream_type: StreamType::H264AnnexB,
                    flags: FLAG_KEYFRAME,
                    pts_us: pkt.pts_us,
                    payload_len: pkt.data.len() as u32,
                };
                media_stream.write_all(&idr_hdr.encode()).await?;
                media_stream.write_all(&pkt.data).await?;
            } else {
                let hdr = MediaFrameHeader {
                    stream_type: StreamType::H264AnnexB,
                    flags: 0,
                    pts_us: pkt.pts_us,
                    payload_len: pkt.data.len() as u32,
                };
                media_stream.write_all(&hdr.encode()).await?;
                media_stream.write_all(&pkt.data).await?;
            }
        }
        EncodedKind::AudioAac => {
            let adts = wrap_aac_adts(&pkt.data, 48_000, 2);
            let hdr = MediaFrameHeader {
                stream_type: StreamType::AacAdts,
                flags: 0,
                pts_us: pkt.pts_us,
                payload_len: adts.len() as u32,
            };
            media_stream.write_all(&hdr.encode()).await?;
            media_stream.write_all(&adts).await?;
        }
    }

    // 单帧 TCP 发送阻塞超过 100ms 才标记网络发送拥塞
    if t0.elapsed() >= Duration::from_millis(100) {
        congested_flag.store(true, Ordering::Relaxed);
    }
    Ok(())
}

async fn write_json_frame<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    val: &Value,
) -> Result<(), TvClientError> {
    let bytes = serde_json::to_vec(val).map_err(|e| TvClientError::Protocol(e.to_string()))?;
    let len = (bytes.len() as u32).to_be_bytes();
    w.write_all(&len)
        .await
        .map_err(|e| TvClientError::Protocol(e.to_string()))?;
    w.write_all(&bytes)
        .await
        .map_err(|e| TvClientError::Protocol(e.to_string()))?;
    w.flush()
        .await
        .map_err(|e| TvClientError::Protocol(e.to_string()))?;
    Ok(())
}

async fn read_json_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Value, TvClientError> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)
        .await
        .map_err(|e| TvClientError::Protocol(e.to_string()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > 64 * 1024 {
        return Err(TvClientError::Protocol(format!("信令帧长度非法: {len}")));
    }
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)
        .await
        .map_err(|e| TvClientError::Protocol(e.to_string()))?;
    serde_json::from_slice(&data).map_err(|e| TvClientError::Protocol(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn pending_pin_session_keeps_socket_open_through_wrong_retry_and_success() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let hello = read_json_frame(&mut sock).await.unwrap();
            assert_eq!(hello["type"], "HELLO");
            write_json_frame(&mut sock, &json!({ "type": "PIN_REQUIRED", "expires_sec": 60 }))
                .await
                .unwrap();

            let wrong = read_json_frame(&mut sock).await.unwrap();
            assert_eq!(wrong["type"], "PIN_VERIFY");
            assert_eq!(wrong["pin"], "0000");
            write_json_frame(
                &mut sock,
                &json!({ "type": "PIN_ERROR", "message": "配对码错误" }),
            )
            .await
            .unwrap();

            let ok = read_json_frame(&mut sock).await.unwrap();
            assert_eq!(ok["type"], "PIN_VERIFY");
            assert_eq!(ok["pin"], "4829");
            write_json_frame(
                &mut sock,
                &json!({
                    "type": "HELLO_ACK",
                    "device_name": "客厅小米电视",
                    "app_version": "0.1.3",
                    "version_code": 4,
                    "sdk_int": 22,
                    "audio_ext": ["aac"]
                }),
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut pending = PendingPinSession {
            tv_ip: Ipv4Addr::LOCALHOST,
            stream,
            created_at: Instant::now(),
        };
        write_json_frame(
            &mut pending.stream,
            &json!({ "type": "HELLO", "protocol": 1 }),
        )
        .await
        .unwrap();
        let first = read_json_frame(&mut pending.stream).await.unwrap();
        assert_eq!(first["type"], "PIN_REQUIRED");

        assert!(matches!(
            pending.poll_remote_approval().await,
            RemotePinPoll::Waiting
        ));

        let (kept, err) = match pending.submit_pin("0000").await {
            Err(pair) => pair,
            Ok(_) => panic!("错误 PIN 不应通过"),
        };
        assert!(matches!(err, TvClientError::PinWrong(_)));
        let pending2 = kept.expect("输错 PIN 后必须保持原 TCP 连接不断开");

        let client = match pending2.submit_pin("4829").await {
            Ok(c) => c,
            Err((_, e)) => panic!("正确 PIN 验证失败: {e}"),
        };
        assert_eq!(client.hello_ack.device_name, "客厅小米电视");
        assert_eq!(client.hello_ack.version_code, 4);
        assert_eq!(client.hello_ack.sdk_int, 22);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn pending_pin_session_detects_remote_tv_approval() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_json_frame(&mut sock).await.unwrap();
            write_json_frame(&mut sock, &json!({ "type": "PIN_REQUIRED", "expires_sec": 60 }))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(120)).await;
            write_json_frame(
                &mut sock,
                &json!({ "type": "HELLO_ACK", "device_name": "客厅小米电视", "app_version": "0.1.3", "version_code": 4 }),
            )
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut pending = PendingPinSession {
            tv_ip: Ipv4Addr::LOCALHOST,
            stream,
            created_at: Instant::now(),
        };
        write_json_frame(
            &mut pending.stream,
            &json!({ "type": "HELLO", "protocol": 1 }),
        )
        .await
        .unwrap();
        let _ = read_json_frame(&mut pending.stream).await.unwrap();

        let mut ack = None;
        for _ in 0..8 {
            match pending.poll_remote_approval().await {
                RemotePinPoll::Approved(v) => {
                    ack = Some(v);
                    break;
                }
                RemotePinPoll::Waiting => continue,
                RemotePinPoll::Denied => panic!("不应拒绝"),
            }
        }
        let client = pending.into_client(&ack.expect("应收到电视遥控器放行的 HELLO_ACK"));
        assert_eq!(client.hello_ack.device_name, "客厅小米电视");
        assert_eq!(client.hello_ack.version_code, 4);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn live_stream_splits_pure_config_before_pure_keyframe_and_handles_ready_and_seek() {
        let ctrl_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let media_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let ctrl_addr = ctrl_listener.local_addr().unwrap();
        let media_port = media_listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (mut ctrl, _) = ctrl_listener.accept().await.unwrap();
            let (mut media, _) = media_listener.accept().await.unwrap();

            let start_msg = read_json_frame(&mut ctrl).await.unwrap();
            assert_eq!(start_msg["type"], "STREAM_START");
            assert!(start_msg["sps_b64"].as_str().is_some_and(|s| !s.is_empty()));
            assert!(start_msg["pps_b64"].as_str().is_some_and(|s| !s.is_empty()));

            // 第 1 帧必须是纯 FLAG_CONFIG（严禁带 FLAG_KEYFRAME）
            let mut hdr1 = [0u8; 20];
            media.read_exact(&mut hdr1).await.unwrap();
            let h1 = MediaFrameHeader::decode(&hdr1).unwrap();
            assert_eq!(h1.flags, FLAG_CONFIG);
            let mut body1 = vec![0u8; h1.payload_len as usize];
            media.read_exact(&mut body1).await.unwrap();
            let (_, _, has_idr1) = inspect_h264_annexb(&body1);
            assert!(!has_idr1, "纯配置包严禁混带 IDR 图像数据");

            // 第 2 帧必须是纯 FLAG_KEYFRAME（严禁混带 FLAG_CONFIG）
            let mut hdr2 = [0u8; 20];
            media.read_exact(&mut hdr2).await.unwrap();
            let h2 = MediaFrameHeader::decode(&hdr2).unwrap();
            assert_eq!(h2.flags, FLAG_KEYFRAME);
            let mut body2 = vec![0u8; h2.payload_len as usize];
            media.read_exact(&mut body2).await.unwrap();
            let (_, _, has_idr2) = inspect_h264_annexb(&body2);
            assert!(has_idr2, "关键帧包必须包含真实 IDR 数据");

            // 回发 STREAM_READY 与 MEDIA_SEEK_REQ
            write_json_frame(&mut ctrl, &json!({ "type": "STREAM_READY" }))
                .await
                .unwrap();
            write_json_frame(&mut ctrl, &json!({ "type": "MEDIA_SEEK_REQ", "delta_sec": 15 }))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;
        });

        let ctrl_cli = TcpStream::connect(ctrl_addr).await.unwrap();
        let ack = json!({
            "type": "HELLO_ACK",
            "device_name": "小米电视",
            "app_version": "0.1.3",
            "version_code": 4,
            "sdk_int": 22
        });
        let client = TvStreamClient::from_authed_stream(Ipv4Addr::LOCALHOST, ctrl_cli, &ack);

        let sps = vec![0x67, 0x4D, 0x00, 0x29];
        let pps = vec![0x68, 0xEE, 0x3C, 0x80];
        let cfg = VideoCodecConfig {
            width: 1920,
            height: 1080,
            fps: 30,
            sps: sps.clone(),
            pps: pps.clone(),
        };

        let mut idr_bytes = build_annexb_sps_pps(&sps, &pps);
        idr_bytes.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]);
        let first_idr = Arc::new(EncodedPacket {
            kind: EncodedKind::VideoH264,
            pts_us: 0,
            duration_us: 33_333,
            is_keyframe: true,
            data: idr_bytes,
        });

        let (_tx, rx) = broadcast::channel(16);
        client
            .start_live_stream_on_port(media_port, 1920, 1080, 30, Some(&cfg), Some(first_idr), rx)
            .await
            .unwrap();

        server.await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(client.take_stream_ready());
        assert_eq!(client.take_pending_seek_delta(), 15);
    }

    #[tokio::test]
    async fn set_language_sends_realtime_control_frame() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let msg = read_json_frame(&mut sock).await.unwrap();
            assert_eq!(msg["type"], "SET_LANGUAGE");
            assert_eq!(msg["lang"], "en");
        });

        let sock = TcpStream::connect(addr).await.unwrap();
        let ack = json!({ "type": "HELLO_ACK", "device_name": "TV", "app_version": "0.1.5", "version_code": 6 });
        let client = TvStreamClient::from_authed_stream(Ipv4Addr::LOCALHOST, sock, &ack);
        client.set_language("en").await.unwrap();
        server.await.unwrap();
    }
}
