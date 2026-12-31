//! 免装 DLNA 实时 MPEG-TS 流式兜底服务（支持 transferMode.dlna.org: Streaming 与可选伪定长兼容）

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::stream;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use uuid::Uuid;

struct LiveTsState {
    token: String,
    ts_tx: broadcast::Sender<Arc<Vec<u8>>>,
    pseudo_content_length: bool,
    closed: AtomicBool,
}

/// 实时 MPEG-TS HTTP 服务句柄（供未装 App 电视 DLNA 兜底播放实时画面，停投立即注销）
pub struct LiveTsServer {
    state: Arc<LiveTsState>,
    stream_url: String,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl LiveTsServer {
    pub async fn start(
        bind_ip: Ipv4Addr,
        port: u16,
        ts_tx: broadcast::Sender<Arc<Vec<u8>>>,
        pseudo_content_length: bool,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((bind_ip, port))).await?;
        let actual_port = listener.local_addr()?.port();
        let token = Uuid::new_v4().simple().to_string()[..10].to_string();
        let stream_url = format!("http://{bind_ip}:{actual_port}/live/{token}.ts");

        let state = Arc::new(LiveTsState {
            token,
            ts_tx,
            pseudo_content_length,
            closed: AtomicBool::new(false),
        });

        let app = Router::new()
            .route("/live/{file}", get(serve_live_ts).head(head_live_ts))
            .with_state(state.clone());

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Ok(Self {
            state,
            stream_url,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn stream_url(&self) -> &str {
        &self.stream_url
    }

    pub fn stop(&mut self) {
        self.state.closed.store(true, Ordering::SeqCst);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LiveTsServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn dlna_live_headers(pseudo_len: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "transferMode.dlna.org",
        HeaderValue::from_static("Streaming"),
    );
    headers.insert(
        "contentFeatures.dlna.org",
        HeaderValue::from_static("DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000"),
    );
    if pseudo_len {
        // 部分旧款电视固件拒播无 Content-Length 的实时流，可选提供 8 GiB 伪定长兼容
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("8589934592"));
    }
    headers
}

async fn head_live_ts(
    State(state): State<Arc<LiveTsState>>,
    AxumPath(file): AxumPath<String>,
) -> Response {
    if state.closed.load(Ordering::Relaxed) || file != format!("{}.ts", state.token) {
        return StatusCode::NOT_FOUND.into_response();
    }
    (StatusCode::OK, dlna_live_headers(state.pseudo_content_length)).into_response()
}

async fn serve_live_ts(
    State(state): State<Arc<LiveTsState>>,
    AxumPath(file): AxumPath<String>,
) -> Response {
    if state.closed.load(Ordering::Relaxed) || file != format!("{}.ts", state.token) {
        return StatusCode::NOT_FOUND.into_response();
    }

    let rx = state.ts_tx.subscribe();
    let closed_state = state.clone();
    let byte_stream = stream::unfold((rx, closed_state), |(mut rx, st)| async move {
        loop {
            if st.closed.load(Ordering::Relaxed) {
                return None;
            }
            match rx.recv().await {
                Ok(chunk) => {
                    let bytes = axum::body::Bytes::copy_from_slice(&chunk);
                    return Some((Ok::<_, std::io::Error>(bytes), (rx, st)));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    let headers = dlna_live_headers(state.pseudo_content_length);
    (StatusCode::OK, headers, Body::from_stream(byte_stream)).into_response()
}
