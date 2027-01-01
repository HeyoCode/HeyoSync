//! 安全局域网异步 HTTP 1.1 Range 媒体文件服务器 + 按需实时兼容转码流服务
//! - 严格采用内存白名单 Token -> 规范化单文件路径（禁止任何目录拼接与路径穿越）
//! - 512 KB 大块顺序预读 + TCP_NODELAY + 实时出站速率遥测（MB/s）
//! - 实现 Drop 自动停服释放端口并强杀任何残留 FFmpeg 子进程（根治旧端口占用与僵尸进程）

use crate::didl::{guess_subtitle_mime, guess_video_mime};
use crate::transcode::{
    start_gated_transcode_stream, MediaProbeInfo, MediaTranscodeMode, TranscodeMediaMeta,
};
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::{stream, Stream, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::SeekFrom;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::fs::OpenOptions;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Child;
use tokio::sync::{Mutex, RwLock};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

const FILE_STREAM_CHUNK_BYTES: usize = 512 * 1024; // 512 KB 顺序大块读，大幅降低 60GB+ 文件跨线程调度开销
const TRANSCODE_CHUNK_BYTES: usize = 32 * 1024; // 32 KB 低延迟实时转码流块，减少管道滞留
const MEDIA_TCP_SEND_BUF_BYTES: usize = 4 * 1024 * 1024; // 4 MB TCP 发送缓冲窗口，支撑千兆/Wi-Fi6 高 BDP 60GB 原盘突发直推
#[cfg(windows)]
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000; // 唤醒 Windows NTFS 内核激进顺序预读

/// 为每个接入的媒体 HTTP 连接自动开启 TCP_NODELAY 与 4 MB 大发送窗口
struct TunedTcpListener(TcpListener);

impl axum::serve::Listener for TunedTcpListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    let sock_ref = socket2::SockRef::from(&stream);
                    let _ = sock_ref.set_send_buffer_size(MEDIA_TCP_SEND_BUF_BYTES);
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

#[derive(Debug, Clone)]
struct HostedEntry {
    canonical_path: PathBuf,
    safe_name: String,
    mime: &'static str,
    size_bytes: u64,
    caption_url: Option<String>,
    transcode_meta: TranscodeMediaMeta,
}

#[derive(Debug, Clone, Default)]
pub struct MediaTransferSnapshot {
    pub bytes_sent: u64,
    pub active_streams: usize,
    pub request_count: u64,
}

#[derive(Clone, Default)]
struct ServerState {
    files: Arc<RwLock<HashMap<String, HostedEntry>>>,
    bytes_sent: Arc<AtomicU64>,
    active_streams: Arc<AtomicUsize>,
    request_count: Arc<AtomicU64>,
    ffmpeg_gen: Arc<AtomicU64>,
    active_ffmpeg: Arc<Mutex<Option<(u64, Child)>>>,
    active_encoder_label: Arc<std::sync::RwLock<Option<String>>>,
}

impl ServerState {
    async fn kill_active_ffmpeg(&self) {
        if let Some((_, mut child)) = self.active_ffmpeg.lock().await.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostedMediaHandle {
    pub video_token: String,
    pub subtitle_token: Option<String>,
    pub video_url: String,
    pub subtitle_url: Option<String>,
    pub subtitle_ext: Option<String>,
    pub mime: &'static str,
    pub size_bytes: u64,
    pub title: String,
}

pub struct MediaHttpServer {
    bind_ip: Ipv4Addr,
    port: u16,
    state: ServerState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MediaHttpServer {
    fn drop(&mut self) {
        // 立即中止监听协程释放 TCP 端口，并异步清理等待任何在跑的转码子进程释放 NVENC 会话槽
        self.task.abort();
        if let Ok(mut guard) = self.state.active_ffmpeg.try_lock() {
            if let Some((_, mut child)) = guard.take() {
                let _ = child.start_kill();
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    rt.spawn(async move {
                        let _ = child.wait().await;
                    });
                }
            }
        } else if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let ff = self.state.active_ffmpeg.clone();
            rt.spawn(async move {
                if let Some((_, mut child)) = ff.lock().await.take() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            });
        }
    }
}

impl MediaHttpServer {
    /// 仅绑定指定局域网物理网卡 IP（port 传 0 由系统分配空闲端口）
    pub async fn start(bind_ip: Ipv4Addr, port: u16) -> std::io::Result<Self> {
        let state = ServerState::default();
        let router = Router::new()
            .route("/media/{token}/{filename}", get(serve_media).head(serve_media))
            .route(
                "/transcode/{token}/stream.ts",
                get(serve_transcode).head(serve_transcode),
            )
            .with_state(state.clone());

        let addr = SocketAddr::V4(SocketAddrV4::new(bind_ip, port));
        let listener = TcpListener::bind(addr).await?;
        let actual_port = listener.local_addr()?.port();

        let task = tokio::spawn(async move {
            let _ = axum::serve(TunedTcpListener(listener), router).await;
        });

        Ok(Self {
            bind_ip,
            port: actual_port,
            state,
            task,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn bind_ip(&self) -> Ipv4Addr {
        self.bind_ip
    }

    /// 获取累计出站字节、活跃连接与请求次数（用于桌面端计算实时拉流 MB/s）
    pub fn transfer_snapshot(&self) -> MediaTransferSnapshot {
        MediaTransferSnapshot {
            bytes_sent: self.state.bytes_sent.load(Ordering::Relaxed),
            active_streams: self.state.active_streams.load(Ordering::Relaxed),
            request_count: self.state.request_count.load(Ordering::Relaxed),
        }
    }

    /// 在 ffprobe 完成后记录视频源分辨率、HDR PQ/HLG 属性与各音轨声道数，供色调映射、全 GPU 缩放与 5.1/7.1 中置人声增强使用
    pub async fn set_video_probe_meta(&self, video_token: &str, probe: &MediaProbeInfo) {
        if let Some(entry) = self.state.files.write().await.get_mut(video_token) {
            entry.transcode_meta = TranscodeMediaMeta {
                src_dims: probe.width.zip(probe.height),
                is_hdr_pq_hlg: probe.is_hdr_pq_hlg,
                is_hlg: probe.is_hlg,
                audio_track_channels: probe.audio_tracks.iter().map(|t| t.channels).collect(),
            };
        }
    }

    /// 返回首包门控实际命中的转码后端名称（若发生降级自动反映真实后端）
    pub fn active_encoder_label(&self) -> Option<String> {
        self.state
            .active_encoder_label
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// 兼容旧接口：仅设置源分辨率
    pub async fn set_video_dims(&self, video_token: &str, dims: Option<(u32, u32)>) {
        if let Some(entry) = self.state.files.write().await.get_mut(video_token) {
            entry.transcode_meta.src_dims = dims;
        }
    }

    /// 生成兼容转码流 URL（支持精准秒级 Seek 与指定音轨索引）
    pub fn transcode_url(
        &self,
        video_token: &str,
        mode: MediaTranscodeMode,
        start_sec: u64,
        audio_index: usize,
        rev: u32,
    ) -> String {
        format!(
            "http://{}:{}/transcode/{}/stream.ts?mode={}&start={}&audio={}&rev={}",
            self.bind_ip,
            self.port,
            video_token,
            mode.as_str(),
            start_sec,
            audio_index,
            rev
        )
    }

    /// 注册单个本地视频（及可选外挂字幕），返回带一次性随机 Token 的访问句柄
    pub async fn register_video(
        &self,
        video_path: &Path,
        subtitle_path: Option<&Path>,
    ) -> std::io::Result<HostedMediaHandle> {
        let canonical = tokio::fs::canonicalize(video_path).await?;
        let meta = tokio::fs::metadata(&canonical).await?;
        if !meta.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目标路径不是普通文件",
            ));
        }

        let mime = guess_video_mime(&canonical);
        let ext = canonical
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp4");
        let title = canonical
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("视频")
            .to_string();

        // 若未显式传入字幕，自动探测同目录同名 .ass / .srt 外挂字幕
        let auto_sub = if subtitle_path.is_some() {
            subtitle_path.map(PathBuf::from)
        } else {
            find_sibling_subtitle(&canonical)
        };

        let mut sub_token = None;
        let mut sub_url = None;
        let mut sub_ext_out = None;

        if let Some(sp) = auto_sub {
            if let Ok(sub_canon) = tokio::fs::canonicalize(&sp).await {
                if let Ok(sub_meta) = tokio::fs::metadata(&sub_canon).await {
                    if sub_meta.is_file() {
                        let (sub_mime, sub_ext) = guess_subtitle_mime(&sub_canon);
                        let tok = Uuid::new_v4().simple().to_string();
                        let safe_sub_name = format!("sub.{sub_ext}");
                        let url = format!(
                            "http://{}:{}/media/{}/{}",
                            self.bind_ip, self.port, tok, safe_sub_name
                        );
                        self.state.files.write().await.insert(
                            tok.clone(),
                            HostedEntry {
                                canonical_path: sub_canon,
                                safe_name: safe_sub_name,
                                mime: sub_mime,
                                size_bytes: sub_meta.len(),
                                caption_url: None,
                                transcode_meta: TranscodeMediaMeta::default(),
                            },
                        );
                        sub_token = Some(tok);
                        sub_url = Some(url);
                        sub_ext_out = Some(sub_ext.to_string());
                    }
                }
            }
        }

        let video_token = Uuid::new_v4().simple().to_string();
        let safe_name = format!("video.{ext}");
        let video_url = format!(
            "http://{}:{}/media/{}/{}",
            self.bind_ip, self.port, video_token, safe_name
        );

        self.state.files.write().await.insert(
            video_token.clone(),
            HostedEntry {
                canonical_path: canonical,
                safe_name,
                mime,
                size_bytes: meta.len(),
                caption_url: sub_url.clone(),
                transcode_meta: TranscodeMediaMeta::default(),
            },
        );

        Ok(HostedMediaHandle {
            video_token,
            subtitle_token: sub_token,
            video_url,
            subtitle_url: sub_url,
            subtitle_ext: sub_ext_out,
            mime,
            size_bytes: meta.len(),
            title,
        })
    }

    /// 停投后立即吊销一次性会话 Token 并终止任何正在运行的转码进程
    pub async fn revoke(&self, handle: &HostedMediaHandle) {
        {
            let mut guard = self.state.files.write().await;
            guard.remove(&handle.video_token);
            if let Some(st) = &handle.subtitle_token {
                guard.remove(st);
            }
        }
        self.state.kill_active_ffmpeg().await;
    }

    /// 清空全部临时托管路由并清理转码进程
    pub async fn revoke_all(&self) {
        self.state.files.write().await.clear();
        self.state.kill_active_ffmpeg().await;
    }
}

fn find_sibling_subtitle(video: &Path) -> Option<PathBuf> {
    let parent = video.parent()?;
    let stem = video.file_stem()?.to_string_lossy();
    for ext in ["ass", "srt", "ssa", "vtt"] {
        let candidate = parent.join(format!("{stem}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 解析 HTTP Range 头（仅支持单段 bytes 范围，满足所有电视与播放器拖动协议）
fn parse_byte_range(header_val: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

type ActiveFfmpegSlot = Arc<Mutex<Option<(u64, Child)>>>;

/// 轻量出站字节统计包装流（并在 Drop 时自动归还活跃连接计数，按代际精确回收对应转码子进程防误杀新流）
struct TrackedStream<S> {
    inner: S,
    bytes_sent: Arc<AtomicU64>,
    active_streams: Arc<AtomicUsize>,
    kill_ffmpeg_on_drop: Option<(u64, ActiveFfmpegSlot)>,
}

impl<S> TrackedStream<S> {
    fn new(inner: S, state: &ServerState, ffmpeg_gen: Option<u64>) -> Self {
        state.active_streams.fetch_add(1, Ordering::Relaxed);
        Self {
            inner,
            bytes_sent: state.bytes_sent.clone(),
            active_streams: state.active_streams.clone(),
            kill_ffmpeg_on_drop: ffmpeg_gen.map(|g| (g, state.active_ffmpeg.clone())),
        }
    }
}

impl<S> Drop for TrackedStream<S> {
    fn drop(&mut self) {
        self.active_streams.fetch_sub(1, Ordering::Relaxed);
        if let Some((my_gen, ff)) = self.kill_ffmpeg_on_drop.take() {
            let locked_in_sync = if let Ok(mut guard) = ff.try_lock() {
                if guard.as_ref().is_some_and(|(cur, _)| *cur == my_gen) {
                    if let Some((_, mut child)) = guard.take() {
                        let _ = child.start_kill();
                        if let Ok(rt) = tokio::runtime::Handle::try_current() {
                            rt.spawn(async move {
                                let _ = child.wait().await;
                            });
                        }
                    }
                }
                true
            } else {
                false
            };
            if !locked_in_sync {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    // 并发锁竞争时异步排队按代际精确回收，确保 100% 零僵尸 FFmpeg 泄漏占用 NVENC 会话槽
                    rt.spawn(async move {
                        let mut guard = ff.lock().await;
                        if guard.as_ref().is_some_and(|(cur, _)| *cur == my_gen) {
                            if let Some((_, mut child)) = guard.take() {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                            }
                        }
                    });
                }
            }
        }
    }
}

impl<S, B, E> Stream for TrackedStream<S>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    type Item = Result<B, E>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let poll = Pin::new(&mut self.inner).poll_next(cx);
        if let Poll::Ready(Some(Ok(ref chunk))) = poll {
            self.bytes_sent
                .fetch_add(chunk.as_ref().len() as u64, Ordering::Relaxed);
        }
        poll
    }
}

async fn serve_media(
    method: Method,
    AxumPath((token, filename)): AxumPath<(String, String)>,
    headers: HeaderMap,
    State(state): State<ServerState>,
) -> Response {
    // 严格白名单校验：禁止任何路径字符且文件名必须完全匹配注册的 safe_name
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }

    let entry = {
        let guard = state.files.read().await;
        guard.get(&token).cloned()
    };
    let Some(entry) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if entry.safe_name != filename {
        return StatusCode::NOT_FOUND.into_response();
    }

    state.request_count.fetch_add(1, Ordering::Relaxed);

    let total = entry.size_bytes;
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| parse_byte_range(s, total));

    let (status, start, end) = match range {
        Some(Some((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e),
        Some(None) => {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total}")) {
                resp.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return resp;
        }
        None => (StatusCode::OK, 0, total.saturating_sub(1)),
    };

    let content_len = if total == 0 { 0 } else { end - start + 1 };

    let mut resp_builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, entry.mime)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len.to_string())
        .header("transferMode.dlna.org", "Streaming")
        .header(
            "contentFeatures.dlna.org",
            "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000",
        );

    if status == StatusCode::PARTIAL_CONTENT {
        resp_builder = resp_builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}"),
        );
    }
    if let Some(cap) = &entry.caption_url {
        resp_builder = resp_builder.header("CaptionInfo.sec", cap.as_str());
    }

    if method == Method::HEAD {
        return resp_builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    #[cfg(windows)]
    open_opts.custom_flags(FILE_FLAG_SEQUENTIAL_SCAN);
    let Ok(mut file) = open_opts.open(&entry.canonical_path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if start > 0 && file.seek(SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    let limited = file.take(content_len);
    let raw_stream = ReaderStream::with_capacity(limited, FILE_STREAM_CHUNK_BYTES);
    let tracked = TrackedStream::new(raw_stream, &state, None);
    resp_builder
        .body(Body::from_stream(tracked))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Debug, Deserialize)]
struct TranscodeQuery {
    mode: Option<String>,
    start: Option<u64>,
    audio: Option<usize>,
}

/// 实时 FFmpeg 兼容转码流接口（仅允许白名单 Token，支持秒级 Seek、音轨选择与断连自动回收进程）
async fn serve_transcode(
    method: Method,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<TranscodeQuery>,
    State(state): State<ServerState>,
) -> Response {
    let entry = {
        let guard = state.files.read().await;
        guard.get(&token).cloned()
    };
    let Some(entry) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let resp_builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp2t")
        .header(header::CACHE_CONTROL, "no-store")
        .header("transferMode.dlna.org", "Streaming")
        .header(
            "contentFeatures.dlna.org",
            "DLNA.ORG_OP=00;DLNA.ORG_CI=1;DLNA.ORG_FLAGS=01700000000000000000000000000000",
        );

    if method == Method::HEAD {
        return resp_builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    state.request_count.fetch_add(1, Ordering::Relaxed);
    let my_gen = state.ffmpeg_gen.fetch_add(1, Ordering::SeqCst) + 1;
    state.kill_active_ffmpeg().await;

    let mode = query
        .mode
        .as_deref()
        .map(MediaTranscodeMode::from_str_opt)
        .unwrap_or(MediaTranscodeMode::Compat1080p);
    let start_sec = query.start.unwrap_or(0);
    let audio_idx = query.audio.unwrap_or(0);

    let (mut child, stdout, first_chunk, actual_label) = match start_gated_transcode_stream(
        &entry.canonical_path,
        mode,
        start_sec,
        audio_idx,
        &entry.transcode_meta,
    )
    .await
    {
        Ok(ok) => ok,
        Err(err) => {
            return (StatusCode::SERVICE_UNAVAILABLE, err).into_response();
        }
    };
    if let Ok(mut lbl) = state.active_encoder_label.write() {
        *lbl = Some(actual_label);
    }

    {
        let mut active_guard = state.active_ffmpeg.lock().await;
        if state.ffmpeg_gen.load(Ordering::SeqCst) != my_gen {
            // 门控等待期间已有更新一代的转码请求到达：立即销毁当前过期子进程防泄漏或抢占 NVENC
            drop(active_guard);
            let _ = child.kill().await;
            let _ = child.wait().await;
            return (StatusCode::CONFLICT, "转码流已被新请求取代").into_response();
        }
        if let Some((_, mut prev)) = active_guard.take() {
            let _ = prev.kill().await;
            let _ = prev.wait().await;
        }
        *active_guard = Some((my_gen, child));
    }

    let head_stream = stream::once(std::future::ready(Ok::<Bytes, std::io::Error>(first_chunk)));
    let tail_stream = ReaderStream::with_capacity(stdout, TRANSCODE_CHUNK_BYTES);
    let combined = head_stream.chain(tail_stream);
    let tracked = TrackedStream::new(combined, &state, Some(my_gen));
    resp_builder
        .body(Body::from_stream(tracked))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_byte_range_blocks_traversal_tracks_bytes_and_releases_port_on_drop() {
        let tmp_file = std::env::temp_dir().join(format!("heyosync-test-{}.mp4", Uuid::new_v4()));
        let payload = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        std::fs::write(&tmp_file, payload).expect("write temp video");

        let bound_port = {
            let server = MediaHttpServer::start(Ipv4Addr::LOCALHOST, 0)
                .await
                .expect("start local server");
            let port = server.port();
            let handle = server
                .register_video(&tmp_file, None)
                .await
                .expect("register video");

            let client = reqwest::Client::builder().no_proxy().build().unwrap();

            // 1. Range 206 分片请求与字节计数校验
            let r = client
                .get(&handle.video_url)
                .header("Range", "bytes=10-19")
                .send()
                .await
                .expect("range request");
            assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(r.headers().get("access-control-allow-origin"), None);
            assert_eq!(r.bytes().await.unwrap().as_ref(), b"ABCDEFGHIJ");

            let snap = server.transfer_snapshot();
            assert_eq!(snap.bytes_sent, 10);
            assert!(snap.request_count >= 1);

            // 2. 路径穿越 / 伪造文件名必须 404
            let bad_url = format!(
                "http://127.0.0.1:{}/media/{}/other.mp4",
                server.port(),
                handle.video_token
            );
            let r_bad = client.get(&bad_url).send().await.unwrap();
            assert_eq!(r_bad.status(), StatusCode::NOT_FOUND);

            // 3. 停投吊销 Token 后立即 404
            server.revoke(&handle).await;
            let r_revoked = client.get(&handle.video_url).send().await.unwrap();
            assert_eq!(r_revoked.status(), StatusCode::NOT_FOUND);
            port
        };

        // 4. 验证 Drop 后端口立刻释放，不再泄漏占用
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        let rebound = MediaHttpServer::start(Ipv4Addr::LOCALHOST, bound_port).await;
        assert!(rebound.is_ok(), "MediaHttpServer Drop 后应立即释放端口");

        let _ = std::fs::remove_file(&tmp_file);
    }

    #[tokio::test]
    async fn real_ffmpeg_transcode_endpoint_streams_valid_mpegts() {
        let caps = crate::transcode::detect_ffmpeg_capabilities();
        let Some(ffmpeg_path) = caps.ffmpeg_path else {
            return;
        };

        // 用本机 ffmpeg 生成一段 2 秒 1080p 测试 MP4（含音频）验证真实硬件兼容转码流管线
        let tmp_vid = std::env::temp_dir().join(format!("heyosync-transcode-src-{}.mp4", Uuid::new_v4()));
        let status = std::process::Command::new(&ffmpeg_path)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30:duration=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=2",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&tmp_vid)
            .status()
            .expect("generate sample video");
        assert!(status.success(), "生成测试视频失败");

        let probe = crate::transcode::probe_media_file(&tmp_vid, 1_000_000).await;
        assert!(probe.duration_sec >= 1);
        assert!(!probe.audio_tracks.is_empty());

        let server = MediaHttpServer::start(Ipv4Addr::LOCALHOST, 0)
            .await
            .expect("start server");
        let handle = server
            .register_video(&tmp_vid, None)
            .await
            .expect("register video");

        let ts_url = server.transcode_url(
            &handle.video_token,
            MediaTranscodeMode::Compat1080p,
            0,
            0,
            1,
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(&ts_url).send().await.expect("get transcode stream");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("video/mp2t")
        );

        let body = resp.bytes().await.expect("read transcoded mpegts body");
        assert!(body.len() >= 188 * 20, "转码输出 MPEG-TS 字节过小: {}", body.len());
        assert_eq!(body[0], 0x47, "MPEG-TS 首字节必须为 0x47 同步字");
        assert_eq!(body[188], 0x47, "第 2 个 TS 包首字节必须为 0x47");

        let snap = server.transfer_snapshot();
        assert_eq!(snap.bytes_sent as usize, body.len());

        drop(server);
        let _ = std::fs::remove_file(&tmp_vid);
    }

    #[tokio::test]
    async fn gated_transcode_auto_fallbacks_when_cuda_rejects_h264_10bit() {
        let caps = crate::transcode::detect_ffmpeg_capabilities();
        let Some(ffmpeg_path) = caps.ffmpeg_path else {
            return;
        };

        // 构造一段 NVDEC CUDA 硬解必定拒绝 (exit -40) 的 H.264 10-bit 视频，验证首包门控无损自动降级至混合硬编管线并输出合法 0x47 TS 流
        let tmp_vid = std::env::temp_dir().join(format!(
            "heyosync-h264-10bit-fallback-{}.mkv",
            Uuid::new_v4()
        ));
        let status = std::process::Command::new(&ffmpeg_path)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24:duration=1.5",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=1.5",
                "-pix_fmt",
                "yuv420p10le",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&tmp_vid)
            .status()
            .expect("generate h264 10bit sample");
        assert!(status.success(), "生成 H.264 10-bit 测试视频失败");

        let server = MediaHttpServer::start(Ipv4Addr::LOCALHOST, 0)
            .await
            .expect("start server");
        let handle = server
            .register_video(&tmp_vid, None)
            .await
            .expect("register video");
        // 显式注入分辨率以强制首先尝试 CudaFull 管线，检验首包门控自动捕获错误并无缝回退
        server
            .set_video_dims(&handle.video_token, Some((1280, 720)))
            .await;

        let ts_url = server.transcode_url(
            &handle.video_token,
            MediaTranscodeMode::Compat1080p,
            0,
            0,
            1,
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(&ts_url).send().await.expect("get fallback stream");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.bytes().await.expect("read fallback mpegts");
        assert!(body.len() >= 188 * 10);
        assert_eq!(body[0], 0x47);
        assert_eq!(body[188], 0x47);

        drop(server);
        let _ = std::fs::remove_file(&tmp_vid);
    }
}
