//! 安全局域网异步 HTTP 1.1 Range 媒体文件服务器 + 按需实时兼容转码流服务
//! - 严格采用内存白名单 Token -> 规范化单文件路径（禁止任何目录拼接与路径穿越）
//! - 512 KB 大块顺序预读 + TCP_NODELAY + 实时出站速率遥测（MB/s）
//! - 实现 Drop 自动停服释放端口并强杀任何残留 FFmpeg 子进程（根治旧端口占用与僵尸进程）

use crate::didl::{guess_subtitle_mime, guess_video_mime};
use crate::hls::{
    cleanup_stale_hls_dirs, convert_subtitle_bytes_to_vtt, shift_vtt_timestamps_ms, HlsSession,
};
use crate::planner::PlaybackPlan;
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
const HLS_STREAM_CHUNK_BYTES: usize = 256 * 1024; // 256 KB fMP4 分片流式发送块，零整片大堆拷贝
const TRANSCODE_CHUNK_BYTES: usize = 32 * 1024; // 32 KB 低延迟实时转码流块，减少管道滞留
const MAX_EXT_SUBTITLE_BYTES: u64 = 32 * 1024 * 1024; // 外挂文本字幕安全上限 32 MB，阻断 OOM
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostedKind {
    Video,
    Subtitle,
}

#[derive(Debug, Clone)]
struct HostedEntry {
    kind: HostedKind,
    canonical_path: PathBuf,
    safe_name: String,
    mime: &'static str,
    size_bytes: u64,
    caption_url: Option<String>,
    external_sub_path: Option<PathBuf>,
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
    vtt_cache: Arc<RwLock<HashMap<String, String>>>,
    vtt_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    hls_sessions: Arc<RwLock<HashMap<String, Arc<HlsSession>>>>,
    bytes_sent: Arc<AtomicU64>,
    active_streams: Arc<AtomicUsize>,
    request_count: Arc<AtomicU64>,
    ffmpeg_gen: Arc<AtomicU64>,
    active_ffmpeg: Arc<Mutex<Option<(u64, Child)>>>,
    active_encoder_label: Arc<std::sync::RwLock<Option<String>>>,
}

impl ServerState {
    async fn kill_active_ffmpeg(&self) {
        // 先递增代际令任何门控中的在途 serve_transcode 立即失效，杜绝停投/切 HLS 后僵尸复活抢 NVENC
        self.ffmpeg_gen.fetch_add(1, Ordering::SeqCst);
        let old = { self.active_ffmpeg.lock().await.take() };
        if let Some((_, mut child)) = old {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    async fn clear_hls_sessions(&self) {
        let sessions: Vec<Arc<HlsSession>> = {
            let mut guard = self.hls_sessions.write().await;
            guard.drain().map(|(_, s)| s).collect()
        };
        for s in sessions {
            s.stop_and_cleanup().await;
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostedMediaHandle {
    pub video_token: String,
    pub subtitle_token: Option<String>,
    pub video_url: String,
    pub subtitle_url: Option<String>,
    /// UTF-8 标准化 WebVTT 外挂字幕 URL（根治 GBK/GB18030 中文字幕在电视端乱码）
    pub subtitle_vtt_url: Option<String>,
    pub subtitle_ext: Option<String>,
    pub external_sub_path: Option<PathBuf>,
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
        // 立即中止监听协程释放 TCP 端口，并同步/异步清理任何在跑的转码/HLS 子进程与临时切片目录
        self.task.abort();
        let hls_map = self.state.hls_sessions.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let sessions: Vec<Arc<HlsSession>> = {
                    let mut guard = hls_map.write().await;
                    guard.drain().map(|(_, s)| s).collect()
                };
                for s in sessions {
                    s.stop_and_cleanup().await;
                }
            });
        } else if let Ok(mut guard) = hls_map.try_write() {
            // 非 Tokio 线程同步释放 Arc，触发 HlsSession::Drop 强杀子进程与删目录
            guard.clear();
        }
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
        cleanup_stale_hls_dirs();
        let state = ServerState::default();
        let router = Router::new()
            .route("/media/{token}/{filename}", get(serve_media).head(serve_media))
            .route("/sub-vtt/{token}/ext.vtt", get(serve_ext_sub_vtt).head(serve_ext_sub_vtt))
            .route(
                "/transcode/{token}/stream.ts",
                get(serve_transcode).head(serve_transcode),
            )
            .route("/hls/{token}/master.m3u8", get(serve_hls_master).head(serve_hls_master))
            .route("/hls/{token}/stream.m3u8", get(serve_hls_stream).head(serve_hls_stream))
            .route("/hls/{token}/init.mp4", get(serve_hls_init).head(serve_hls_init))
            .route("/hls/{token}/seg/{seg_file}", get(serve_hls_segment).head(serve_hls_segment))
            .route("/hls/{token}/sub/{sub_file}", get(serve_hls_subtitle).head(serve_hls_subtitle))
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

    /// 在 ffprobe 完成后记录视频源分辨率、旋转矩阵、像素格式、文件大小、HDR PQ/HLG/DV5 属性、帧率、音轨声道数与内嵌字幕轨元数据
    pub async fn set_video_probe_meta(&self, video_token: &str, probe: &MediaProbeInfo) {
        if let Some(entry) = self.state.files.write().await.get_mut(video_token) {
            entry.transcode_meta = TranscodeMediaMeta {
                duration_sec: probe.duration_sec,
                file_size_bytes: entry.size_bytes,
                fps: probe.fps,
                video_codec: probe.video_codec.clone(),
                pix_fmt: probe.pix_fmt.clone(),
                src_dims: probe.width.zip(probe.height),
                rotation_deg: probe.rotation_deg,
                no_audio_stream: probe.no_audio_stream,
                is_hdr_pq_hlg: probe.is_hdr_pq_hlg,
                is_hlg: probe.is_hlg,
                is_dv_profile5: probe.is_dv_profile5,
                audio_track_channels: probe.audio_tracks.iter().map(|t| t.channels).collect(),
                subtitle_tracks: probe.subtitle_tracks.clone(),
            };
        }
    }

    /// 创建并注册一个按需点播 fMP4 HLS 会话，返回 `master.m3u8` 访问 URL 与实际 HLS 会话引用
    pub async fn create_hls_session(
        &self,
        video_token: &str,
        plan: PlaybackPlan,
        audio_index: usize,
        initial_start_sec: u64,
    ) -> Result<(String, Arc<HlsSession>), String> {
        let entry = {
            let guard = self.state.files.read().await;
            guard.get(video_token).cloned()
        }
        .ok_or_else(|| "视频令牌不存在，无法初始化 HLS 会话".to_string())?;
        if entry.kind != HostedKind::Video {
            return Err("目标令牌不是视频资源，拒绝创建 HLS 会话".to_string());
        }

        // 先互斥停止旧转码流与旧 HLS 会话，释放消费级显卡 NVENC 并发槽位与磁盘
        self.state.kill_active_ffmpeg().await;
        self.state.clear_hls_sessions().await;

        let hls_token = Uuid::new_v4().simple().to_string();
        let sess = HlsSession::create(
            hls_token.clone(),
            entry.canonical_path,
            entry.external_sub_path,
            entry.transcode_meta,
            plan,
            audio_index,
            initial_start_sec,
        )
        .map_err(|e| format!("创建点播 HLS 临时工作区失败: {e}"))?;

        self.state
            .hls_sessions
            .write()
            .await
            .insert(hls_token.clone(), sess.clone());

        let master_url = format!(
            "http://{}:{}/hls/{}/master.m3u8",
            self.bind_ip, self.port, hls_token
        );
        Ok((master_url, sess))
    }

    /// 构造带可选起始偏移秒数的外挂 WebVTT 字幕 URL（向下兼容）
    pub fn subtitle_vtt_url_with_offset(&self, subtitle_token: &str, offset_sec: u64) -> String {
        self.subtitle_vtt_url_with_offset_ms(subtitle_token, offset_sec.saturating_mul(1000))
    }

    /// 构造带精确毫秒起始偏移的外挂 WebVTT 字幕 URL（供 DirectStream 对齐前向关键帧 `actual_kf_ms`）
    pub fn subtitle_vtt_url_with_offset_ms(
        &self,
        subtitle_token: &str,
        offset_ms: u64,
    ) -> String {
        if offset_ms == 0 {
            format!(
                "http://{}:{}/sub-vtt/{}/ext.vtt",
                self.bind_ip, self.port, subtitle_token
            )
        } else {
            format!(
                "http://{}:{}/sub-vtt/{}/ext.vtt?offset_ms={}",
                self.bind_ip, self.port, subtitle_token, offset_ms
            )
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
        let mut sub_vtt_url = None;
        let mut sub_ext_out = None;
        let mut ext_sub_canon = None;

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
                        let vtt_url = format!(
                            "http://{}:{}/sub-vtt/{}/ext.vtt",
                            self.bind_ip, self.port, tok
                        );
                        self.state.files.write().await.insert(
                            tok.clone(),
                            HostedEntry {
                                kind: HostedKind::Subtitle,
                                canonical_path: sub_canon.clone(),
                                safe_name: safe_sub_name,
                                mime: sub_mime,
                                size_bytes: sub_meta.len(),
                                caption_url: None,
                                external_sub_path: None,
                                transcode_meta: TranscodeMediaMeta::default(),
                            },
                        );
                        sub_token = Some(tok);
                        sub_url = Some(url);
                        sub_vtt_url = Some(vtt_url);
                        sub_ext_out = Some(sub_ext.to_string());
                        ext_sub_canon = Some(sub_canon);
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
                kind: HostedKind::Video,
                canonical_path: canonical,
                safe_name,
                mime,
                size_bytes: meta.len(),
                caption_url: sub_url.clone(),
                external_sub_path: ext_sub_canon.clone(),
                transcode_meta: TranscodeMediaMeta {
                    file_size_bytes: meta.len(),
                    ..TranscodeMediaMeta::default()
                },
            },
        );

        Ok(HostedMediaHandle {
            video_token,
            subtitle_token: sub_token,
            video_url,
            subtitle_url: sub_url,
            subtitle_vtt_url: sub_vtt_url,
            subtitle_ext: sub_ext_out,
            external_sub_path: ext_sub_canon,
            mime,
            size_bytes: meta.len(),
            title,
        })
    }

    /// 停投后立即吊销一次性会话 Token 并终止任何正在运行的转码/HLS 进程
    pub async fn revoke(&self, handle: &HostedMediaHandle) {
        {
            let mut guard = self.state.files.write().await;
            guard.remove(&handle.video_token);
            if let Some(st) = &handle.subtitle_token {
                guard.remove(st);
            }
        }
        if let Some(st) = &handle.subtitle_token {
            self.state.vtt_cache.write().await.remove(st);
            self.state.vtt_locks.lock().await.remove(st);
        }
        self.state.kill_active_ffmpeg().await;
        self.state.clear_hls_sessions().await;
    }

    /// 清空全部临时托管路由并清理转码与 HLS 会话
    pub async fn revoke_all(&self) {
        self.state.files.write().await.clear();
        self.state.vtt_cache.write().await.clear();
        self.state.vtt_locks.lock().await.clear();
        self.state.kill_active_ffmpeg().await;
        self.state.clear_hls_sessions().await;
    }
}

/// 智能探测同目录外挂字幕：兼容精确同名、常见中英双语语言标记（`.chs.srt`/`.chs&eng.ass`/`.简繁.ass` 等）与大小写扩展名，
/// 并排除纯数字续集后缀（如 `Movie.2.srt`）且按文件名稳定排序
fn find_sibling_subtitle(video: &Path) -> Option<PathBuf> {
    let parent = video.parent()?;
    let stem_lower = video.file_stem()?.to_string_lossy().to_ascii_lowercase();
    let entries = std::fs::read_dir(parent).ok()?;

    let mut best: Option<(u8, String, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        let ext_rank: u8 = match ext.as_deref() {
            Some("ass") => 0,
            Some("srt") => 1,
            Some("vtt") => 2,
            Some("ssa") => 3,
            _ => continue,
        };
        let Some(sub_stem_lower) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
        else {
            continue;
        };

        let match_tier: Option<u8> = if sub_stem_lower == stem_lower {
            Some(0)
        } else if let Some(rest) = sub_stem_lower.strip_prefix(&stem_lower) {
            if let Some(tag) = rest.strip_prefix('.') {
                // 过滤 `Movie.2.srt` / `Movie.1080p` 等纯数字后缀防错配续集或别片
                if tag.is_empty() || tag.bytes().all(|b| b.is_ascii_digit()) {
                    None
                } else {
                    let is_zh = tag.contains("chs")
                        || tag.contains("cht")
                        || tag.contains("zh")
                        || tag.contains("chi")
                        || tag == "sc"
                        || tag == "tc"
                        || tag.starts_with("sc.")
                        || tag.starts_with("tc.")
                        || tag.contains("简")
                        || tag.contains("繁")
                        || tag.contains("中");
                    Some(if is_zh { 1 } else { 2 })
                }
            } else {
                None
            }
        } else {
            None
        };

        if let Some(tier) = match_tier {
            let score = tier * 10 + ext_rank;
            let name_key = path
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let better = best
                .as_ref()
                .is_none_or(|(bs, bn, _)| (score, &name_key) < (*bs, bn));
            if better {
                best = Some((score, name_key, path));
            }
        }
    }
    best.map(|(_, _, p)| p)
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
    if entry.kind != HostedKind::Video {
        return StatusCode::NOT_FOUND.into_response();
    }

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
    // 先互斥清理旧转码流（其内部递增 ffmpeg_gen 令更早请求失效）与旧 HLS 会话，再领取本代际 my_gen
    state.kill_active_ffmpeg().await;
    state.clear_hls_sessions().await;
    let my_gen = state.ffmpeg_gen.fetch_add(1, Ordering::SeqCst) + 1;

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

    {
        let token_still_valid = { state.files.read().await.contains_key(&token) };
        let mut active_guard = state.active_ffmpeg.lock().await;
        if !token_still_valid || state.ffmpeg_gen.load(Ordering::SeqCst) != my_gen {
            // 门控等待期间已停投或有更新一代请求到达：立即销毁过期子进程防泄漏或抢占 NVENC
            drop(active_guard);
            let _ = child.kill().await;
            let _ = child.wait().await;
            return (StatusCode::CONFLICT, "转码流已被新请求取代或已停投").into_response();
        }
        if let Some((_, mut prev)) = active_guard.take() {
            let _ = prev.kill().await;
            let _ = prev.wait().await;
        }
        *active_guard = Some((my_gen, child));
    }
    if let Ok(mut lbl) = state.active_encoder_label.write() {
        *lbl = Some(actual_label);
    }

    let head_stream = stream::once(std::future::ready(Ok::<Bytes, std::io::Error>(first_chunk)));
    let tail_stream = ReaderStream::with_capacity(stdout, TRANSCODE_CHUNK_BYTES);
    let combined = head_stream.chain(tail_stream);
    let tracked = TrackedStream::new(combined, &state, Some(my_gen));
    resp_builder
        .body(Body::from_stream(tracked))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Debug, Deserialize)]
struct ExtSubQuery {
    offset: Option<u64>,
    offset_ms: Option<u64>,
}

/// 将任意 GBK / Big5 / UTF-16 / UTF-8 外挂字幕即时转为 UTF-8 WebVTT（严校 Subtitle Token 与 32MB 上限阻断 60GB OOM，单飞锁 + 阻塞线程池转换，支持 `?offset_ms=`/`?offset=` 平移）
async fn serve_ext_sub_vtt(
    method: Method,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<ExtSubQuery>,
    State(state): State<ServerState>,
) -> Response {
    let entry = {
        let guard = state.files.read().await;
        guard.get(&token).cloned()
    };
    let Some(entry) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if entry.kind != HostedKind::Subtitle {
        return StatusCode::NOT_FOUND.into_response();
    }
    if entry.size_bytes > MAX_EXT_SUBTITLE_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }

    let cached_opt = { state.vtt_cache.read().await.get(&token).cloned() };
    let base_vtt = if let Some(cached) = cached_opt {
        cached
    } else {
        // per-token 单飞锁防止并发请求重复转换大字幕文件
        let tok_lock = {
            let mut map = state.vtt_locks.lock().await;
            map.entry(token.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _sf = tok_lock.lock().await;
        let cached_again = { state.vtt_cache.read().await.get(&token).cloned() };
        if let Some(cached) = cached_again {
            cached
        } else {
            let Ok(meta) = tokio::fs::metadata(&entry.canonical_path).await else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if meta.len() > MAX_EXT_SUBTITLE_BYTES {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            }
            let Ok(raw) = tokio::fs::read(&entry.canonical_path).await else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let ext = entry
                .canonical_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("srt")
                .to_string();
            let Ok(converted) = tokio::task::spawn_blocking(move || {
                convert_subtitle_bytes_to_vtt(&raw, &ext)
            })
            .await
            else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            state
                .vtt_cache
                .write()
                .await
                .insert(token.clone(), converted.clone());
            converted
        }
    };

    let offset_ms = query
        .offset_ms
        .or_else(|| query.offset.map(|s| s.saturating_mul(1000)))
        .unwrap_or(0);
    let vtt = if offset_ms > 0 {
        tokio::task::spawn_blocking(move || shift_vtt_timestamps_ms(&base_vtt, offset_ms))
            .await
            .unwrap_or_default()
    } else {
        base_vtt
    };
    let len = vtt.len();
    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8")
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(header::CACHE_CONTROL, "no-store");
    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    builder
        .body(Body::from(vtt))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn lookup_hls(state: &ServerState, token: &str) -> Option<Arc<HlsSession>> {
    state.hls_sessions.read().await.get(token).cloned()
}

async fn serve_hls_master(
    method: Method,
    AxumPath(token): AxumPath<String>,
    State(state): State<ServerState>,
) -> Response {
    let Some(sess) = lookup_hls(&state, &token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = sess.render_master_playlist();
    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl; charset=utf-8")
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .header(header::CACHE_CONTROL, "no-store");
    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    // 电视拉取 master.m3u8 时立即幂等触发后台首片预热（与解析清单和拉取 stream.m3u8 并行）
    sess.spawn_warmup();
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve_hls_stream(
    method: Method,
    AxumPath(token): AxumPath<String>,
    State(state): State<ServerState>,
) -> Response {
    let Some(sess) = lookup_hls(&state, &token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = sess.render_media_playlist();
    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl; charset=utf-8")
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .header(header::CACHE_CONTROL, "no-store");
    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    // 电视拉取 master.m3u8 时立即幂等触发后台首片预热（与解析清单和拉取 stream.m3u8 并行）
    sess.spawn_warmup();
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn stream_local_file(
    path: &Path,
    content_type: &'static str,
    state: &ServerState,
) -> Response {
    // 先 open 再读同一句柄的 metadata，消除 metadata 与 open 之间的 TOCTOU
    let Ok(file) = OpenOptions::new().read(true).open(path).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let raw_stream = ReaderStream::with_capacity(file, HLS_STREAM_CHUNK_BYTES);
    let tracked = TrackedStream::new(raw_stream, state, None);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, meta.len().to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(tracked))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn serve_hls_init(
    method: Method,
    AxumPath(token): AxumPath<String>,
    State(state): State<ServerState>,
) -> Response {
    let Some(sess) = lookup_hls(&state, &token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // HEAD 严禁触发 FFmpeg 冷启动或重定位
    if method == Method::HEAD {
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "video/mp4")
            .header(header::CACHE_CONTROL, "no-store");
        if let Some(p) = sess.try_cached_init_path() {
            if let Ok(m) = tokio::fs::metadata(&p).await {
                builder = builder.header(header::CONTENT_LENGTH, m.len().to_string());
            }
        }
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    state.request_count.fetch_add(1, Ordering::Relaxed);
    match sess.get_init_segment_path().await {
        Ok(path) => {
            if let Some(lbl) = sess.active_backend_label() {
                if let Ok(mut g) = state.active_encoder_label.write() {
                    *g = Some(lbl);
                }
            }
            stream_local_file(&path, "video/mp4", &state).await
        }
        Err(err) => (StatusCode::SERVICE_UNAVAILABLE, err).into_response(),
    }
}

async fn serve_hls_segment(
    method: Method,
    AxumPath((token, seg_file)): AxumPath<(String, String)>,
    State(state): State<ServerState>,
) -> Response {
    let Some(idx_str) = seg_file.strip_suffix(".m4s") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(seg_idx) = idx_str.parse::<usize>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(sess) = lookup_hls(&state, &token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if seg_idx >= sess.total_segs {
        return StatusCode::NOT_FOUND.into_response();
    }
    // HEAD 零副作用：不触发 Seek 重定位、不杀旧 worker
    if method == Method::HEAD {
        let mut builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "video/iso.segment")
            .header(header::CACHE_CONTROL, "no-store");
        if let Some(p) = sess.try_cached_segment_path(seg_idx) {
            if let Ok(m) = tokio::fs::metadata(&p).await {
                builder = builder.header(header::CONTENT_LENGTH, m.len().to_string());
            }
        }
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    state.request_count.fetch_add(1, Ordering::Relaxed);
    match sess.get_media_segment_path(seg_idx).await {
        Ok(path) => {
            if let Some(lbl) = sess.active_backend_label() {
                if let Ok(mut g) = state.active_encoder_label.write() {
                    *g = Some(lbl);
                }
            }
            // 使用 ReaderStream + TrackedStream 流式传输，精确统计真实网络发送期间的活跃流与出站字节
            stream_local_file(&path, "video/iso.segment", &state).await
        }
        Err(err) => (StatusCode::SERVICE_UNAVAILABLE, err).into_response(),
    }
}

async fn serve_hls_subtitle(
    method: Method,
    AxumPath((token, sub_file)): AxumPath<(String, String)>,
    State(state): State<ServerState>,
) -> Response {
    if sub_file.contains('/') || sub_file.contains('\\') || sub_file.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(sess) = lookup_hls(&state, &token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(sub_id) = sub_file.strip_suffix(".m3u8") {
        let Some(body) = sess.render_subtitle_playlist(sub_id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let builder = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl; charset=utf-8")
            .header(header::CONTENT_LENGTH, body.len().to_string())
            .header(header::CACHE_CONTROL, "no-store");
        if method == Method::HEAD {
            return builder
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
        return builder
            .body(Body::from(body))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    if let Some(sub_key) = sub_file.strip_suffix(".vtt") {
        // 先校验字幕键与分片上界，不存在或越界对 HEAD/GET 统一返 404 防无效重试与 DoS
        if !sess.has_subtitle_key(sub_key) {
            return StatusCode::NOT_FOUND.into_response();
        }
        // HEAD 零副作用：不触发 60GB MKV FFmpeg 抽取
        if method == Method::HEAD {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store");
            if let Some(cached) = sess.try_cached_subtitle_vtt(sub_key).await {
                builder = builder.header(header::CONTENT_LENGTH, cached.len().to_string());
            }
            return builder
                .body(Body::empty())
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
        match sess.get_subtitle_vtt(sub_key).await {
            Ok(vtt) => {
                let builder = Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8")
                    .header(header::CONTENT_LENGTH, vtt.len().to_string())
                    .header(header::CACHE_CONTROL, "no-store");
                return builder
                    .body(Body::from(vtt))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            Err(err) if err.starts_with("NOT_FOUND:") => return StatusCode::NOT_FOUND.into_response(),
            Err(err) => return (StatusCode::SERVICE_UNAVAILABLE, err).into_response(),
        }
    }
    StatusCode::NOT_FOUND.into_response()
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

    #[tokio::test]
    async fn vod_hls_serves_fmp4_segments_seek_relocation_and_gbk_webvtt_subtitles() {
        let caps = crate::transcode::detect_ffmpeg_capabilities();
        let Some(ffmpeg_path) = caps.ffmpeg_path else {
            return;
        };

        let tmp_vid = std::env::temp_dir().join(format!("heyosync-hls-src-{}.mp4", Uuid::new_v4()));
        let tmp_sub = tmp_vid.with_extension("srt");
        let status = std::process::Command::new(&ffmpeg_path)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24:duration=10",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=10",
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
            .expect("generate 10s sample video");
        assert!(status.success(), "生成 10 秒 HLS 测试视频失败");

        let srt_zh = "1\r\n00:00:00,500 --> 00:00:03,500\r\n测试点播 HLS 中文字幕\r\n";
        let (gbk_bytes, _, _) = encoding_rs::GB18030.encode(srt_zh);
        std::fs::write(&tmp_sub, &gbk_bytes).expect("write gbk srt");

        let probe = crate::transcode::probe_media_file(&tmp_vid, 2_000_000).await;
        assert!(probe.duration_sec >= 9);

        let server = MediaHttpServer::start(Ipv4Addr::LOCALHOST, 0)
            .await
            .expect("start server");
        let handle = server
            .register_video(&tmp_vid, Some(&tmp_sub))
            .await
            .expect("register video with sub");
        server
            .set_video_probe_meta(&handle.video_token, &probe)
            .await;

        let plan = PlaybackPlan {
            tier: crate::planner::PlaybackTier::Transcode1080pH264,
            protocol: crate::planner::StreamProtocol::VodHls,
            effective_mode: MediaTranscodeMode::Compat1080p,
            preserve_hdr10: false,
            label: "1080p Test HLS".into(),
            reason: "unit test".into(),
        };
        let (master_url, sess) = server
            .create_hls_session(&handle.video_token, plan, 0, 0)
            .await
            .expect("create hls session");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base_hls = master_url.trim_end_matches("master.m3u8");

        // 0. 验证安全鉴权：向 /sub-vtt/ 传 video_token 必返 404（彻底阻断 60GB OOM）；HEAD 分片不触发转码
        let bad_sub_url = format!(
            "http://127.0.0.1:{}/sub-vtt/{}/ext.vtt",
            server.port(),
            handle.video_token
        );
        assert_eq!(
            client.get(&bad_sub_url).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        let head_seg0 = client
            .head(format!("{base_hls}seg/0.m4s"))
            .send()
            .await
            .unwrap();
        assert_eq!(head_seg0.status(), StatusCode::OK);
        assert!(sess.try_cached_segment_path(0).is_none(), "HEAD 严禁触发 FFmpeg 转码");

        // 1. 拉取 master.m3u8 与 stream.m3u8
        let master = client.get(&master_url).send().await.unwrap().text().await.unwrap();
        assert!(master.contains("URI=\"sub/ext.m3u8\""));
        assert!(master.contains("CLOSED-CAPTIONS=NONE"));
        assert!(master.contains("stream.m3u8"));

        let media_pl = client
            .get(format!("{base_hls}stream.m3u8"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(media_pl.contains("#EXT-X-PLAYLIST-TYPE:VOD"));
        assert!(media_pl.contains("seg/0.m4s"));
        assert!(media_pl.contains("seg/2.m4s"));

        // 2. 拉取 init.mp4 与 seg/0.m4s（验证标准 ISO BMFF ftyp/moov 与 moof 盒）
        let init_bytes = client
            .get(format!("{base_hls}init.mp4"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(init_bytes.len() > 200);
        assert!(init_bytes.windows(4).any(|w| w == b"ftyp"));
        assert!(init_bytes.windows(4).any(|w| w == b"moov"));

        let seg0 = client
            .get(format!("{base_hls}seg/0.m4s"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(seg0.len() > 1000);
        assert!(seg0.windows(4).any(|w| w == b"moof"));

        // 3. 拉取第 2 号分片（验证顺序/跳转连续产出）
        let seg2 = client
            .get(format!("{base_hls}seg/2.m4s"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(seg2.len() > 500);
        assert!(seg2.windows(4).any(|w| w == b"moof"));

        // 4. 拉取外挂 GBK 字幕转码 WebVTT 及 `?offset=2` 平移
        let vtt = client
            .get(format!("{base_hls}sub/ext.vtt"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("测试点播 HLS 中文字幕"));

        let sub_tok = handle.subtitle_token.as_ref().unwrap();
        let shifted_url = server.subtitle_vtt_url_with_offset(sub_tok, 2);
        let shifted_vtt = client.get(&shifted_url).send().await.unwrap().text().await.unwrap();
        assert!(shifted_vtt.contains("00:00:00.000 --> 00:00:01.500"));

        // 5. 验证续播起点 initial_start_sec=4 时，get_init_segment 直达 seg/1 绝不冷启 seg/0（零双冷启动）
        let plan_resume = PlaybackPlan {
            tier: crate::planner::PlaybackTier::Transcode1080pH264,
            protocol: crate::planner::StreamProtocol::VodHls,
            effective_mode: MediaTranscodeMode::Compat1080p,
            preserve_hdr10: false,
            label: "1080p Resume HLS".into(),
            reason: "unit test".into(),
        };
        let (resume_master, resume_sess) = server
            .create_hls_session(&handle.video_token, plan_resume, 0, 4)
            .await
            .expect("create resume hls");
        let resume_base = resume_master.trim_end_matches("master.m3u8");
        let init2 = client
            .get(format!("{resume_base}init.mp4"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(init2.windows(4).any(|w| w == b"moov"));
        assert!(
            resume_sess.try_cached_segment_path(0).is_none(),
            "4 秒续播冷启 init.mp4 绝不应白跑 seg/0.m4s"
        );
        assert!(
            resume_sess.try_cached_segment_path(1).is_some(),
            "4 秒续播冷启 init.mp4 应同步就绪首播分片 seg/1.m4s"
        );

        drop(server);
        let _ = std::fs::remove_file(&tmp_vid);
        let _ = std::fs::remove_file(&tmp_sub);
    }

    #[test]
    fn find_sibling_subtitle_matches_language_tags_and_uppercase_ext() {
        let dir = std::env::temp_dir().join(format!("heyosync-sub-match-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vid = dir.join("Dune.Part.Two.mkv");
        let sub_en = dir.join("Dune.Part.Two.en.SRT");
        let sub_chs = dir.join("Dune.Part.Two.chs.ASS");
        std::fs::write(&vid, b"v").unwrap();
        std::fs::write(&sub_en, b"1").unwrap();
        std::fs::write(&sub_chs, b"2").unwrap();

        let found = find_sibling_subtitle(&vid).expect("should find sibling subtitle");
        assert_eq!(found.file_name().unwrap(), sub_chs.file_name().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
