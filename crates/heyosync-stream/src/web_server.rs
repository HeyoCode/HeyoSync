//! 网页极速免装实时接收端服务器（Axum HTTP + WebSocket-fMP4，200~800ms 低延迟，一次性 Token + 同源校验）

use crate::fmp4_muxer::{build_init_segment, build_media_segment};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use heyosync_codec::{AudioCodecConfig, EncodedKind, EncodedPacket, VideoCodecConfig};
use qrcode::render::svg;
use qrcode::QrCode;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

const WEB_RECEIVER_HTML: &str = include_str!("../assets/web-receiver.html");

struct WebStreamInner {
    token: RwLock<String>,
    host_ip: Ipv4Addr,
    port: u16,
    video_cfg: RwLock<Option<VideoCodecConfig>>,
    audio_cfg: RwLock<Option<AudioCodecConfig>>,
    packet_tx: broadcast::Sender<Arc<EncodedPacket>>,
    viewers: AtomicU32,
    closed: AtomicBool,
    on_viewer_joined: Box<dyn Fn() + Send + Sync>,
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

        let inner = Arc::new(WebStreamInner {
            token: RwLock::new(token),
            host_ip: bind_ip,
            port: actual_port,
            video_cfg: RwLock::new(None),
            audio_cfg: RwLock::new(Some(AudioCodecConfig::aac_lc_48k_stereo())),
            packet_tx,
            viewers: AtomicU32::new(0),
            closed: AtomicBool::new(false),
            on_viewer_joined: Box::new(on_viewer_joined),
        });

        let app = Router::new()
            .route("/s/{token}", get(serve_receiver_page))
            .route("/ws/{token}", get(serve_websocket))
            .with_state(inner.clone());

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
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
    state.viewers.fetch_add(1, Ordering::Relaxed);
    (state.on_viewer_joined)();

    let (mut sink, mut stream) = socket.split();
    let mut rx = state.packet_tx.subscribe();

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
        state.viewers.fetch_sub(1, Ordering::Relaxed);
        return;
    };

    let acfg = state.audio_cfg.read().await.clone();
    let mime = if acfg.is_some() {
        format!("video/mp4; codecs=\"{}, mp4a.40.2\"", vcfg.avc1_codec_string())
    } else {
        format!("video/mp4; codecs=\"{}\"", vcfg.avc1_codec_string())
    };

    let codec_msg = format!(r#"{{"type":"codec","mime":"{mime}"}}"#);
    if sink.send(Message::Text(codec_msg.into())).await.is_err() {
        state.viewers.fetch_sub(1, Ordering::Relaxed);
        return;
    }

    let init_seg = build_init_segment(&vcfg, acfg.as_ref());
    if sink.send(Message::Binary(init_seg.into())).await.is_err() {
        state.viewers.fetch_sub(1, Ordering::Relaxed);
        return;
    }

    // 触发一次 IDR 关键帧便于新观众秒开画面
    (state.on_viewer_joined)();

    let mut waiting_idr = true;
    let mut base_pts_us: Option<u64> = None;
    let mut seq_no: u32 = 1;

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
                    Ok(pkt) => {
                        if waiting_idr {
                            if pkt.kind == EncodedKind::VideoH264 && pkt.is_keyframe {
                                waiting_idr = false;
                                base_pts_us = Some(pkt.pts_us);
                            } else {
                                continue;
                            }
                        }
                        if pkt.kind == EncodedKind::AudioAac && acfg.is_none() {
                            continue;
                        }
                        let base = base_pts_us.unwrap_or(pkt.pts_us);
                        if let Some(seg) = build_media_segment(seq_no, &pkt, base) {
                            seq_no = seq_no.wrapping_add(1).max(1);
                            if sink.send(Message::Binary(seg.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // 观众端消费落后：等待下一个 IDR 关键帧追平，绝不累积延迟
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

    state.viewers.fetch_sub(1, Ordering::Relaxed);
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
        use tokio::net::TcpStream;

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
}
