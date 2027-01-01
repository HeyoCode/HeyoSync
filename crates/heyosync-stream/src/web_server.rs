//! 网页极速免装实时接收端服务器（Axum HTTP + WebSocket-fMP4，200~800ms 低延迟，一次性 Token + 同源校验）
//! - 单次 fMP4 封装共享广播：无论多少浏览器/平板同时观看，仅在 `viewers > 0` 时对每帧执行 1 次 AVCC/moof+mdat 打包并以零拷贝 `Bytes` 扇出；
//! - 每个接入套接字自动开启 `TCP_NODELAY` 与 `1 MB` 发送窗口，消除分片 Nagle 延迟。

use crate::fmp4_muxer::{build_init_segment, build_media_segment};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use heyosync_codec::{
    AudioCodecConfig, EncodedKind, EncodedPacket, VideoCodecConfig, VideoCodecKind,
};
use qrcode::render::svg;
use qrcode::QrCode;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

const WEB_RECEIVER_HTML: &str = include_str!("../assets/web-receiver.html");
const WEB_WS_SEND_BUF_BYTES: usize = 1024 * 1024; // 1 MB WebSocket 发送缓冲

struct TunedWebListener(TcpListener);

impl axum::serve::Listener for TunedWebListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    let sock_ref = socket2::SockRef::from(&stream);
                    let _ = sock_ref.set_send_buffer_size(WEB_WS_SEND_BUF_BYTES);
                    return (stream, addr);
                }
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> tokio::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

#[derive(Clone)]
struct SharedFmp4Segment {
    kind: EncodedKind,
    is_keyframe: bool,
    bytes: Bytes,
}

struct WebStreamInner {
    token: RwLock<String>,
    host_ip: Ipv4Addr,
    port: u16,
    video_cfg: RwLock<Option<VideoCodecConfig>>,
    audio_cfg: RwLock<Option<AudioCodecConfig>>,
    segment_tx: broadcast::Sender<SharedFmp4Segment>,
    viewers: AtomicU32,
    audio_viewers: AtomicU32,
    lagged: AtomicBool,
    closed: AtomicBool,
    on_viewer_joined: Box<dyn Fn() + Send + Sync>,
}

/// 观众连接 RAII 守卫：无论任何早退或异常断开路径均精确配对递减 viewers / audio_viewers
struct ViewerGuard {
    state: Arc<WebStreamInner>,
    counted_audio: bool,
}

impl ViewerGuard {
    fn enter(state: Arc<WebStreamInner>) -> Self {
        state.viewers.fetch_add(1, Ordering::Relaxed);
        Self {
            state,
            counted_audio: false,
        }
    }

    fn mark_audio_viewer(&mut self) {
        if !self.counted_audio {
            self.state.audio_viewers.fetch_add(1, Ordering::Relaxed);
            self.counted_audio = true;
        }
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.state.viewers.fetch_sub(1, Ordering::Relaxed);
        if self.counted_audio {
            self.state.audio_viewers.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// 网页极速免装接收端运行句柄（Drop 或 stop 时立即吊销 Token 并断开全部观众）
pub struct WebReceiverServer {
    inner: Arc<WebStreamInner>,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl WebReceiverServer {
    pub async fn start<F>(
        bind_ip: Ipv4Addr,
        port: u16,
        packet_tx: broadcast::Sender<Arc<EncodedPacket>>,
        on_viewer_joined: F,
    ) -> std::io::Result<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(SocketAddr::from((bind_ip, port))).await?;
        let actual_port = listener.local_addr()?.port();
        let token = generate_short_token();
        let (segment_tx, _) = broadcast::channel::<SharedFmp4Segment>(128);

        let inner = Arc::new(WebStreamInner {
            token: RwLock::new(token),
            host_ip: bind_ip,
            port: actual_port,
            video_cfg: RwLock::new(None),
            audio_cfg: RwLock::new(Some(AudioCodecConfig::aac_lc_48k_stereo())),
            segment_tx: segment_tx.clone(),
            viewers: AtomicU32::new(0),
            audio_viewers: AtomicU32::new(0),
            lagged: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            on_viewer_joined: Box::new(on_viewer_joined),
        });

        // 集中式按需单次 fMP4 复用协程：无观众时零 CPU 消耗并重置时间轴原点，有 N 个观众时仅封装 1 次并以 Bytes 零拷贝扇出
        let mux_inner = inner.clone();
        let mut pkt_rx = packet_tx.subscribe();
        tokio::spawn(async move {
            let mut seq_no: u32 = 1;
            let mut origin_pts_us: Option<u64> = None;
            loop {
                if mux_inner.closed.load(Ordering::Relaxed) {
                    break;
                }
                match pkt_rx.recv().await {
                    Ok(pkt) => {
                        if mux_inner.viewers.load(Ordering::Relaxed) == 0 {
                            origin_pts_us = None;
                            seq_no = 1;
                            continue;
                        }
                        // 网页 MSE 仅消费 H.264 与 AAC-LC；纯单视频轨（PcOnly）观众在线时跳过无用 AAC 防止挤占 50% 广播槽
                        if !matches!(pkt.kind, EncodedKind::VideoH264 | EncodedKind::AudioAac) {
                            continue;
                        }
                        if pkt.kind == EncodedKind::AudioAac
                            && mux_inner.audio_viewers.load(Ordering::Relaxed) == 0
                        {
                            continue;
                        }
                        // 严格仅允许首个 H.264 IDR 关键帧确立时间轴原点 base：
                        // 杜绝先到达的 AAC 音频包抢占更大时间戳把首帧强制 IDR 误丢导致网页黑屏 15~30 秒！
                        let base = match origin_pts_us {
                            Some(b) => b,
                            None => {
                                if pkt.kind == EncodedKind::VideoH264 && pkt.is_keyframe {
                                    origin_pts_us = Some(pkt.pts_us);
                                    pkt.pts_us
                                } else {
                                    continue;
                                }
                            }
                        };
                        // 过滤早于时间轴原点 base 的在途音频包，防止 saturating_sub 压扁至 tfdt=0 引发 MSE 轨道时间轴踩踏
                        if pkt.pts_us < base {
                            continue;
                        }
                        if let Some(seg) = build_media_segment(seq_no, &pkt, base) {
                            seq_no = seq_no.wrapping_add(1).max(1);
                            let _ = segment_tx.send(SharedFmp4Segment {
                                kind: pkt.kind,
                                is_keyframe: pkt.is_keyframe,
                                bytes: Bytes::from(seg),
                            });
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let app = Router::new()
            .route("/s/{token}", get(serve_receiver_page))
            .route("/ws/{token}", get(serve_websocket))
            .with_state(inner.clone());

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(TunedWebListener(listener), app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Ok(Self {
            inner,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub async fn update_video_config(&self, cfg: VideoCodecConfig) {
        *self.inner.video_cfg.write().await = Some(cfg);
    }

    pub async fn set_audio_enabled(&self, enabled: bool) {
        *self.inner.audio_cfg.write().await = if enabled {
            Some(AudioCodecConfig::aac_lc_48k_stereo())
        } else {
            None
        };
    }

    pub async fn receiver_url(&self) -> String {
        let tok = self.inner.token.read().await;
        format!("http://{}:{}/s/{}", self.inner.host_ip, self.inner.port, *tok)
    }

    /// 刷新一次性会话短码（立即令旧链接返回 404）
    pub async fn rotate_token(&self) -> String {
        let new_tok = generate_short_token();
        *self.inner.token.write().await = new_tok.clone();
        format!(
            "http://{}:{}/s/{}",
            self.inner.host_ip, self.inner.port, new_tok
        )
    }

    pub fn viewer_count(&self) -> u32 {
        self.inner.viewers.load(Ordering::Relaxed)
    }

    pub fn viewer_counter(&self) -> Arc<dyn Fn() -> u32 + Send + Sync> {
        let inner = self.inner.clone();
        Arc::new(move || inner.viewers.load(Ordering::Relaxed))
    }

    /// 统计当前以有声双轨 MSE 建连的网页观众数（供音频线程精准判定是否需要激活 AAC 副轨/静音保活）
    pub fn audio_viewer_counter(&self) -> Arc<dyn Fn() -> u32 + Send + Sync> {
        let inner = self.inner.clone();
        Arc::new(move || inner.audio_viewers.load(Ordering::Relaxed))
    }

    /// 消费网页端广播是否发生过弱网 Lagged 丢帧（供双环流控在纯网页模式下也能自适应降码）
    pub fn lagged_checker(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let inner = self.inner.clone();
        Arc::new(move || inner.lagged.swap(false, Ordering::Relaxed))
    }

    pub fn stop(&mut self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for WebReceiverServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 离线生成紧凑矢量 SVG 二维码（零外网依赖）
pub fn render_qr_svg(url: &str) -> String {
    match QrCode::new(url.as_bytes()) {
        Ok(code) => code
            .render::<svg::Color<'_>>()
            .min_dimensions(160, 160)
            .quiet_zone(true)
            .dark_color(svg::Color("#0f172a"))
            .light_color(svg::Color("#ffffff"))
            .build(),
        Err(_) => String::new(),
    }
}

fn generate_short_token() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// 校验 Host 与 Origin（防 DNS Rebinding 与跨站 WebSocket 劫持 CSWSH）
fn validate_host_and_origin(headers: &HeaderMap, expected_ip: Ipv4Addr, expected_port: u16) -> bool {
    let expected_host = format!("{expected_ip}:{expected_port}");
    if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        if host_val != expected_host && host_val != expected_ip.to_string() {
            return false;
        }
    }
    if let Some(origin_val) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let allowed_http = format!("http://{expected_host}");
        let allowed_https = format!("https://{expected_host}");
        if origin_val != allowed_http && origin_val != allowed_https {
            return false;
        }
    }
    true
}

async fn serve_receiver_page(
    State(state): State<Arc<WebStreamInner>>,
    AxumPath(token): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if state.closed.load(Ordering::Relaxed)
        || !validate_host_and_origin(&headers, state.host_ip, state.port)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let current = state.token.read().await;
    if token != *current {
        return (StatusCode::NOT_FOUND, "链接已过期或已停止投屏").into_response();
    }
    Html(WEB_RECEIVER_HTML).into_response()
}

async fn serve_websocket(
    ws: WebSocketUpgrade,
    State(state): State<Arc<WebStreamInner>>,
    AxumPath(token): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if state.closed.load(Ordering::Relaxed)
        || !validate_host_and_origin(&headers, state.host_ip, state.port)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let current = state.token.read().await;
    if token != *current {
        return StatusCode::NOT_FOUND.into_response();
    }
    drop(current);

    ws.on_upgrade(move |socket| handle_viewer_socket(socket, state))
}

async fn handle_viewer_socket(socket: WebSocket, state: Arc<WebStreamInner>) {
    let mut rx = state.segment_tx.subscribe();
    let mut viewer_guard = ViewerGuard::enter(state.clone());

    let (mut sink, mut stream) = socket.split();

    // 等待视频 SPS/PPS 配置就绪（最长 4 秒）
    let mut vcfg = None;
    for _ in 0..80 {
        if state.closed.load(Ordering::Relaxed) {
            break;
        }
        if let Some(cfg) = state.video_cfg.read().await.clone() {
            vcfg = Some(cfg);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let Some(vcfg) = vcfg else {
        return;
    };

    if vcfg.codec == VideoCodecKind::Hevc {
        let _ = sink
            .send(Message::Text(r#"{"type":"hevc_tv_only"}"#.into()))
            .await;
        return;
    }

    let acfg = state.audio_cfg.read().await.clone();
    let audio_enabled = acfg.is_some();
    if audio_enabled {
        viewer_guard.mark_audio_viewer();
    }
    let mime = if audio_enabled {
        format!("video/mp4; codecs=\"{}, mp4a.40.2\"", vcfg.avc1_codec_string())
    } else {
        format!("video/mp4; codecs=\"{}\"", vcfg.avc1_codec_string())
    };

    let codec_msg = format!(r#"{{"type":"codec","mime":"{mime}"}}"#);
    if sink.send(Message::Text(codec_msg.into())).await.is_err() {
        return;
    }

    let init_seg = build_init_segment(&vcfg, acfg.as_ref());
    if sink
        .send(Message::Binary(Bytes::from(init_seg)))
        .await
        .is_err()
    {
        return;
    }

    // 触发一次 IDR 关键帧便于新观众秒开画面
    (state.on_viewer_joined)();

    let mut waiting_idr = true;

    loop {
        if state.closed.load(Ordering::Relaxed) {
            let _ = sink
                .send(Message::Text(r#"{"type":"stopped"}"#.into()))
                .await;
            break;
        }

        tokio::select! {
            recv = rx.recv() => {
                match recv {
                    Ok(seg) => {
                        if waiting_idr {
                            if seg.kind == EncodedKind::VideoH264 && seg.is_keyframe {
                                waiting_idr = false;
                            } else {
                                continue;
                            }
                        }
                        if seg.kind == EncodedKind::AudioAac && !audio_enabled {
                            continue;
                        }
                        if sink.send(Message::Binary(seg.bytes)).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // 观众端消费落后：通知流控感知弱网并等待下一个 IDR 关键帧追平
                        state.lagged.store(true, Ordering::Relaxed);
                        waiting_idr = true;
                        (state.on_viewer_joined)();
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
    drop(viewer_guard);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_offline_svg_qr_and_blocks_cross_origin_cswsh() {
        let svg = render_qr_svg("http://192.168.1.10:8899/s/a1b2c3d4");
        assert!(svg.contains("<svg") && svg.contains("</svg>"));

        let mut ok_headers = HeaderMap::new();
        ok_headers.insert(header::HOST, "192.168.1.10:8899".parse().unwrap());
        ok_headers.insert(header::ORIGIN, "http://192.168.1.10:8899".parse().unwrap());
        assert!(validate_host_and_origin(
            &ok_headers,
            Ipv4Addr::new(192, 168, 1, 10),
            8899
        ));

        let mut evil_headers = HeaderMap::new();
        evil_headers.insert(header::HOST, "192.168.1.10:8899".parse().unwrap());
        evil_headers.insert(header::ORIGIN, "http://evil.example.com".parse().unwrap());
        assert!(!validate_host_and_origin(
            &evil_headers,
            Ipv4Addr::new(192, 168, 1, 10),
            8899
        ));
    }

    #[tokio::test]
    async fn enforces_one_time_token_and_revokes_after_rotate() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (tx, _) = broadcast::channel::<Arc<EncodedPacket>>(16);
        let mut srv = WebReceiverServer::start(Ipv4Addr::LOCALHOST, 0, tx, || {})
            .await
            .expect("start web receiver");
        let url1 = srv.receiver_url().await;
        let port = srv.inner.port;
        let path1 = url1.split(&format!("127.0.0.1:{port}")).nth(1).unwrap().to_string();

        let http_get = |path: String, host: String| async move {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let req = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            s.write_all(req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            let _ = s.read_to_string(&mut resp).await;
            resp
        };

        // 1. 合法一次性短链返回 200 OK 且包含遥控器全屏解锁按钮
        let ok_resp = http_get(path1.clone(), format!("127.0.0.1:{port}")).await;
        assert!(ok_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(ok_resp.contains("按确认键全屏开始播放"));

        // 2. 错误 Host (DNS Rebinding) 返回 403 Forbidden
        let rebind = http_get(path1.clone(), "evil.local:80".to_string()).await;
        assert!(rebind.starts_with("HTTP/1.1 403"));

        // 3. 错误 Token 返回 404 Not Found
        let bad_tok = http_get("/s/wrongtok".to_string(), format!("127.0.0.1:{port}")).await;
        assert!(bad_tok.starts_with("HTTP/1.1 404"));

        // 4. 刷新短码后旧链接立刻失效返回 404，新链接可用
        let url2 = srv.rotate_token().await;
        let path2 = url2.split(&format!("127.0.0.1:{port}")).nth(1).unwrap().to_string();
        let old_after_rot = http_get(path1, format!("127.0.0.1:{port}")).await;
        assert!(old_after_rot.starts_with("HTTP/1.1 404"));
        let new_after_rot = http_get(path2, format!("127.0.0.1:{port}")).await;
        assert!(new_after_rot.starts_with("HTTP/1.1 200 OK"));

        srv.stop();
    }

    #[tokio::test]
    async fn fmp4_muxer_waits_for_first_idr_origin_and_tracks_audio_viewers_separately() {
        let (pkt_tx, _) = broadcast::channel::<Arc<EncodedPacket>>(32);
        let mut srv = WebReceiverServer::start(Ipv4Addr::LOCALHOST, 0, pkt_tx.clone(), || {})
            .await
            .expect("start web receiver");
        let mut seg_rx = srv.inner.segment_tx.subscribe();
        let audio_cnt_fn = srv.audio_viewer_counter();

        // 模拟 1 位单视频轨（PcOnly）观众在线：viewers=1, audio_viewers=0
        srv.inner.viewers.store(1, Ordering::Relaxed);
        assert_eq!(audio_cnt_fn(), 0);

        // 先投入一个时间戳更大 (500_000 us) 的 AAC 包与 P 帧，再投入时间戳更小 (450_000 us) 的首帧强制 IDR
        let _ = pkt_tx.send(Arc::new(EncodedPacket {
            kind: EncodedKind::AudioAac,
            pts_us: 500_000,
            duration_us: 21_333,
            is_keyframe: false,
            data: vec![0x21, 0x10, 0x04, 0x60],
        }));
        let _ = pkt_tx.send(Arc::new(EncodedPacket {
            kind: EncodedKind::VideoH264,
            pts_us: 450_000,
            duration_us: 16_666,
            is_keyframe: true,
            data: vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21],
        }));

        // 首个广播出的分片必须是该 IDR 关键帧，绝不能被先前到达的更大 PTS 音频包抢占原点而误丢
        let first_seg = tokio::time::timeout(std::time::Duration::from_millis(500), seg_rx.recv())
            .await
            .expect("应迅速收到首帧 IDR fMP4 分片")
            .expect("segment_tx 未关闭");
        assert_eq!(first_seg.kind, EncodedKind::VideoH264);
        assert!(first_seg.is_keyframe);

        // 模拟升级为有声双轨观众并投入在途早于原点 (400_000 < 450_000) 与晚于原点 (520_000 >= 450_000) 两个音频包
        srv.inner.audio_viewers.store(1, Ordering::Relaxed);
        assert_eq!(audio_cnt_fn(), 1);
        let _ = pkt_tx.send(Arc::new(EncodedPacket {
            kind: EncodedKind::AudioAac,
            pts_us: 400_000,
            duration_us: 21_333,
            is_keyframe: false,
            data: vec![0x21, 0x10, 0x04, 0x60],
        }));
        let _ = pkt_tx.send(Arc::new(EncodedPacket {
            kind: EncodedKind::AudioAac,
            pts_us: 520_000,
            duration_us: 21_333,
            is_keyframe: false,
            data: vec![0x21, 0x10, 0x04, 0x61],
        }));
        let next_seg = tokio::time::timeout(std::time::Duration::from_millis(500), seg_rx.recv())
            .await
            .expect("应收到晚于原点的新音频分片")
            .expect("segment_tx 未关闭");
        assert_eq!(next_seg.kind, EncodedKind::AudioAac);

        srv.stop();
    }
}
