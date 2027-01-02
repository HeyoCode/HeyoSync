//! 按需点播 VOD `fMP4 HLS`（CMAF）切片引擎 + 字幕全链路转码（外挂 GB18030/Big5/UTF-16/UTF-8 → WebVTT & 60GB MKV 60s 分段按需抽取）
//! - 细粒度锁 + 取消通知：停播 / 远距 Seek < 50ms 响应，绝不因 12~36s 门控阻塞全会话；
//! - 前向超前流控（MAX_AHEAD = 24 片）+ 单向历史安全清理（仅删 < anchor - 10），全程严控 C 盘缓存 ≤ 350 MB，绝不误删前方分片引发 503；
//! - 编码规格锁定（首片落地后锁定 codec/backend 禁中途混拼污染 `init.mp4`）+ 续播直达 `initial_seg` 零双冷启动 + 原子 `rename` 发布 `init.mp4`；
//! - 全平台硬编强制 IDR（NVENC `-forced-idr 1 -no-scenecut 1` / QSV & AMF `-forced_idr 1`）+ `-map 0:V:0` + `StderrRingDrain` 防 Windows 4KB 管道死锁。

use crate::planner::{PlaybackPlan, PlaybackTier};
use crate::transcode::{
    build_software_or_hybrid_vf_ext, build_vulkan_placebo_vf, compute_target_dims,
    detect_ffmpeg_capabilities, pick_h264_level_and_fps_cap, FfmpegCapabilities,
    ProbedSubtitleTrack, StderrRingDrain, TranscodeBackend, TranscodeMediaMeta,
};
use heyosync_core::append_log_line;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock, Weak};
use std::time::{Duration, SystemTime};
use tokio::process::{Child, Command as TokioCommand};
use tokio::sync::{Mutex, Notify, RwLock};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 点播 fMP4 HLS 标准切片步长（秒）
pub const HLS_SEG_DURATION_SEC: u64 = 4;
/// 大体积 MKV 内嵌字幕按需局部抽取分段步长（秒）
pub const EMBEDDED_SUB_CHUNK_SEC: u64 = 60;
/// 启用 60s 分段内嵌字幕抽取的文件体积门槛（256 MB）
const EMBEDDED_SUB_CHUNK_THRESHOLD_BYTES: u64 = 256 * 1024 * 1024;
/// 保留播放点后方历史已播分片数（10 × 4s = 40 秒，保障遥控器 -15s 秒命中）
const KEEP_BEHIND_SEGS: usize = 10;
/// 允许高速 GPU 转码超前当前播放点的最大分片数（24 × 4s = 96 秒，严控 C 盘 ≤ 350 MB）
const MAX_AHEAD_SEGS: usize = 24;
/// 限速暂停后，当播放推进至距已产出尾部不足此片数时自动无感预热续编
const RESUME_PREFETCH_AHEAD_SEGS: usize = 10;
/// 缓存命中路径触发异步清理的节流步长（每前进 4 片清理一次）
const EVICT_STEP_SEGS: usize = 4;

const VTT_HEADER: &str = "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000\n\n";

#[derive(Debug, Clone)]
pub struct HlsSubtitleItem {
    /// 路由 ID：外挂字幕为 `"ext"`，MKV 内嵌字幕为 `"emb-{sub_index}"`
    pub id: String,
    pub label: String,
    pub language: String,
    pub is_default: bool,
    pub is_external: bool,
    pub embedded_sub_index: Option<usize>,
}

#[derive(Debug, Clone)]
struct BackendCandidate {
    effective_tier: PlaybackTier,
    backend: TranscodeBackend,
    use_hevc: bool,
    preserve_hdr10: bool,
    apply_zscale_tonemap: bool,
    label: String,
}

struct ActiveWorker {
    gen: u64,
    start_seg: usize,
    highest_produced_seg: Arc<AtomicUsize>,
    child: Option<Child>,
    exited: bool,
    throttled: bool,
}

struct WorkerState {
    worker: Option<ActiveWorker>,
    locked_spec: Option<BackendCandidate>,
}

/// 单个影片的按需点播 fMP4 HLS 会话（线程安全，Drop 自动强杀转码进程并清空临时切片目录）
pub struct HlsSession {
    pub token: String,
    pub video_path: PathBuf,
    pub external_sub_path: Option<PathBuf>,
    pub meta: TranscodeMediaMeta,
    pub plan: PlaybackPlan,
    pub audio_index: usize,
    pub initial_seg: usize,
    pub total_segs: usize,
    pub subtitles: Vec<HlsSubtitleItem>,
    work_dir: PathBuf,
    gen_counter: AtomicU64,
    closed: AtomicBool,
    is_throttled: AtomicBool,
    prefetch_gen: AtomicU64,
    last_requested_seg: AtomicUsize,
    last_evict_anchor: AtomicUsize,
    active_backend_label: StdRwLock<Option<String>>,
    cancel_notify: Arc<Notify>,
    worker_notify: Arc<Notify>,
    spawn_gate: Mutex<()>,
    worker_state: Mutex<WorkerState>,
    subtitle_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    extracted_subs: RwLock<HashMap<String, PathBuf>>,
}

impl Drop for HlsSession {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        self.cancel_notify.notify_waiters();
        self.worker_notify.notify_waiters();

        let mut child_to_reap: Option<Child> = None;
        if let Ok(mut ws) = self.worker_state.try_lock() {
            if let Some(mut w) = ws.worker.take() {
                if let Some(mut c) = w.child.take() {
                    let _ = c.start_kill();
                    child_to_reap = Some(c);
                }
            }
        }
        let dir = self.work_dir.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Some(mut c) = child_to_reap {
                    let _ = c.wait().await;
                }
                remove_dir_with_retry(&dir).await;
            });
        } else {
            // 非 Tokio 线程直接同步兜底清理
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

async fn remove_dir_with_retry(dir: &Path) {
    for delay_ms in [0u64, 80, 200, 400] {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        if tokio::fs::remove_dir_all(dir).await.is_ok() || !dir.exists() {
            return;
        }
    }
}

/// 清理超过 12 小时的历史遗留 HLS 临时目录（防止异常断电后残留垃圾文件占用 C 盘）
pub fn cleanup_stale_hls_dirs() {
    let base = hls_root_dir();
    let Ok(entries) = std::fs::read_dir(&base) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age > Duration::from_secs(12 * 3600));
        if stale {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn hls_root_dir() -> PathBuf {
    std::env::temp_dir().join("heyosync-hls")
}

/// 按外挂字幕文件名推断 RFC 5646 语言标签（不再盲目硬编码 `"zh"`）
fn infer_subtitle_language_from_path(path: &Path) -> String {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    for (pat, lang) in [
        (".chs.", "zh"),
        (".cht.", "zh"),
        (".zh.", "zh"),
        (".zh-cn.", "zh"),
        (".zh-hans.", "zh"),
        (".zh-hant.", "zh"),
        (".sc.", "zh"),
        (".tc.", "zh"),
        (".chi.", "zh"),
        (".eng.", "en"),
        (".en.", "en"),
        (".jpn.", "ja"),
        (".ja.", "ja"),
        (".jp.", "ja"),
        (".kor.", "ko"),
        (".ko.", "ko"),
        (".fra.", "fr"),
        (".fr.", "fr"),
        (".deu.", "de"),
        (".de.", "de"),
        (".spa.", "es"),
        (".es.", "es"),
    ] {
        if lower.contains(pat) {
            return lang.to_string();
        }
    }
    "und".to_string()
}

impl HlsSession {
    pub fn create(
        token: String,
        video_path: PathBuf,
        external_sub_path: Option<PathBuf>,
        meta: TranscodeMediaMeta,
        plan: PlaybackPlan,
        audio_index: usize,
        initial_start_sec: u64,
    ) -> std::io::Result<Arc<Self>> {
        let work_dir = hls_root_dir().join(&token);
        std::fs::create_dir_all(&work_dir)?;

        let duration = meta.duration_sec.max(HLS_SEG_DURATION_SEC);
        let total_segs = duration.div_ceil(HLS_SEG_DURATION_SEC).max(1) as usize;
        let initial_seg =
            ((initial_start_sec / HLS_SEG_DURATION_SEC) as usize).min(total_segs.saturating_sub(1));
        // 入口钳制 audio_index，杜绝越界或空音轨列表时静默输出无声视频
        let safe_audio_index = if audio_index < meta.audio_track_channels.len() {
            audio_index
        } else {
            0
        };

        let mut subtitles = Vec::new();
        if let Some(ref ext_p) = external_sub_path {
            subtitles.push(HlsSubtitleItem {
                id: "ext".to_string(),
                label: "外挂字幕".to_string(),
                language: infer_subtitle_language_from_path(ext_p),
                is_default: true,
                is_external: true,
                embedded_sub_index: None,
            });
        }
        let has_ext = !subtitles.is_empty();
        for st in &meta.subtitle_tracks {
            if !st.is_text {
                continue;
            }
            subtitles.push(HlsSubtitleItem {
                id: format!("emb-{}", st.sub_index),
                label: st.label.clone(),
                language: if st.language.is_empty() {
                    "und".to_string()
                } else {
                    st.language.clone()
                },
                is_default: !has_ext && st.is_default,
                is_external: false,
                embedded_sub_index: Some(st.sub_index),
            });
        }
        if !subtitles.iter().any(|s| s.is_default) {
            if let Some(zh) = subtitles.iter_mut().find(|s| {
                let l = s.language.to_ascii_lowercase();
                l.starts_with("zh")
                    || l.starts_with("chi")
                    || l.starts_with("zho")
                    || s.label.contains("中")
            }) {
                zh.is_default = true;
            }
        }

        Ok(Arc::new(Self {
            token,
            video_path,
            external_sub_path,
            meta,
            plan,
            audio_index: safe_audio_index,
            initial_seg,
            total_segs,
            subtitles,
            work_dir,
            gen_counter: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            is_throttled: AtomicBool::new(false),
            prefetch_gen: AtomicU64::new(0),
            last_requested_seg: AtomicUsize::new(initial_seg),
            last_evict_anchor: AtomicUsize::new(initial_seg),
            active_backend_label: StdRwLock::new(None),
            cancel_notify: Arc::new(Notify::new()),
            worker_notify: Arc::new(Notify::new()),
            spawn_gate: Mutex::new(()),
            worker_state: Mutex::new(WorkerState {
                worker: None,
                locked_spec: None,
            }),
            subtitle_locks: Mutex::new(HashMap::new()),
            extracted_subs: RwLock::new(HashMap::new()),
        }))
    }

    pub async fn stop_and_cleanup(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancel_notify.notify_waiters();
        self.worker_notify.notify_waiters();

        // 先尝试不等待门控就杀掉已启动的活跃子进程，再拿 spawn_gate 确保无并发复活
        let early_child = {
            let mut ws = self.worker_state.lock().await;
            ws.worker.take().and_then(|mut w| w.child.take())
        };
        if let Some(mut c) = early_child {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        let _gate = self.spawn_gate.lock().await;
        let late_child = {
            let mut ws = self.worker_state.lock().await;
            ws.worker.take().and_then(|mut w| w.child.take())
        };
        if let Some(mut c) = late_child {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        drop(_gate);
        remove_dir_with_retry(&self.work_dir).await;
    }

    /// 零异步锁读取当前真实生效的编码管线标签
    pub fn active_backend_label(&self) -> Option<String> {
        self.active_backend_label
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// 异步非阻塞预热首播分片（与电视播放器初始化及拉取 master.m3u8 并行，大幅压缩首屏等待）
    pub fn spawn_warmup(self: &Arc<Self>) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let sess = Arc::clone(self);
        tokio::spawn(async move {
            if !sess.closed.load(Ordering::Acquire) {
                let _ = sess.ensure_worker_covering(sess.initial_seg).await;
            }
        });
    }

    pub fn uses_chunked_embedded_subs(&self) -> bool {
        self.meta.file_size_bytes >= EMBEDDED_SUB_CHUNK_THRESHOLD_BYTES
            && self.meta.duration_sec > EMBEDDED_SUB_CHUNK_SEC
    }

    pub fn embedded_sub_chunk_count(&self) -> usize {
        let dur = self.meta.duration_sec.max(EMBEDDED_SUB_CHUNK_SEC);
        dur.div_ceil(EMBEDDED_SUB_CHUNK_SEC).max(1) as usize
    }

    /// 严格校验字幕键 `sub_key` 是否合法且在分片上界内（供 HEAD/GET 统一返 404 防 DoS）
    pub fn has_subtitle_key(&self, sub_key: &str) -> bool {
        let Some((base_id, chunk_idx)) = parse_sub_key(sub_key) else {
            return false;
        };
        let Some(item) = self.subtitles.iter().find(|s| s.id == base_id) else {
            return false;
        };
        match chunk_idx {
            None => item.is_external || !self.uses_chunked_embedded_subs(),
            Some(c) => {
                !item.is_external
                    && self.uses_chunked_embedded_subs()
                    && c < self.embedded_sub_chunk_count()
            }
        }
    }

    /// 生成主控 `master.m3u8`（声明全量外挂/内嵌字幕 + `CODECS` + `CLOSED-CAPTIONS=NONE` 防止 CEA-608 顶偏轨道索引）
    pub fn render_master_playlist(&self) -> String {
        let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        let has_subs = !self.subtitles.is_empty();
        for sub in &self.subtitles {
            let def = if sub.is_default { "YES" } else { "NO" };
            let safe_name = sub.label.replace('"', "'").replace(['\r', '\n'], " ");
            let safe_lang = sub.language.replace('"', "");
            out.push_str(&format!(
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{safe_name}\",DEFAULT={def},AUTOSELECT={def},LANGUAGE=\"{safe_lang}\",URI=\"sub/{}.m3u8\"\n",
                sub.id
            ));
        }

        let disp_dims = self.meta.effective_display_dims();
        let (_, h264_codec, _) = pick_h264_level_and_fps_cap(self.meta.fps);
        let with_audio_codec = |vc: &str| -> String {
            if self.meta.no_audio_stream {
                vc.to_string()
            } else {
                format!("{vc},mp4a.40.2")
            }
        };

        let (bw, res_str, codecs) = match self.plan.tier {
            PlaybackTier::DirectStream => {
                let (w, h) = disp_dims.unwrap_or((3840, 2160));
                let vc = if matches!(self.meta.video_codec.as_deref(), Some("hevc" | "h265")) {
                    "hvc1.1.6.L150.90"
                } else {
                    h264_codec
                };
                (36_000_000u64, format!(",RESOLUTION={w}x{h}"), with_audio_codec(vc))
            }
            PlaybackTier::Transcode4kHevc => {
                let (w, h) =
                    compute_target_dims(disp_dims, 3840, 2160).unwrap_or((3840, 2160));
                let vc = if self.plan.preserve_hdr10 {
                    "hvc1.2.4.L150.90"
                } else {
                    "hvc1.1.6.L150.90"
                };
                (22_000_000u64, format!(",RESOLUTION={w}x{h}"), with_audio_codec(vc))
            }
            PlaybackTier::Transcode1080pH264 | PlaybackTier::DirectPlay => {
                let (w, h) =
                    compute_target_dims(disp_dims, 1920, 1080).unwrap_or((1920, 1080));
                (
                    12_000_000u64,
                    format!(",RESOLUTION={w}x{h}"),
                    with_audio_codec(h264_codec),
                )
            }
        };
        let sub_attr = if has_subs { ",SUBTITLES=\"subs\"" } else { "" };
        out.push_str(&format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={bw},CODECS=\"{codecs}\"{res_str}{sub_attr},CLOSED-CAPTIONS=NONE\nstream.m3u8\n"
        ));
        out
    }

    /// 生成确定性完整片长 VOD `stream.m3u8`（配合硬编 `-forced-idr 1` 严丝合缝对齐 4.000s 网格）
    pub fn render_media_playlist(&self) -> String {
        let mut out = String::with_capacity(self.total_segs * 28 + 160);
        out.push_str("#EXTM3U\n");
        out.push_str("#EXT-X-VERSION:7\n");
        out.push_str("#EXT-X-TARGETDURATION:6\n");
        out.push_str("#EXT-X-MEDIA-SEQUENCE:0\n");
        out.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n");
        out.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
        out.push_str("#EXT-X-MAP:URI=\"init.mp4\"\n");

        let total_dur = self.meta.duration_sec.max(HLS_SEG_DURATION_SEC);
        for idx in 0..self.total_segs {
            let start = idx as u64 * HLS_SEG_DURATION_SEC;
            let rem = total_dur.saturating_sub(start);
            let seg_dur = if idx + 1 == self.total_segs {
                (rem.min(HLS_SEG_DURATION_SEC) as f64).max(0.5)
            } else {
                HLS_SEG_DURATION_SEC as f64
            };
            out.push_str(&format!("#EXTINF:{seg_dur:.3},\nseg/{idx}.m4s\n"));
        }
        out.push_str("#EXT-X-ENDLIST\n");
        out
    }

    /// 生成单条字幕轨的 VOD 字幕清单：
    /// - 外挂字幕与小文件：整片单文件 `{sub_id}.vtt`；
    /// - 大体积 MKV 内嵌字幕（>=256 MB）：60 秒分段按需清单 `{sub_id}_{chunk}.vtt`，彻底消灭 60GB 全盘扫描超时！
    pub fn render_subtitle_playlist(&self, sub_id: &str) -> Option<String> {
        let item = self.subtitles.iter().find(|s| s.id == sub_id)?;
        let dur = self.meta.duration_sec.max(60);
        if !item.is_external && self.uses_chunked_embedded_subs() {
            let chunks = dur.div_ceil(EMBEDDED_SUB_CHUNK_SEC).max(1);
            let mut out = String::with_capacity(chunks as usize * 36 + 140);
            out.push_str(&format!(
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{EMBEDDED_SUB_CHUNK_SEC}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n"
            ));
            for c in 0..chunks {
                let start = c * EMBEDDED_SUB_CHUNK_SEC;
                let rem = dur.saturating_sub(start).clamp(1, EMBEDDED_SUB_CHUNK_SEC);
                out.push_str(&format!("#EXTINF:{rem}.000,\n{sub_id}_{c}.vtt\n"));
            }
            out.push_str("#EXT-X-ENDLIST\n");
            return Some(out);
        }
        Some(format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{dur}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:{dur}.000,\n{sub_id}.vtt\n#EXT-X-ENDLIST\n"
        ))
    }

    /// 供 `HEAD` 请求零副作用探测已落盘 `init.mp4`
    pub fn try_cached_init_path(&self) -> Option<PathBuf> {
        let p = self.work_dir.join("init.mp4");
        if std::fs::metadata(&p).is_ok_and(|m| m.len() > 64) {
            Some(p)
        } else {
            None
        }
    }

    /// 供 `HEAD` 请求零副作用探测已落盘分片
    pub fn try_cached_segment_path(&self, seg_idx: usize) -> Option<PathBuf> {
        if seg_idx >= self.total_segs {
            return None;
        }
        let p = self.seg_path(seg_idx);
        if std::fs::metadata(&p).is_ok_and(|m| m.len() > 0) {
            Some(p)
        } else {
            None
        }
    }

    /// 供 `HEAD` 请求零副作用探测已缓存字幕
    pub async fn try_cached_subtitle_vtt(&self, sub_key: &str) -> Option<String> {
        let cached = self.extracted_subs.read().await.get(sub_key).cloned()?;
        tokio::fs::read_to_string(&cached).await.ok()
    }

    /// 获取或按需生成 fMP4 初始化头 `init.mp4`（续播直达 `initial_seg`，绝不误杀已有非 0 起点 worker）
    pub async fn get_init_segment_path(self: &Arc<Self>) -> Result<PathBuf, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("HLS 会话已关闭".to_string());
        }
        let init_path = self.work_dir.join("init.mp4");
        if tokio::fs::metadata(&init_path)
            .await
            .is_ok_and(|m| m.len() > 64)
        {
            return Ok(init_path);
        }

        // 拿启停门锁后先复查 init.mp4 与是否已有任意活跃 worker，彻底避免并发误杀非 0 起点 worker
        {
            let _gate = self.spawn_gate.lock().await;
            if self.closed.load(Ordering::Acquire) {
                return Err("HLS 会话已关闭".to_string());
            }
            if tokio::fs::metadata(&init_path)
                .await
                .is_ok_and(|m| m.len() > 64)
            {
                return Ok(init_path);
            }
            let mut ws = self.worker_state.lock().await;
            let has_running = ws.worker.as_mut().is_some_and(|w| {
                if !w.exited {
                    if let Some(ref mut c) = w.child {
                        if c.try_wait().ok().flatten().is_some() {
                            w.exited = true;
                        }
                    } else {
                        w.exited = true;
                    }
                }
                !w.exited
            });
            if !has_running {
                drop(ws);
                self.ensure_worker_covering_locked(self.initial_seg).await?;
            }
        }

        if tokio::fs::metadata(&init_path)
            .await
            .is_ok_and(|m| m.len() > 64)
        {
            return Ok(init_path);
        }

        // 若并发请求正在等待另一 worker 产出并原子发布 init.mp4，留足 15s 预算（就绪即被 worker_notify 瞬时唤醒）
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while tokio::time::Instant::now() < deadline {
            if self.closed.load(Ordering::Acquire) {
                return Err("HLS 会话已关闭".to_string());
            }
            if tokio::fs::metadata(&init_path)
                .await
                .is_ok_and(|m| m.len() > 64)
            {
                return Ok(init_path);
            }
            tokio::select! {
                _ = self.cancel_notify.notified() => return Err("HLS 会话已关闭".to_string()),
                _ = self.worker_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
        Err("等待 HLS 初始化段 init.mp4 超时".to_string())
    }

    pub async fn get_init_segment(self: &Arc<Self>) -> Result<Vec<u8>, String> {
        let p = self.get_init_segment_path().await?;
        tokio::fs::read(&p)
            .await
            .map_err(|e| format!("读取 init.mp4 失败: {e}"))
    }

    /// 按需获取第 `seg_idx` 号 fMP4 分片文件路径（供流式 `ReaderStream` 零大堆拷贝发送）
    pub async fn get_media_segment_path(
        self: &Arc<Self>,
        seg_idx: usize,
    ) -> Result<PathBuf, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("HLS 会话已关闭".to_string());
        }
        if seg_idx >= self.total_segs {
            return Err(format!("分片索引越界: {seg_idx} >= {}", self.total_segs));
        }

        self.last_requested_seg.store(seg_idx, Ordering::Release);
        let seg_path = self.seg_path(seg_idx);
        if tokio::fs::metadata(&seg_path)
            .await
            .is_ok_and(|m| m.len() > 0)
        {
            self.maybe_schedule_evict_and_prefetch(seg_idx);
            return Ok(seg_path);
        }

        // 若等待期间恰逢前向流控刚把旧 worker 休眠，自动无感续编 1 次绝不误报 503
        for attempt in 0..2 {
            let my_gen = self.ensure_worker_covering(seg_idx).await?;
            if tokio::fs::metadata(&seg_path)
                .await
                .is_ok_and(|m| m.len() > 0)
            {
                self.maybe_schedule_evict_and_prefetch(seg_idx);
                return Ok(seg_path);
            }

            let deadline = tokio::time::Instant::now() + Duration::from_secs(18);
            let mut should_retry_throttled = false;

            while tokio::time::Instant::now() < deadline {
                if self.closed.load(Ordering::Acquire) {
                    return Err("HLS 会话已关闭".to_string());
                }
                if tokio::fs::metadata(&seg_path)
                    .await
                    .is_ok_and(|m| m.len() > 0)
                {
                    self.maybe_schedule_evict_and_prefetch(seg_idx);
                    return Ok(seg_path);
                }

                // 检查当前 worker 状态：被新 Seek 取代立刻退出；被流控休眠允许重起续编
                enum WaitAction {
                    Continue,
                    RetryThrottled,
                    Abort(String),
                }
                let action = {
                    let mut ws = self.worker_state.lock().await;
                    if let Some(ref mut w) = ws.worker {
                        if !w.exited {
                            if let Some(ref mut c) = w.child {
                                if c.try_wait().ok().flatten().is_some() {
                                    w.exited = true;
                                }
                            } else {
                                w.exited = true;
                            }
                        }
                        let highest = w.highest_produced_seg.load(Ordering::Relaxed);
                        if w.gen != my_gen
                            && (seg_idx < w.start_seg
                                || seg_idx > highest.max(w.start_seg).saturating_add(12))
                        {
                            WaitAction::Abort(format!("分片 seg/{seg_idx}.m4s 已被新的进度定位取代"))
                        } else if w.exited && w.throttled && attempt == 0 {
                            WaitAction::RetryThrottled
                        } else if w.exited {
                            WaitAction::Abort(format!("分片 seg/{seg_idx}.m4s 不可用（转码进程已结束）"))
                        } else {
                            WaitAction::Continue
                        }
                    } else {
                        WaitAction::Abort(format!("分片 seg/{seg_idx}.m4s 不可用（转码会话已停止）"))
                    }
                };

                match action {
                    WaitAction::Continue => {}
                    WaitAction::RetryThrottled => {
                        should_retry_throttled = true;
                        break;
                    }
                    WaitAction::Abort(reason) => {
                        if tokio::fs::metadata(&seg_path)
                            .await
                            .is_ok_and(|m| m.len() > 0)
                        {
                            return Ok(seg_path);
                        }
                        return Err(reason);
                    }
                }

                tokio::select! {
                    _ = self.cancel_notify.notified() => return Err("HLS 会话已关闭".to_string()),
                    _ = self.worker_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(55)) => {}
                }
            }

            if !should_retry_throttled {
                return Err(format!("等待分片 seg/{seg_idx}.m4s 超时"));
            }
        }

        Err(format!("等待分片 seg/{seg_idx}.m4s 超时"))
    }

    pub async fn get_media_segment(self: &Arc<Self>, seg_idx: usize) -> Result<Vec<u8>, String> {
        let p = self.get_media_segment_path(seg_idx).await?;
        tokio::fs::read(&p)
            .await
            .map_err(|e| format!("读取分片 seg/{seg_idx}.m4s 失败: {e}"))
    }

    /// 缓存命中路径：
    /// 1) 按节流步长异步触发单向安全清理；
    /// 2) 仅在 `is_throttled == true` 且 CAS 去重成功时才派发唯一预热任务，拿 `spawn_gate` 后二次核验 `expected_gen` 绝不反杀新 Seek！
    fn maybe_schedule_evict_and_prefetch(self: &Arc<Self>, anchor_seg: usize) {
        let prev = self.last_evict_anchor.load(Ordering::Relaxed);
        if anchor_seg >= prev.saturating_add(EVICT_STEP_SEGS)
            || prev > anchor_seg.saturating_add(EVICT_STEP_SEGS)
        {
            self.last_evict_anchor.store(anchor_seg, Ordering::Relaxed);
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                if let Some(sess) = weak.upgrade() {
                    let active_gen = sess.current_worker_gen().await;
                    sess.evict_old_segments(anchor_seg, active_gen).await;
                }
            });
        }

        if !self.is_throttled.load(Ordering::Acquire) {
            return;
        }
        let weak_pre = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(sess) = weak_pre.upgrade() else {
                return;
            };
            if sess.closed.load(Ordering::Acquire) || !sess.is_throttled.load(Ordering::Acquire) {
                return;
            }
            let resume_plan = {
                let ws = sess.worker_state.lock().await;
                match ws.worker.as_ref() {
                    Some(w) if w.throttled => {
                        let hi = w.highest_produced_seg.load(Ordering::Relaxed);
                        let next_seg = hi.saturating_add(1);
                        if next_seg < sess.total_segs
                            && anchor_seg.saturating_add(RESUME_PREFETCH_AHEAD_SEGS) >= hi
                        {
                            Some((w.gen, next_seg))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            let Some((expected_gen, next_seg)) = resume_plan else {
                return;
            };
            // 对同一休眠代际严格 CAS 去重，只允许一个预热协程抢 spawn_gate
            if sess
                .prefetch_gen
                .compare_exchange(0, expected_gen, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                return;
            }
            let _gate = sess.spawn_gate.lock().await;
            let still_matching = {
                let ws = sess.worker_state.lock().await;
                ws.worker
                    .as_ref()
                    .is_some_and(|w| w.gen == expected_gen && w.throttled)
            };
            if still_matching && !sess.closed.load(Ordering::Acquire) {
                let _ = sess.ensure_worker_covering_locked(next_seg).await;
            }
            let _ = sess.prefetch_gen.compare_exchange(
                expected_gen,
                0,
                Ordering::Release,
                Ordering::Relaxed,
            );
        });
    }

    async fn current_worker_gen(&self) -> u64 {
        self.worker_state
            .lock()
            .await
            .worker
            .as_ref()
            .map(|w| w.gen)
            .unwrap_or(0)
    }

    /// 获取外挂字幕（自动识别 GB18030/Big5/UTF-16/UTF-8 → WebVTT）或 MKV 内嵌文本字幕（支持 `emb-{idx}` 全片与 `emb-{idx}_{chunk}` 60s 局部抽取），带单飞锁、上界防溢出与原子落盘
    pub async fn get_subtitle_vtt(&self, sub_key: &str) -> Result<String, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("HLS 会话已关闭".to_string());
        }
        let Some((base_id, chunk_idx)) = parse_sub_key(sub_key) else {
            return Err("NOT_FOUND:字幕路由格式无效".to_string());
        };
        let Some(item) = self.subtitles.iter().find(|s| s.id == base_id).cloned() else {
            return Err("NOT_FOUND:未找到指定字幕轨".to_string());
        };
        let max_chunks = self.embedded_sub_chunk_count();
        match chunk_idx {
            Some(c) if item.is_external || !self.uses_chunked_embedded_subs() || c >= max_chunks => {
                return Err("NOT_FOUND:字幕分片索引越界或未启用分段".to_string());
            }
            None if !item.is_external && self.uses_chunked_embedded_subs() => {
                return Err("NOT_FOUND:大体积影片内嵌字幕请按分段清单请求".to_string());
            }
            _ => {}
        }

        let cached_first = { self.extracted_subs.read().await.get(sub_key).cloned() };
        if let Some(cached) = cached_first {
            if let Ok(text) = tokio::fs::read_to_string(&cached).await {
                return Ok(text);
            }
        }

        // per-key 异步单飞锁，杜绝并发请求同时开多进程互写损坏字幕文件
        let key_lock = {
            let mut map = self.subtitle_locks.lock().await;
            map.entry(sub_key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _singleflight = key_lock.lock().await;

        let cached_second = { self.extracted_subs.read().await.get(sub_key).cloned() };
        if let Some(cached) = cached_second {
            if let Ok(text) = tokio::fs::read_to_string(&cached).await {
                return Ok(text);
            }
        }

        let out_path = self.work_dir.join(format!("sub_{sub_key}.vtt"));
        let tmp_path = self
            .work_dir
            .join(format!("sub_{sub_key}.{}.tmp", self.gen_counter.fetch_add(1, Ordering::Relaxed)));

        if item.is_external {
            let ext_path = self
                .external_sub_path
                .as_ref()
                .ok_or_else(|| "外挂字幕路径不存在".to_string())?;
            let meta = tokio::fs::metadata(ext_path)
                .await
                .map_err(|e| format!("读取外挂字幕元信息失败: {e}"))?;
            if meta.len() > 32 * 1024 * 1024 {
                return Err("外挂字幕文件超过 32 MB 上限".to_string());
            }
            let raw = tokio::fs::read(ext_path)
                .await
                .map_err(|e| format!("读取外挂字幕失败: {e}"))?;
            let ext = ext_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("srt")
                .to_string();
            let vtt = tokio::task::spawn_blocking(move || convert_subtitle_bytes_to_vtt(&raw, &ext))
                .await
                .map_err(|e| format!("字幕转换任务异常: {e}"))?;
            write_file_atomic(&tmp_path, &out_path, vtt.as_bytes()).await;
            self.extracted_subs
                .write()
                .await
                .insert(sub_key.to_string(), out_path);
            return Ok(vtt);
        }

        let sub_idx = item
            .embedded_sub_index
            .ok_or_else(|| "缺少内嵌字幕流索引".to_string())?;
        let caps = tokio::task::spawn_blocking(detect_ffmpeg_capabilities)
            .await
            .unwrap_or_else(|_| detect_ffmpeg_capabilities());
        let ffmpeg_path = caps
            .ffmpeg_path
            .ok_or_else(|| "未检测到 ffmpeg，无法抽取内嵌字幕".to_string())?;

        let mut cmd = TokioCommand::new(&ffmpeg_path);
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
        if let Some(chunk) = chunk_idx {
            let start_sec = (chunk as u64).saturating_mul(EMBEDDED_SUB_CHUNK_SEC);
            if start_sec > 0 {
                cmd.args(["-ss", &start_sec.to_string()]);
            }
        }
        cmd.arg("-i").arg(&self.video_path).args([
            "-vn",
            "-an",
            "-map",
            &format!("0:s:{sub_idx}"),
        ]);
        if let Some(chunk) = chunk_idx {
            // 经本机 FFmpeg 实测：输入级 -t 对字幕流完全不生效（会扫到 60GB EOF）；
            // 必须使用输出级 -to (start + 62s) 配合 -copyts 才能提前停读退出并保留绝对时间戳！
            let end_sec = (chunk as u64)
                .saturating_add(1)
                .saturating_mul(EMBEDDED_SUB_CHUNK_SEC)
                .saturating_add(2);
            cmd.args(["-to", &end_sec.to_string(), "-copyts"]);
        }
        cmd.args(["-c:s", "webvtt", "-f", "webvtt"])
            .arg(&tmp_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let timeout_sec = if chunk_idx.is_some() { 20 } else { 30 };
        let output = tokio::time::timeout(Duration::from_secs(timeout_sec), cmd.output())
            .await
            .map_err(|_| "抽取 MKV 内嵌字幕超时".to_string())?
            .map_err(|e| format!("抽取 MKV 内嵌字幕失败: {e}"))?;

        let raw_vtt = if output.status.success() {
            tokio::fs::read_to_string(&tmp_path)
                .await
                .unwrap_or_default()
        } else {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let err_lower = err.to_ascii_lowercase();
            let is_benign_empty = chunk_idx.is_some()
                && (err.is_empty()
                    || err_lower.contains("output file is empty")
                    || err_lower.contains("nothing was encoded")
                    || err_lower.contains("nothing was written")
                    || err_lower.contains("0 packets"));
            if is_benign_empty {
                String::new()
            } else {
                append_log_line(
                    "WARN",
                    "hls-sub",
                    &format!("抽取 MKV 字幕 [{sub_key}] 失败: {err}"),
                );
                return Err(format!("抽取 MKV 内嵌字幕失败: {err}"));
            }
        };

        let normalized_vtt = if let Some(chunk) = chunk_idx {
            let start_ms = (chunk as u64)
                .saturating_mul(EMBEDDED_SUB_CHUNK_SEC)
                .saturating_mul(1000);
            let end_ms = if chunk + 1 >= max_chunks {
                None
            } else {
                Some(
                    (chunk as u64 + 1)
                        .saturating_mul(EMBEDDED_SUB_CHUNK_SEC)
                        .saturating_mul(1000),
                )
            };
            filter_vtt_cues_by_start_window(&raw_vtt, start_ms, end_ms)
        } else {
            ensure_vtt_header(&raw_vtt)
        };
        write_file_atomic(&tmp_path, &out_path, normalized_vtt.as_bytes()).await;
        self.extracted_subs
            .write()
            .await
            .insert(sub_key.to_string(), out_path);
        Ok(normalized_vtt)
    }

    fn seg_path(&self, seg_idx: usize) -> PathBuf {
        self.work_dir.join(format!("seg_{seg_idx}.m4s"))
    }

    /// 保证有活跃 FFmpeg 切片 worker 覆盖 `target_seg`，返回当前 worker 代号 `gen`
    async fn ensure_worker_covering(self: &Arc<Self>, target_seg: usize) -> Result<u64, String> {
        let _gate = self.spawn_gate.lock().await;
        self.ensure_worker_covering_locked(target_seg).await
    }

    async fn ensure_worker_covering_locked(
        self: &Arc<Self>,
        target_seg: usize,
    ) -> Result<u64, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("HLS 会话已关闭".to_string());
        }
        self.last_requested_seg.store(target_seg, Ordering::Release);

        // 0. 拿锁后复查目标分片是否已经落盘，避免重复重启
        if tokio::fs::metadata(self.seg_path(target_seg))
            .await
            .is_ok_and(|m| m.len() > 0)
        {
            return Ok(self.current_worker_gen().await);
        }

        // 1. 检查现有 worker 是否即将编到 target_seg：
        //    - 仅解析本代际独占 ff_{gen}.m3u8 进度（彻底物理隔离历史前方残留分片）；
        //    - 目标分片不在磁盘上时，仅 target_seg >= real_hi（worker 尚未越过该分片）才可复用，回退至已清理区必重启！
        let old_child: Option<Child> = {
            let mut ws = self.worker_state.lock().await;
            if let Some(ref mut w) = ws.worker {
                if !w.exited {
                    if let Some(ref mut c) = w.child {
                        if c.try_wait().ok().flatten().is_some() {
                            w.exited = true;
                        }
                    } else {
                        w.exited = true;
                    }
                }
                if !w.exited {
                    let highest = self.parse_worker_highest_seg(w.gen, w.start_seg);
                    w.highest_produced_seg.fetch_max(highest, Ordering::Relaxed);
                    let real_hi = w.highest_produced_seg.load(Ordering::Relaxed);
                    let window_end = real_hi.max(w.start_seg).saturating_add(10);
                    if target_seg >= real_hi && target_seg <= window_end {
                        return Ok(w.gen);
                    }
                }
                ws.worker.take().and_then(|mut old| old.child.take())
            } else {
                None
            }
        };
        self.is_throttled.store(false, Ordering::Release);

        if let Some(mut c) = old_child {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }

        let caps = tokio::task::spawn_blocking(detect_ffmpeg_capabilities)
            .await
            .unwrap_or_else(|_| detect_ffmpeg_capabilities());
        let ffmpeg_path = caps
            .ffmpeg_path
            .clone()
            .ok_or_else(|| "本机未检测到 ffmpeg，无法启动点播 HLS 转码".to_string())?;

        // 首片锁定编码规格后，后续 Seek 严格复用同一 codec/VUI 防污染 init.mp4；
        // 对 CudaFull/VulkanPlaceboHw 额外挂 1 档同编码器 HybridHw 软解容错抗坏包瞬时失败
        let candidates = {
            let ws = self.worker_state.lock().await;
            if let Some(ref locked) = ws.locked_spec {
                let mut list = vec![locked.clone()];
                if matches!(
                    locked.backend,
                    TranscodeBackend::CudaFull | TranscodeBackend::VulkanPlaceboHw
                ) && caps.is_hardware
                {
                    let mut fallback = locked.clone();
                    fallback.backend = TranscodeBackend::HybridHw;
                    fallback.label = format!("{} (解码容错)", locked.label);
                    list.push(fallback);
                }
                list
            } else {
                self.build_backend_candidates(&caps)
            }
        };

        let mut last_err = String::from("未能产出首个 fMP4 HLS 分片");

        for cand in candidates {
            if self.closed.load(Ordering::Acquire) {
                return Err("HLS 会话已关闭".to_string());
            }
            let gen = self.gen_counter.fetch_add(1, Ordering::SeqCst) + 1;
            let init_rel = format!("init_{gen}.mp4");
            let init_abs = self.work_dir.join(&init_rel);
            let playlist_abs = self.work_dir.join(format!("ff_{gen}.m3u8"));
            let seg_pattern = self.work_dir.join("seg_%d.m4s");

            let args = build_hls_ffmpeg_args_ext(
                &self.video_path,
                cand.effective_tier,
                cand.backend,
                cand.use_hevc,
                cand.preserve_hdr10,
                cand.apply_zscale_tonemap,
                target_seg,
                self.audio_index,
                &self.meta,
                &caps,
                &init_rel,
                &seg_pattern,
                &playlist_abs,
            );

            // 必须将 current_dir 设为 self.work_dir 令 FFmpeg 将 -hls_fmp4_init_filename 准确落盘至工作区；
            // 停播与 Drop 均严格先 kill+wait 等子进程完全退出后再 remove_dir_with_retry，彻底杜绝 Windows 目录句柄锁死
            let mut cmd = TokioCommand::new(&ffmpeg_path);
            cmd.current_dir(&self.work_dir)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    last_err = format!("启动 FFmpeg ({}) 失败: {e}", cand.label);
                    continue;
                }
            };

            // spawn 后立刻挂载 2KB 环形 stderr 异步排空，根治 Windows 4KB 管道写满导致 12s 门控死锁
            let stderr_drain =
                StderrRingDrain::spawn(child.stderr.take(), Some(("hls", cand.label.clone())));

            // 门控校验：最多等 12s 确认 init_{gen}.mp4 与首片 seg_{target_seg}.m4s 真正落盘；期间可被 stop 瞬间中断
            let first_seg_path = self.seg_path(target_seg);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
            let mut ready = false;
            let mut exited_early = false;

            while tokio::time::Instant::now() < deadline {
                if self.closed.load(Ordering::Acquire) {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err("HLS 会话已关闭".to_string());
                }
                let init_ok = tokio::fs::metadata(&init_abs)
                    .await
                    .is_ok_and(|m| m.len() > 64);
                let seg_ok = tokio::fs::metadata(&first_seg_path)
                    .await
                    .is_ok_and(|m| m.len() > 128);
                if init_ok && seg_ok {
                    ready = true;
                    break;
                }
                if child.try_wait().ok().flatten().is_some() {
                    let init_ok2 = tokio::fs::metadata(&init_abs)
                        .await
                        .is_ok_and(|m| m.len() > 64);
                    let seg_ok2 = tokio::fs::metadata(&first_seg_path)
                        .await
                        .is_ok_and(|m| m.len() > 128);
                    ready = init_ok2 && seg_ok2;
                    exited_early = true;
                    break;
                }
                tokio::select! {
                    _ = self.cancel_notify.notified() => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err("HLS 会话已关闭".to_string());
                    }
                    _ = tokio::time::sleep(Duration::from_millis(55)) => {}
                }
            }

            if ready {
                // 首次发布 init.mp4 采用同目录临时文件 + 原子 rename，杜绝并发客户端读到半截损坏 moov
                let canonical_init = self.work_dir.join("init.mp4");
                if tokio::fs::metadata(&canonical_init).await.is_err() {
                    let staging = self.work_dir.join(format!("init.publishing.{gen}.tmp"));
                    if tokio::fs::copy(&init_abs, &staging).await.is_ok()
                        && tokio::fs::rename(&staging, &canonical_init).await.is_err()
                    {
                        let _ = tokio::fs::remove_file(&staging).await;
                    }
                }

                if let Ok(mut g) = self.active_backend_label.write() {
                    *g = Some(cand.label.clone());
                }
                let highest_atomic = Arc::new(AtomicUsize::new(target_seg));
                self.is_throttled.store(false, Ordering::Release);
                self.prefetch_gen.store(0, Ordering::Relaxed);
                {
                    let mut ws = self.worker_state.lock().await;
                    if ws.locked_spec.is_none() {
                        ws.locked_spec = Some(cand.clone());
                    }
                    ws.worker = Some(ActiveWorker {
                        gen,
                        start_seg: target_seg,
                        highest_produced_seg: highest_atomic.clone(),
                        child: if exited_early { None } else { Some(child) },
                        exited: exited_early,
                        throttled: false,
                    });
                }
                self.worker_notify.notify_waiters();

                // 启动仅持有 Weak<HlsSession> 的轻量前向流控监督协程（0 循环引用，Drop 即退出）
                if !exited_early {
                    Self::spawn_throttle_monitor(Arc::downgrade(self), gen, target_seg, highest_atomic);
                }
                return Ok(gen);
            }

            // 当前候选后端启动失败：清理进程并记录环形 stderr 尾部，无缝回退下一档
            let _ = child.kill().await;
            let _ = child.wait().await;
            tokio::time::sleep(Duration::from_millis(40)).await;
            let err_text = stderr_drain.tail_string(240);
            let reason = if err_text.is_empty() {
                "首片超时或提前退出".to_string()
            } else {
                err_text
            };
            append_log_line(
                "WARN",
                "hls",
                &format!("HLS 管线 [{}] 失败，自动回退: {reason}", cand.label),
            );
            last_err = format!("{}: {reason}", cand.label);
        }

        Err(format!("点播 HLS 转码启动失败（{last_err}）"))
    }

    /// 轻量后台监督协程：仅读取本 `gen` 独占的 `ff_{gen}.m3u8` 追踪真实进度，锁内重读 `last_requested_seg` 杜绝 TOCTOU 误杀
    fn spawn_throttle_monitor(
        weak: Weak<Self>,
        gen: u64,
        start_seg: usize,
        highest_atomic: Arc<AtomicUsize>,
    ) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(350)).await;
                let Some(sess) = weak.upgrade() else {
                    break;
                };
                if sess.closed.load(Ordering::Acquire) {
                    break;
                }
                let scanned = sess.parse_worker_highest_seg(gen, start_seg);
                let prev = highest_atomic.fetch_max(scanned, Ordering::Relaxed);
                let hi = prev.max(scanned);

                let mut to_kill: Option<Child> = None;
                let mut should_exit_loop = false;
                {
                    let mut ws = sess.worker_state.lock().await;
                    let Some(ref mut w) = ws.worker else {
                        break;
                    };
                    if w.gen != gen || w.exited {
                        break;
                    }
                    // 锁内重读最新请求水位，杜绝锁外读陈旧值误杀刚推进的在途请求
                    let last_req = sess.last_requested_seg.load(Ordering::Acquire);
                    if let Some(ref mut c) = w.child {
                        if c.try_wait().ok().flatten().is_some() {
                            w.exited = true;
                            w.child = None;
                            should_exit_loop = true;
                        } else if hi >= last_req.saturating_add(MAX_AHEAD_SEGS) {
                            // 超前已达 96 秒（24 片），暂停转码保留全部已编分片，彻底杜绝写爆 18GB 系统盘
                            to_kill = w.child.take();
                            w.exited = true;
                            w.throttled = true;
                            sess.is_throttled.store(true, Ordering::Release);
                            should_exit_loop = true;
                        }
                    } else {
                        w.exited = true;
                        should_exit_loop = true;
                    }
                }
                if let Some(mut c) = to_kill {
                    let _ = c.kill().await;
                    let _ = c.wait().await;
                }
                if should_exit_loop {
                    sess.worker_notify.notify_waiters();
                    break;
                }
            }
        });
    }

    fn build_backend_candidates(&self, caps: &FfmpegCapabilities) -> Vec<BackendCandidate> {
        let want_hdr_map =
            (self.meta.is_hdr_pq_hlg || self.meta.is_dv_profile5) && !self.plan.preserve_hdr10;
        let disp_dims = self.meta.effective_display_dims();
        let is_4k_src = disp_dims.is_some_and(|(w, h)| w.max(h) >= 3000 || w.min(h) >= 1800);
        let cuda_ok = self.meta.can_use_cuda_full();
        let mut list = Vec::new();
        match self.plan.tier {
            PlaybackTier::DirectStream => {
                list.push(BackendCandidate {
                    effective_tier: PlaybackTier::DirectStream,
                    backend: TranscodeBackend::HybridHw,
                    use_hevc: false,
                    preserve_hdr10: false,
                    apply_zscale_tonemap: false,
                    label: "无损原画视频 + 320k AAC (fMP4 HLS)".to_string(),
                });
                if caps.is_hardware {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::HybridHw,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: format!("1080p 硬件兜底 ({} · fMP4 HLS)", caps.video_encoder),
                    });
                }
                list.push(BackendCandidate {
                    effective_tier: PlaybackTier::Transcode1080pH264,
                    backend: TranscodeBackend::CpuSafe,
                    use_hevc: false,
                    preserve_hdr10: false,
                    apply_zscale_tonemap: false,
                    label: "1080p 软编兜底 (libx264 · fMP4 HLS)".to_string(),
                });
            }
            PlaybackTier::Transcode4kHevc => {
                let hevc_name = caps.hevc_encoder.as_deref().unwrap_or("hevc");
                if self.plan.preserve_hdr10 && caps.hevc_10bit && caps.hevc_encoder.is_some() {
                    if caps.cuda_hevc_pipeline && cuda_ok {
                        list.push(BackendCandidate {
                            effective_tier: PlaybackTier::Transcode4kHevc,
                            backend: TranscodeBackend::CudaFull,
                            use_hevc: true,
                            preserve_hdr10: true,
                            apply_zscale_tonemap: false,
                            label: "4K HDR10 全 GPU 零拷贝 (CUDA+HEVC · fMP4 HLS)".to_string(),
                        });
                    }
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode4kHevc,
                        backend: TranscodeBackend::HybridHw,
                        use_hevc: true,
                        preserve_hdr10: true,
                        apply_zscale_tonemap: false,
                        label: format!("4K HDR10 HEVC 硬编 ({hevc_name} · fMP4 HLS)"),
                    });
                }
                if want_hdr_map && caps.vulkan_libplacebo_hevc && caps.hevc_encoder.is_some() {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode4kHevc,
                        backend: TranscodeBackend::VulkanPlaceboHw,
                        use_hevc: true,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: format!("4K HEVC Vulkan GPU 映射 ({hevc_name} · fMP4 HLS)"),
                    });
                }
                if !want_hdr_map
                    && !self.plan.preserve_hdr10
                    && caps.cuda_hevc_pipeline
                    && cuda_ok
                {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode4kHevc,
                        backend: TranscodeBackend::CudaFull,
                        use_hevc: true,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: "4K 全 GPU 零拷贝 (CUDA+HEVC · fMP4 HLS)".to_string(),
                    });
                }
                if caps.hevc_encoder.is_some() {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode4kHevc,
                        backend: TranscodeBackend::HybridHw,
                        use_hevc: true,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: self.meta.is_hdr_pq_hlg
                            && !self.plan.preserve_hdr10
                            && !is_4k_src
                            && caps.hdr_tonemap_filter,
                        label: format!("4K HEVC 硬件压码 ({hevc_name} · fMP4 HLS)"),
                    });
                }
                if want_hdr_map && caps.vulkan_libplacebo && caps.is_hardware {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::VulkanPlaceboHw,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: format!("1080p Vulkan GPU 映射兜底 ({} · fMP4 HLS)", caps.video_encoder),
                    });
                }
                if caps.cuda_full_pipeline && cuda_ok {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::CudaFull,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: "1080p 全 GPU 兜底 (CUDA+NVENC · fMP4 HLS)".to_string(),
                    });
                }
                list.push(BackendCandidate {
                    effective_tier: PlaybackTier::Transcode1080pH264,
                    backend: TranscodeBackend::CpuSafe,
                    use_hevc: false,
                    preserve_hdr10: false,
                    apply_zscale_tonemap: false,
                    label: "1080p 软编兜底 (libx264 · fMP4 HLS)".to_string(),
                });
            }
            PlaybackTier::Transcode1080pH264 | PlaybackTier::DirectPlay => {
                if want_hdr_map && caps.vulkan_libplacebo && caps.is_hardware {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::VulkanPlaceboHw,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: format!("1080p Vulkan GPU HDR 映射 ({} · fMP4 HLS)", caps.video_encoder),
                    });
                }
                if self.meta.is_hdr_pq_hlg
                    && !is_4k_src
                    && caps.hdr_tonemap_filter
                    && caps.is_hardware
                {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::HybridHw,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: true,
                        label: format!("1080p HDR 映射硬编 ({} · fMP4 HLS)", caps.video_encoder),
                    });
                }
                if caps.cuda_full_pipeline && cuda_ok {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::CudaFull,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: "1080p 全 GPU 转码 (CUDA+NVENC · fMP4 HLS)".to_string(),
                    });
                }
                if caps.is_hardware {
                    list.push(BackendCandidate {
                        effective_tier: PlaybackTier::Transcode1080pH264,
                        backend: TranscodeBackend::HybridHw,
                        use_hevc: false,
                        preserve_hdr10: false,
                        apply_zscale_tonemap: false,
                        label: format!("1080p 硬件转码 ({} · fMP4 HLS)", caps.video_encoder),
                    });
                }
                list.push(BackendCandidate {
                    effective_tier: PlaybackTier::Transcode1080pH264,
                    backend: TranscodeBackend::CpuSafe,
                    use_hevc: false,
                    preserve_hdr10: false,
                    apply_zscale_tonemap: false,
                    label: "1080p 兼容软编 (libx264 · fMP4 HLS)".to_string(),
                });
            }
        }
        list
    }

    /// 仅解析当前 worker 独占清单 `ff_{gen}.m3u8` 末条 `seg_{idx}.m4s` 获取本代际真实产出进度，
    /// 与磁盘上历史前方残留分片彻底物理隔离（解决回跳 Seek 后 350ms 误杀新 worker）
    fn parse_worker_highest_seg(&self, gen: u64, start_seg: usize) -> usize {
        let playlist = self.work_dir.join(format!("ff_{gen}.m3u8"));
        let Ok(content) = std::fs::read_to_string(&playlist) else {
            return start_seg;
        };
        let mut max_idx = start_seg;
        for line in content.lines().rev() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let file_part = t.rsplit(['/', '\\']).next().unwrap_or(t);
            if let Some(rest) = file_part
                .strip_prefix("seg_")
                .and_then(|r| r.strip_suffix(".m4s"))
            {
                if let Ok(idx) = rest.parse::<usize>() {
                    if idx >= start_seg && idx < self.total_segs {
                        max_idx = max_idx.max(idx);
                        break;
                    }
                }
            }
        }
        max_idx
    }

    /// 单向安全清理：
    /// 1) 仅删除严格 `< anchor_seg - KEEP_BEHIND_SEGS` 的历史已播分片，**严禁删除任何当前及前方已编分片**；
    /// 2) 仅当 `active_gen > 0` 时清理严格 `g < active_gen` 的历史 `init_{old}.mp4`、`ff_{old}.m3u8`（绝不误删门控启动中的新 `gen`！）。
    async fn evict_old_segments(&self, anchor_seg: usize, active_gen: u64) {
        let keep_floor = anchor_seg.saturating_sub(KEEP_BEHIND_SEGS);
        let Ok(mut rd) = tokio::fs::read_dir(&self.work_dir).await else {
            return;
        };
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            let path = entry.path();
            if let Some(rest) = s.strip_prefix("seg_").and_then(|r| r.strip_suffix(".m4s")) {
                if let Ok(idx) = rest.parse::<usize>() {
                    if idx < keep_floor {
                        let _ = tokio::fs::remove_file(&path).await;
                    }
                }
                continue;
            }
            if active_gen > 0 {
                if let Some(gen_s) = s.strip_prefix("init_").and_then(|r| r.strip_suffix(".mp4")) {
                    if let Ok(g) = gen_s.parse::<u64>() {
                        if g < active_gen {
                            let _ = tokio::fs::remove_file(&path).await;
                        }
                    }
                    continue;
                }
                if let Some(gen_s) = s.strip_prefix("ff_").and_then(|r| r.strip_suffix(".m3u8")) {
                    if let Ok(g) = gen_s.parse::<u64>() {
                        if g < active_gen {
                            let _ = tokio::fs::remove_file(&path).await;
                        }
                    }
                    continue;
                }
            }
            if s.ends_with(".tmp") {
                // 仅清理超过 60 秒的孤立临时文件，避免误删正在写入的原子替换文件
                let stale = entry
                    .metadata()
                    .await
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
                    .is_some_and(|age| age > Duration::from_secs(60));
                if stale {
                    let _ = tokio::fs::remove_file(&path).await;
                }
            }
        }
    }
}

/// 严格解析字幕路由键：仅允许 `"ext"`、`"emb-{n}"`、`"emb-{n}_{chunk}"`（`chunk` 必须为纯数字无冗余前导零且长度 ≤ 6 防溢出）
fn parse_sub_key(sub_key: &str) -> Option<(&str, Option<usize>)> {
    if sub_key == "ext" {
        return Some(("ext", None));
    }
    if let Some((base, chunk_s)) = sub_key.rsplit_once('_') {
        if !base.starts_with("emb-") {
            return None;
        }
        let sub_idx_s = &base[4..];
        if sub_idx_s.is_empty()
            || !sub_idx_s.bytes().all(|b| b.is_ascii_digit())
            || (sub_idx_s != "0" && sub_idx_s.starts_with('0'))
        {
            return None;
        }
        if chunk_s.is_empty()
            || chunk_s.len() > 6
            || !chunk_s.bytes().all(|b| b.is_ascii_digit())
            || (chunk_s != "0" && chunk_s.starts_with('0'))
        {
            return None;
        }
        let chunk = chunk_s.parse::<usize>().ok()?;
        return Some((base, Some(chunk)));
    }
    if let Some(sub_idx_s) = sub_key.strip_prefix("emb-") {
        if sub_idx_s.is_empty()
            || !sub_idx_s.bytes().all(|b| b.is_ascii_digit())
            || (sub_idx_s != "0" && sub_idx_s.starts_with('0'))
        {
            return None;
        }
        return Some((sub_key, None));
    }
    None
}

async fn write_file_atomic(tmp_path: &Path, dst_path: &Path, bytes: &[u8]) {
    if tokio::fs::write(tmp_path, bytes).await.is_ok()
        && tokio::fs::rename(tmp_path, dst_path).await.is_err()
    {
        let _ = tokio::fs::remove_file(dst_path).await;
        if tokio::fs::rename(tmp_path, dst_path).await.is_err() {
            let _ = tokio::fs::remove_file(tmp_path).await;
        }
    }
}

/// 规整 WebVTT 头部（注入 `X-TIMESTAMP-MAP`，同时保留原生 `.vtt` 的 `Kind:`/`Language:` 等合规头元数据）
fn ensure_vtt_header(raw: &str) -> String {
    let normalized = raw
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let trimmed = normalized.trim_start();
    if trimmed.is_empty() {
        return VTT_HEADER.to_string();
    }
    if trimmed.starts_with("WEBVTT") {
        let mut lines = trimmed.lines();
        let first_line = lines.next().unwrap_or("WEBVTT");
        let rest: String = lines.collect::<Vec<_>>().join("\n");
        if trimmed.contains("X-TIMESTAMP-MAP=") {
            return trimmed.to_string();
        }
        let rest_trimmed = rest.trim_start_matches('\n');
        if rest_trimmed.is_empty() {
            return VTT_HEADER.to_string();
        }
        // 检查首行后紧接的是否为头元数据行（如 `Kind: captions` / `Language: en`）
        let has_meta = rest
            .lines()
            .next()
            .is_some_and(|l| !l.trim().is_empty() && !l.contains("-->") && l.contains(':'));
        if has_meta {
            return format!("{first_line}\nX-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000\n{rest}");
        }
        return format!("{VTT_HEADER}{rest_trimmed}");
    }
    format!("{VTT_HEADER}{trimmed}")
}

/// 按 Cue 起始时间精确归属窗口 `[start_ms, end_ms)` 裁剪分段 WebVTT，彻底杜绝跨 60 秒边界双影叠字
fn filter_vtt_cues_by_start_window(vtt: &str, start_ms: u64, end_ms: Option<u64>) -> String {
    let normalized = vtt
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len().min(32768) + 64);
    out.push_str(VTT_HEADER);
    let lines: Vec<&str> = normalized.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some((s_ms, e_ms)) = parse_time_range_line(line) {
            i += 1;
            let mut body_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() {
                body_lines.push(lines[i]);
                i += 1;
            }
            let in_window = s_ms >= start_ms && end_ms.is_none_or(|end| s_ms < end);
            if in_window && e_ms > s_ms {
                let body = body_lines.join("\n");
                if !body.trim().is_empty() {
                    out.push_str(&format!(
                        "{} --> {}\n{}\n\n",
                        format_vtt_ms(s_ms),
                        format_vtt_ms(e_ms),
                        body
                    ));
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn build_hls_ffmpeg_args(
    video_path: &Path,
    tier: PlaybackTier,
    backend: TranscodeBackend,
    use_hevc: bool,
    preserve_hdr10: bool,
    start_seg: usize,
    audio_index: usize,
    meta: &TranscodeMediaMeta,
    caps: &FfmpegCapabilities,
    init_rel: &str,
    seg_pattern: &Path,
    playlist_path: &Path,
) -> Vec<String> {
    build_hls_ffmpeg_args_ext(
        video_path,
        tier,
        backend,
        use_hevc,
        preserve_hdr10,
        false,
        start_seg,
        audio_index,
        meta,
        caps,
        init_rel,
        seg_pattern,
        playlist_path,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_hls_ffmpeg_args_ext(
    video_path: &Path,
    tier: PlaybackTier,
    backend: TranscodeBackend,
    use_hevc: bool,
    preserve_hdr10: bool,
    apply_zscale_tonemap: bool,
    start_seg: usize,
    audio_index: usize,
    meta: &TranscodeMediaMeta,
    caps: &FfmpegCapabilities,
    init_rel: &str,
    seg_pattern: &Path,
    playlist_path: &Path,
) -> Vec<String> {
    let start_sec = start_seg as u64 * HLS_SEG_DURATION_SEC;
    let is_direct_stream = tier == PlaybackTier::DirectStream;
    let max_box = if use_hevc { (3840, 2160) } else { (1920, 1080) };
    let disp_dims = meta.effective_display_dims();
    let target_dims = compute_target_dims(disp_dims, max_box.0, max_box.1);
    let skip_scale = meta.rotation_deg.rem_euclid(360) == 0
        && target_dims.is_some()
        && target_dims == disp_dims;
    let (h264_level, _, fps_cap) = pick_h264_level_and_fps_cap(meta.fps);
    let safe_audio_index = if audio_index < meta.audio_track_channels.len() {
        audio_index
    } else {
        0
    };
    let src_audio_channels = meta
        .audio_track_channels
        .get(safe_audio_index)
        .copied()
        .unwrap_or(2);

    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
        "-probesize".to_string(),
        "32M".to_string(),
        "-analyzeduration".to_string(),
        "5000000".to_string(),
        "-fflags".to_string(),
        "+genpts+discardcorrupt".to_string(),
    ];

    if !is_direct_stream {
        match backend {
            TranscodeBackend::VulkanPlaceboHw => {
                args.extend([
                    "-init_hw_device".to_string(),
                    "vulkan=vk".to_string(),
                    "-filter_hw_device".to_string(),
                    "vk".to_string(),
                    "-hwaccel".to_string(),
                    "auto".to_string(),
                ]);
            }
            TranscodeBackend::CudaFull => {
                args.extend([
                    "-hwaccel".to_string(),
                    "cuda".to_string(),
                    "-hwaccel_output_format".to_string(),
                    "cuda".to_string(),
                ]);
            }
            TranscodeBackend::HybridHw => {
                args.extend(["-hwaccel".to_string(), "auto".to_string()]);
            }
            TranscodeBackend::CpuSafe => {}
        }
    }

    if start_sec > 0 {
        args.push("-ss".to_string());
        args.push(start_sec.to_string());
    }

    args.extend([
        "-i".to_string(),
        video_path.to_string_lossy().into_owned(),
        "-map".to_string(),
        "0:V:0".to_string(),
    ]);
    if meta.no_audio_stream {
        args.push("-an".to_string());
    } else {
        args.extend(["-map".to_string(), format!("0:a:{safe_audio_index}?")]);
    }
    if !is_direct_stream {
        if let Some(max_fps) = fps_cap {
            args.extend(["-r".to_string(), max_fps.to_string()]);
        }
    }
    args.extend([
        "-sn".to_string(),
        "-dn".to_string(),
        "-avoid_negative_ts".to_string(),
        "make_zero".to_string(),
        "-max_muxing_queue_size".to_string(),
        "4096".to_string(),
    ]);

    if is_direct_stream {
        args.extend(["-c:v".to_string(), "copy".to_string()]);
        if matches!(meta.video_codec.as_deref(), Some("hevc" | "h265")) {
            args.extend(["-tag:v".to_string(), "hvc1".to_string()]);
        }
    } else {
        // -g 略大于 4s 帧数避免 3.99s 提前切 GOP，全部关键帧由 -force_key_frames + 硬件强制 IDR 精准落在 4.000s 边界
        let eff_fps = fps_cap.map(|c| c as f32).or(meta.fps).unwrap_or(24.0);
        let gop =
            ((eff_fps as f64 * HLS_SEG_DURATION_SEC as f64).ceil() as u32 + 4).clamp(60, 260);
        args.extend([
            "-force_key_frames".to_string(),
            format!("expr:gte(t,n_forced*{HLS_SEG_DURATION_SEC})"),
        ]);

        if use_hevc {
            let hevc_enc = caps.hevc_encoder.as_deref().unwrap_or("hevc_nvenc");
            match backend {
                TranscodeBackend::VulkanPlaceboHw => {
                    args.extend([
                        "-vf".to_string(),
                        build_vulkan_placebo_vf(target_dims),
                        "-colorspace".to_string(),
                        "bt709".to_string(),
                        "-color_primaries".to_string(),
                        "bt709".to_string(),
                        "-color_trc".to_string(),
                        "bt709".to_string(),
                        "-color_range".to_string(),
                        "tv".to_string(),
                    ]);
                }
                TranscodeBackend::CudaFull => {
                    // 4K HEVC 全 GPU 零拷贝（10-bit HDR10 走 p010 + main10，8-bit SDR 走 nv12，全程 0 PCIe 帧回读）
                    let (tw, th) = target_dims.unwrap_or((3840, 2160));
                    let surf_fmt = if preserve_hdr10 { "p010" } else { "nv12" };
                    args.extend([
                        "-vf".to_string(),
                        format!("scale_cuda={tw}:{th}:format={surf_fmt}"),
                    ]);
                    if preserve_hdr10 {
                        args.extend(["-profile:v".to_string(), "main10".to_string()]);
                    }
                }
                _ => {
                    if preserve_hdr10 {
                        let trc = if meta.is_hlg {
                            "arib-std-b67"
                        } else {
                            "smpte2084"
                        };
                        let vf = build_software_or_hybrid_vf_ext(
                            target_dims,
                            skip_scale,
                            false,
                            meta.is_hlg,
                            "p010le",
                        );
                        args.extend([
                            "-vf".to_string(),
                            vf,
                            "-pix_fmt".to_string(),
                            "p010le".to_string(),
                            "-profile:v".to_string(),
                            "main10".to_string(),
                            "-colorspace".to_string(),
                            "bt2020nc".to_string(),
                            "-color_primaries".to_string(),
                            "bt2020".to_string(),
                            "-color_trc".to_string(),
                            trc.to_string(),
                            "-color_range".to_string(),
                            "tv".to_string(),
                        ]);
                    } else {
                        let vf = build_software_or_hybrid_vf_ext(
                            target_dims,
                            skip_scale,
                            apply_zscale_tonemap,
                            meta.is_hlg,
                            "nv12",
                        );
                        args.extend([
                            "-vf".to_string(),
                            vf,
                            "-pix_fmt".to_string(),
                            "nv12".to_string(),
                            "-colorspace".to_string(),
                            "bt709".to_string(),
                            "-color_primaries".to_string(),
                            "bt709".to_string(),
                            "-color_trc".to_string(),
                            "bt709".to_string(),
                            "-color_range".to_string(),
                            "tv".to_string(),
                        ]);
                    }
                }
            }
            args.extend([
                "-c:v".to_string(),
                hevc_enc.to_string(),
                "-tag:v".to_string(),
                "hvc1".to_string(),
                "-b:v".to_string(),
                "18M".to_string(),
                "-maxrate".to_string(),
                "24M".to_string(),
                "-bufsize".to_string(),
                "36M".to_string(),
                "-g".to_string(),
                gop.to_string(),
            ]);
            match hevc_enc {
                "hevc_nvenc" => {
                    args.extend([
                        "-preset".to_string(),
                        "p3".to_string(),
                        "-forced-idr".to_string(),
                        "1".to_string(),
                        "-no-scenecut".to_string(),
                        "1".to_string(),
                    ]);
                }
                "hevc_qsv" => {
                    args.extend(["-forced_idr".to_string(), "1".to_string()]);
                }
                "hevc_amf" => {
                    args.extend([
                        "-forced_idr".to_string(),
                        "1".to_string(),
                        "-gops_per_idr".to_string(),
                        "1".to_string(),
                    ]);
                }
                _ => {}
            }
        } else {
            let enc = if backend == TranscodeBackend::CpuSafe {
                "libx264"
            } else {
                caps.video_encoder.as_str()
            };
            match backend {
                TranscodeBackend::VulkanPlaceboHw => {
                    args.extend([
                        "-vf".to_string(),
                        build_vulkan_placebo_vf(target_dims),
                        "-colorspace".to_string(),
                        "bt709".to_string(),
                        "-color_primaries".to_string(),
                        "bt709".to_string(),
                        "-color_trc".to_string(),
                        "bt709".to_string(),
                        "-color_range".to_string(),
                        "tv".to_string(),
                    ]);
                }
                TranscodeBackend::CudaFull => {
                    // 全 GPU CUDA 表面严禁附加输出级 -colorspace/-color_range，否则 FFmpeg 7+ 会插入软件 auto_scale_0 触发 -40 失败
                    let (tw, th) = target_dims.unwrap_or((1920, 1080));
                    args.extend([
                        "-vf".to_string(),
                        format!("scale_cuda={tw}:{th}:format=nv12"),
                    ]);
                }
                TranscodeBackend::HybridHw | TranscodeBackend::CpuSafe => {
                    let pix = if enc == "libx264" { "yuv420p" } else { "nv12" };
                    let vf = build_software_or_hybrid_vf_ext(
                        target_dims,
                        skip_scale,
                        apply_zscale_tonemap,
                        meta.is_hlg,
                        pix,
                    );
                    args.extend([
                        "-vf".to_string(),
                        vf,
                        "-pix_fmt".to_string(),
                        pix.to_string(),
                        "-colorspace".to_string(),
                        "bt709".to_string(),
                        "-color_primaries".to_string(),
                        "bt709".to_string(),
                        "-color_trc".to_string(),
                        "bt709".to_string(),
                        "-color_range".to_string(),
                        "tv".to_string(),
                    ]);
                }
            }

            match enc {
                "h264_nvenc" => {
                    args.extend([
                        "-c:v".to_string(),
                        "h264_nvenc".to_string(),
                        "-preset".to_string(),
                        "p3".to_string(),
                        "-profile:v".to_string(),
                        "high".to_string(),
                        "-level".to_string(),
                        h264_level.to_string(),
                        "-b:v".to_string(),
                        "10M".to_string(),
                        "-maxrate".to_string(),
                        "14M".to_string(),
                        "-bufsize".to_string(),
                        "20M".to_string(),
                        "-forced-idr".to_string(),
                        "1".to_string(),
                        "-no-scenecut".to_string(),
                        "1".to_string(),
                        "-g".to_string(),
                        gop.to_string(),
                    ]);
                }
                "h264_qsv" => {
                    args.extend([
                        "-c:v".to_string(),
                        "h264_qsv".to_string(),
                        "-b:v".to_string(),
                        "10M".to_string(),
                        "-maxrate".to_string(),
                        "14M".to_string(),
                        "-bufsize".to_string(),
                        "20M".to_string(),
                        "-forced_idr".to_string(),
                        "1".to_string(),
                        "-g".to_string(),
                        gop.to_string(),
                    ]);
                }
                "h264_amf" => {
                    args.extend([
                        "-c:v".to_string(),
                        "h264_amf".to_string(),
                        "-b:v".to_string(),
                        "10M".to_string(),
                        "-maxrate".to_string(),
                        "14M".to_string(),
                        "-bufsize".to_string(),
                        "20M".to_string(),
                        "-forced_idr".to_string(),
                        "1".to_string(),
                        "-g".to_string(),
                        gop.to_string(),
                    ]);
                }
                _ => {
                    args.extend([
                        "-c:v".to_string(),
                        "libx264".to_string(),
                        "-preset".to_string(),
                        "superfast".to_string(),
                        "-profile:v".to_string(),
                        "high".to_string(),
                        "-level".to_string(),
                        h264_level.to_string(),
                        "-crf".to_string(),
                        "21".to_string(),
                        "-maxrate".to_string(),
                        "12M".to_string(),
                        "-bufsize".to_string(),
                        "18M".to_string(),
                        "-sc_threshold".to_string(),
                        "0".to_string(),
                        "-g".to_string(),
                        gop.to_string(),
                    ]);
                }
            }
        }
    }

    if !meta.no_audio_stream {
        let resample_tail = if is_direct_stream {
            "aresample=async=1"
        } else {
            "aresample=async=1:first_pts=0"
        };
        let af_expr = if src_audio_channels >= 6 {
            format!(
                "pan=stereo|FL<0.5*FL+0.707*FC+0.35*BL+0.35*SL+0.25*LFE|FR<0.5*FR+0.707*FC+0.35*BR+0.35*SR+0.25*LFE,{resample_tail}"
            )
        } else {
            resample_tail.to_string()
        };
        args.extend([
            "-af".to_string(),
            af_expr,
            "-c:a".to_string(),
            "aac".to_string(),
            "-ac".to_string(),
            "2".to_string(),
            "-ar".to_string(),
            "48000".to_string(),
            "-b:a".to_string(),
            "320k".to_string(),
        ]);
    }
    args.extend([
        "-output_ts_offset".to_string(),
        start_sec.to_string(),
        "-f".to_string(),
        "hls".to_string(),
        "-hls_time".to_string(),
        HLS_SEG_DURATION_SEC.to_string(),
        "-hls_list_size".to_string(),
        "0".to_string(),
        "-hls_segment_type".to_string(),
        "fmp4".to_string(),
        "-hls_flags".to_string(),
        "independent_segments+temp_file".to_string(),
        "-hls_fmp4_init_filename".to_string(),
        init_rel.to_string(),
        "-start_number".to_string(),
        start_seg.to_string(),
        "-hls_segment_filename".to_string(),
        seg_pattern.to_string_lossy().into_owned(),
        playlist_path.to_string_lossy().into_owned(),
    ]);
    args
}

/// 将任意常见编码的外挂字幕（UTF-8 / 有无 BOM UTF-16 LE/BE / GB18030 / Big5）规范转换为标准 UTF-8 WebVTT
pub fn convert_subtitle_bytes_to_vtt(raw: &[u8], ext: &str) -> String {
    let text = decode_subtitle_text(raw);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lower_ext = ext.trim().to_ascii_lowercase();

    if lower_ext == "vtt" {
        return ensure_vtt_header(&normalized);
    }

    if lower_ext == "ass" || lower_ext == "ssa" {
        return convert_ass_to_vtt(&normalized);
    }

    convert_srt_to_vtt(&normalized)
}

/// 按偏移秒数平移 WebVTT 所有字幕时间轴（向下兼容包装）
pub fn shift_vtt_timestamps(vtt: &str, offset_sec: u64) -> String {
    shift_vtt_timestamps_ms(vtt, offset_sec.saturating_mul(1000))
}

/// 按精确毫秒偏移平移 WebVTT 所有字幕时间轴（用于 `DirectStream` 对齐 `-noaccurate_seek` 真实前向关键帧 `actual_kf_ms`）
pub fn shift_vtt_timestamps_ms(vtt: &str, offset_ms: u64) -> String {
    if offset_ms == 0 {
        return ensure_vtt_header(vtt);
    }
    let normalized = vtt
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len() + 64);
    out.push_str(VTT_HEADER);

    let mut cues: Vec<(u64, u64, String)> = Vec::new();
    let lines: Vec<&str> = normalized.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some((s_ms, e_ms)) = parse_time_range_line(line) {
            i += 1;
            let mut body_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() {
                body_lines.push(lines[i]);
                i += 1;
            }
            if e_ms > offset_ms {
                let ns = s_ms.saturating_sub(offset_ms);
                let ne = e_ms.saturating_sub(offset_ms);
                let body = body_lines.join("\n");
                if !body.trim().is_empty() && ne > ns {
                    cues.push((ns, ne, body));
                }
            }
        } else {
            i += 1;
        }
    }

    for (s, e, body) in cues {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_ms(s),
            format_vtt_ms(e),
            body
        ));
    }
    out
}

fn decode_subtitle_text(raw: &[u8]) -> String {
    if let Some(rest) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(rest);
        return cow.into_owned();
    }
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(rest);
        return cow.into_owned();
    }

    // 检测无 BOM 的 UTF-16LE / UTF-16BE（防止含大量 NUL 字节通过 from_utf8 破坏 WebVTT）
    if raw.len() >= 4 {
        let sample = &raw[..raw.len().min(512)];
        let pairs = sample.len() / 2;
        if pairs >= 2 {
            let mut even_nul = 0usize;
            let mut odd_nul = 0usize;
            for idx in 0..pairs {
                if sample[idx * 2] == 0 {
                    even_nul += 1;
                }
                if sample[idx * 2 + 1] == 0 {
                    odd_nul += 1;
                }
            }
            if odd_nul * 3 >= pairs && even_nul * 4 < pairs {
                let (cow, _, _) = encoding_rs::UTF_16LE.decode(raw);
                return cow.into_owned();
            }
            if even_nul * 3 >= pairs && odd_nul * 4 < pairs {
                let (cow, _, _) = encoding_rs::UTF_16BE.decode(raw);
                return cow.into_owned();
            }
        }
    }

    if let Ok(utf8) = std::str::from_utf8(raw) {
        return utf8.to_string();
    }

    // 统一用常见汉字可读性 + 非法字符惩罚评分择优（不因 Big5 含单个 HKSCS 扩展字就短路判给 GB18030）
    let (gb_cow, _, gb_err) = encoding_rs::GB18030.decode(raw);
    let (b5_cow, _, b5_err) = encoding_rs::BIG5.decode(raw);
    if !b5_err && gb_err {
        return b5_cow.into_owned();
    }
    let gb_score = score_cjk_readability(&gb_cow);
    let b5_score = score_cjk_readability(&b5_cow);
    if b5_score > gb_score + 6 {
        b5_cow.into_owned()
    } else {
        gb_cow.into_owned()
    }
}

fn score_cjk_readability(s: &str) -> i32 {
    const COMMON_SC: &str = "的一是不了在人有我他这个们中来上大为和国地到以说时要就出会可也你对生能而子那得于着下自之年过发后作里用道行所然家种事成方多经么去法学如都同现当没动面起看定天分还进好小部其些主样理心她本前开但因只从想实日军者意无力它与长把机十民第公此已工使情明性知全三又关点正业外将两高间由问很最重并物手应战向头文体政美相见被利什二等产或新己制身果加西斯月话合回特代内信表化老给世位次度门任常先海通教儿原东声提立及比员解水名真论处走义各入几口认条平系气题活尔更别打女变四神总何电数安少报才结反受目太量再感建务做接必场件计管期市直德资命山金指克许统区保至队形社便空决治展马科司五基眼书非则听白却界达光放强即像难且权思王象完设式色路记南品住告类求据程北边死张该交规万取拉格望觉术领共确传师观清今切院让识候带导争运笑飞风步改收根干造言联持组每济车亲极林服快办议往元英士证近失转夫令准布始怎呢存未远叫台单影具罗字爱击流备兵连调深商算质团红集百需价格";
    const COMMON_TC: &str = "的一是不了在人有我他這個們中來上大為和國地到以說時要就出會可也你對生能而子那得於著下自之年過發後作裡用道行所然家種事成方多經麼去法學如都同現當沒動面起看定天分還進好小部其些主樣理心她本前開但因只從想實日軍者意無力它與長把機十民第公此已工使情明性知全三又關點正業外將兩高間由問很最重並物手應戰向頭文體政美相見被利什二等產或新己制身果加西斯月話合回特代內信表化老給世位次度門任常先海通教兒原東聲提立及比員解水名真論處走義各入幾口認條平系氣題活爾更別打女變四神總何電數安少報才結反受目太量再感建務做接必場件計管期市直德資命山金指克許統區保至隊形社便空決治展馬科司五基眼書非則聽白卻界達光放強即像難且權思王象完設式色路記南品住告類求據程北邊死張該交規萬取拉格望覺術領共確傳師觀清今切院讓識候帶導爭運笑飛風步改收根幹造言聯持組每濟車親極林服快辦議往元英士證近失轉夫令準布始怎呢存未遠叫台單影具羅字愛擊流備兵連調深商算質團紅集百需價格這為說會對個們來國時過發後裡種經麼學現當沒動還進樣開實軍無長機關點業將兩間問並應戰頭體見產話內給門兒東聲員論處義幾認條氣題活爾別變總電數報結計區隊決馬書非聽卻達強難權設路記類據邊張該規萬覺術領確傳師觀讓識帶導爭運飛風改幹聯組濟車親極辦議往證轉準始單羅愛擊備連調商質團紅";
    let mut score = 0i32;
    let mut sampled = 0usize;
    for ch in s.chars() {
        if sampled >= 1500 {
            break;
        }
        if ch == '\u{FFFD}' {
            score -= 8;
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            sampled += 1;
            if COMMON_TC.contains(ch) && !COMMON_SC.contains(ch) {
                score += 3;
            } else if COMMON_SC.contains(ch) {
                score += 1;
            } else {
                score -= 1;
            }
        }
    }
    score
}

fn convert_srt_to_vtt(srt: &str) -> String {
    let mut out = String::with_capacity(srt.len() + 64);
    out.push_str(VTT_HEADER);
    let lines: Vec<&str> = srt.trim_start_matches('\u{feff}').lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some((start_ms, end_ms)) = parse_time_range_line(trimmed) {
            i += 1;
            let mut body_lines = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() {
                let cleaned = strip_ass_override_tags(lines[i]);
                body_lines.push(cleaned);
                i += 1;
            }
            let body = body_lines.join("\n");
            let body_trimmed = body.trim();
            if !body_trimmed.is_empty() {
                out.push_str(&format!(
                    "{} --> {}\n{}\n\n",
                    format_vtt_ms(start_ms),
                    format_vtt_ms(end_ms),
                    body_trimmed
                ));
            }
        } else {
            i += 1;
        }
    }
    out
}

fn parse_time_range_line(line: &str) -> Option<(u64, u64)> {
    let (left, right_all) = line.split_once("-->")?;
    let start_ms = parse_flexible_timestamp_ms(left.trim())?;
    // 剥离 SRT 坐标尾缀（如 `X1:40 X2:600 Y1:20 Y2:50`）及其他非时间 token
    let right_token = right_all.split_whitespace().next()?;
    let end_ms = parse_flexible_timestamp_ms(right_token)?;
    Some((start_ms, end_ms))
}

fn parse_flexible_timestamp_ms(raw: &str) -> Option<u64> {
    let cleaned = raw.trim().replace(',', ".");
    let mut parts = cleaned.split(':');
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    let p3 = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (h, m, s_part) = if let Some(s) = p3 {
        (p1.parse::<u64>().ok()?, p2.parse::<u64>().ok()?, s)
    } else {
        (0u64, p1.parse::<u64>().ok()?, p2)
    };
    if m >= 60 {
        return None;
    }
    let (sec_s, frac_s) = s_part.split_once('.').unwrap_or((s_part, ""));
    let sec: u64 = sec_s.parse().ok()?;
    if sec >= 60 {
        return None;
    }
    let ms = parse_frac_to_ms(frac_s)?;
    Some(((h * 3600) + (m * 60) + sec) * 1000 + ms)
}

fn parse_frac_to_ms(frac: &str) -> Option<u64> {
    if frac.is_empty() {
        return Some(0);
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits: String = frac.chars().take(3).collect();
    let val: u64 = digits.parse().ok()?;
    let scaled = match digits.len() {
        1 => val * 100,
        2 => val * 10,
        _ => val,
    };
    Some(scaled)
}

fn format_vtt_ms(total_ms: u64) -> String {
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let s = total_sec % 60;
    let m = (total_sec / 60) % 60;
    let h = total_sec / 3600;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

fn convert_ass_to_vtt(ass: &str) -> String {
    let mut in_events = false;
    let mut start_col: usize = 1;
    let mut end_col: usize = 2;
    let mut text_col: usize = 9;
    let mut total_cols: usize = 10;
    let mut cues: Vec<(u64, u64, usize, String)> = Vec::new();

    for (line_idx, line) in ass.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_events = trimmed.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if in_events {
            if let Some(fmt_rest) = trimmed
                .strip_prefix("Format:")
                .or_else(|| trimmed.strip_prefix("format:"))
            {
                let cols: Vec<String> = fmt_rest
                    .split(',')
                    .map(|c| c.trim().to_ascii_lowercase())
                    .collect();
                if let (Some(sc), Some(ec), Some(tc)) = (
                    cols.iter().position(|c| c == "start"),
                    cols.iter().position(|c| c == "end"),
                    cols.iter().position(|c| c == "text"),
                ) {
                    start_col = sc;
                    end_col = ec;
                    text_col = tc;
                    total_cols = cols.len().max(tc + 1);
                }
                continue;
            }
        }

        let Some(rest) = trimmed
            .strip_prefix("Dialogue:")
            .or_else(|| trimmed.strip_prefix("dialogue:"))
        else {
            continue;
        };
        let parts: Vec<&str> = rest.splitn(total_cols, ',').collect();
        if parts.len() <= text_col || parts.len() <= start_col || parts.len() <= end_col {
            continue;
        }
        let Some(start_ms) = parse_flexible_timestamp_ms(parts[start_col]) else {
            continue;
        };
        let Some(end_ms) = parse_flexible_timestamp_ms(parts[end_col]) else {
            continue;
        };
        let body_raw = parts[text_col];
        // 过滤 ASS 矢量绘图指令行（`{\p1}m 0 0 l 100 ...`），防止动漫/特效字幕刷满屏坐标乱码
        if is_ass_vector_drawing(body_raw) {
            continue;
        }
        let body_raw_lines = strip_ass_override_tags(body_raw)
            .replace("\\N", "\n")
            .replace("\\n", "\n")
            .replace("\\h", " ");
        // 过滤连续空行（如动漫双语字幕常见的 `\N\N`），防止在 WebVTT 中截断 Cue 丢弃后半句
        let body: String = body_raw_lines
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let body_trimmed = body.trim();
        if !body_trimmed.is_empty() && end_ms > start_ms {
            cues.push((start_ms, end_ms, line_idx, body_trimmed.to_string()));
        }
    }

    // 规范按 (start_ms, end_ms, 原始行序) 稳定排序，满足 WebVTT 单调递增要求
    cues.sort_by_key(|(s, e, idx, _)| (*s, *e, *idx));

    let mut out = String::with_capacity(ass.len().min(65536) + 64);
    out.push_str(VTT_HEADER);
    for (s, e, _, body) in cues {
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_ms(s),
            format_vtt_ms(e),
            body
        ));
    }
    out
}

fn is_ass_vector_drawing(raw: &str) -> bool {
    let mut rest = raw;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            break;
        };
        let tag_block = &after[..close];
        // 匹配 `\p1` ~ `\p9`（非 `\p0`、非 `\pos`、非 `\pbo`）
        let bytes = tag_block.as_bytes();
        for idx in 0..bytes.len() {
            if bytes[idx] == b'\\'
                && idx + 2 < bytes.len()
                && (bytes[idx + 1] == b'p' || bytes[idx + 1] == b'P')
                && (b'1'..=b'9').contains(&bytes[idx + 2])
            {
                let next_ok = idx + 3 >= bytes.len() || !bytes[idx + 3].is_ascii_alphabetic();
                if next_ok {
                    return true;
                }
            }
        }
        rest = &after[close + 1..];
    }
    false
}

/// 仅剥离成对闭合的 `{...}` 样式标签；遇到正文未闭合的 `{` 安全保留不吞后半句
fn strip_ass_override_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}') {
            rest = &after[close + 1..];
        } else {
            // 未闭合的 `{` 当普通正文字符保留
            out.push('{');
            rest = after;
            break;
        }
    }
    out.push_str(rest);
    out
}

/// 仅供测试或元数据构造使用的精简字幕项预览辅助
pub fn summarize_hls_subtitles(
    external_sub: bool,
    embedded: &[ProbedSubtitleTrack],
) -> Vec<String> {
    let mut labels = Vec::new();
    if external_sub {
        labels.push("外挂字幕".to_string());
    }
    for s in embedded.iter().filter(|t| t.is_text) {
        labels.push(s.label.clone());
    }
    labels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::{PlaybackTier, StreamProtocol};
    use crate::transcode::MediaTranscodeMode;

    #[test]
    fn converts_gbk_big5_utf16_srt_and_ass_cleanly_to_utf8_webvtt() {
        // 1. GBK + 非标单小时/1位毫秒 + X1 坐标尾缀 + 正文含 -->
        let srt_zh = "1\r\n0:00:01,5 --> 0:00:04,25 X1:40 X2:600 Y1:20 Y2:50\r\n{\\an8}你好 --> 影院！\r\n";
        let (gbk_bytes, _, _) = encoding_rs::GB18030.encode(srt_zh);
        let vtt = convert_subtitle_bytes_to_vtt(&gbk_bytes, "srt");
        assert!(vtt.starts_with("WEBVTT\nX-TIMESTAMP-MAP="));
        assert!(vtt.contains("00:00:01.500 --> 00:00:04.250"));
        assert!(vtt.contains("你好 --> 影院！"));
        assert!(!vtt.contains("X1:40"));
        assert!(!vtt.contains("\\an8"));

        // 2. 无 BOM UTF-16LE 自动识别
        let u16_src = "1\n00:00:02,000 --> 00:00:05,000\nHello UTF16\n";
        let u16le: Vec<u8> = u16_src.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let u16_vtt = convert_subtitle_bytes_to_vtt(&u16le, "srt");
        assert!(u16_vtt.contains("00:00:02.000 --> 00:00:05.000"));
        assert!(u16_vtt.contains("Hello UTF16"));
        assert!(!u16_vtt.contains('\0'));

        // 3. ASS 动态 Format 列位 + 1位小数(.5=500ms) + 过滤 {\p1} 绘图 + 乱序排序 + 未闭合 `{`
        let ass = "[Events]\nFormat: Start, End, Style, Text\nDialogue: 0:00:10.5,0:00:12.0,Default,后出现但排前面\nDialogue: 0:00:02.5,0:00:04.0,Default,{\\p1}m 0 0 l 100 100{\\p0}\nDialogue: 0:00:01.5,0:00:03.25,Default,{\\an8}第一句，含{未闭合\n";
        let ass_vtt = convert_subtitle_bytes_to_vtt(ass.as_bytes(), "ass");
        assert!(ass_vtt.contains("00:00:01.500 --> 00:00:03.250"));
        assert!(ass_vtt.contains("00:00:10.500 --> 00:00:12.000"));
        assert!(ass_vtt.contains("第一句，含{未闭合"));
        assert!(!ass_vtt.contains("m 0 0 l 100"), "矢量绘图指令行必须被过滤");
        let pos1 = ass_vtt.find("00:00:01.500").unwrap();
        let pos2 = ass_vtt.find("00:00:10.500").unwrap();
        assert!(pos1 < pos2, "ASS 乱序条目必须按时间单调排序");

        // 4. WebVTT 时间轴平移（用于 DirectStream 续播偏移对齐）
        let shifted = shift_vtt_timestamps(&ass_vtt, 10);
        assert!(!shifted.contains("第一句"), "偏移前旧字幕应被过滤");
        assert!(shifted.contains("00:00:00.500 --> 00:00:02.000"));
        assert!(shifted.contains("后出现但排前面"));
    }

    #[test]
    fn renders_deterministic_vod_master_media_and_chunked_subtitle_playlists() {
        let meta = TranscodeMediaMeta {
            duration_sec: 150,
            file_size_bytes: 512 * 1024 * 1024, // >= 256 MB 触发 60s 分段内嵌字幕
            fps: Some(23.976),
            video_codec: Some("hevc".into()),
            src_dims: Some((3840, 2160)),
            subtitle_tracks: vec![ProbedSubtitleTrack {
                sub_index: 0,
                stream_index: 2,
                codec: "subrip".into(),
                language: "chi".into(),
                title: "简体中文".into(),
                label: "简体中文".into(),
                is_text: true,
                is_default: true,
            }],
            ..TranscodeMediaMeta::default()
        };
        let plan = PlaybackPlan {
            tier: PlaybackTier::Transcode4kHevc,
            protocol: StreamProtocol::VodHls,
            effective_mode: MediaTranscodeMode::Compat4k,
            preserve_hdr10: false,
            label: "4K HEVC".into(),
            reason: "test".into(),
        };
        let sess = HlsSession::create(
            format!("unit-{}", uuid::Uuid::new_v4().simple()),
            PathBuf::from("dummy.mkv"),
            Some(PathBuf::from("movie.eng.srt")),
            meta,
            plan,
            99, // 越界应自动钳制为 0
            60,
        )
        .unwrap();
        assert_eq!(sess.audio_index, 0);
        assert_eq!(sess.initial_seg, 15);

        let master = sess.render_master_playlist();
        assert!(master.contains("CLOSED-CAPTIONS=NONE"));
        assert!(master.contains("CODECS=\"hvc1."));
        assert!(master.contains("LANGUAGE=\"en\""), "英文外挂字幕不应硬编码成 zh");
        assert!(master.contains("URI=\"sub/emb-0.m3u8\""));

        let sub_pl = sess.render_subtitle_playlist("emb-0").unwrap();
        assert!(sub_pl.contains("#EXT-X-TARGETDURATION:60"));
        assert!(sub_pl.contains("emb-0_0.vtt"));
        assert!(sub_pl.contains("emb-0_2.vtt"));
    }

    #[test]
    fn hls_ffmpeg_args_enforce_hardware_idr_map_upper_v_and_clamp_audio() {
        let caps = FfmpegCapabilities {
            available: true,
            ffmpeg_path: Some("ffmpeg.exe".into()),
            ffprobe_path: Some("ffprobe.exe".into()),
            video_encoder: "h264_nvenc".into(),
            is_hardware: true,
            cuda_full_pipeline: true,
            cuda_hevc_pipeline: true,
            hdr_tonemap_filter: true,
            hevc_encoder: Some("hevc_nvenc".into()),
            hevc_10bit: true,
            vulkan_libplacebo: true,
            vulkan_libplacebo_hevc: true,
        };
        let meta = TranscodeMediaMeta {
            duration_sec: 7200,
            fps: Some(23.976),
            src_dims: Some((3840, 2160)),
            audio_track_channels: vec![6, 2],
            ..TranscodeMediaMeta::default()
        };
        let args = build_hls_ffmpeg_args(
            Path::new("movie.mkv"),
            PlaybackTier::Transcode4kHevc,
            TranscodeBackend::HybridHw,
            true,
            false,
            10,
            5, // 越界钳制为 0
            &meta,
            &caps,
            "init_1.mp4",
            Path::new("seg_%d.m4s"),
            Path::new("ff_1.m3u8"),
        );
        assert!(args.contains(&"0:V:0".to_string()));
        assert!(args.contains(&"0:a:0?".to_string()));
        assert!(args.contains(&"-forced-idr".to_string()));
        assert!(args.contains(&"-no-scenecut".to_string()));
        assert!(args.contains(&"nv12".to_string()));
    }

    #[tokio::test]
    async fn evict_old_segments_never_deletes_ahead_segments_and_cleans_stale_meta() {
        let meta = TranscodeMediaMeta {
            duration_sec: 400,
            ..TranscodeMediaMeta::default()
        };
        let plan = PlaybackPlan {
            tier: PlaybackTier::Transcode1080pH264,
            protocol: StreamProtocol::VodHls,
            effective_mode: MediaTranscodeMode::Compat1080p,
            preserve_hdr10: false,
            label: "1080p".into(),
            reason: "test".into(),
        };
        let sess = HlsSession::create(
            format!("evict-{}", uuid::Uuid::new_v4().simple()),
            PathBuf::from("dummy.mkv"),
            None,
            meta,
            plan,
            0,
            0,
        )
        .unwrap();

        for idx in [0usize, 5, 19, 20, 30, 50, 80] {
            std::fs::write(sess.seg_path(idx), b"data").unwrap();
        }
        std::fs::write(sess.work_dir.join("init_1.mp4"), b"old").unwrap();
        std::fs::write(sess.work_dir.join("init_2.mp4"), b"cur").unwrap();
        std::fs::write(sess.work_dir.join("ff_1.m3u8"), b"old").unwrap();
        std::fs::write(sess.work_dir.join("ff_2.m3u8"), b"cur").unwrap();

        // anchor=30, KEEP_BEHIND=10 => 只删 < 20，严禁删 30/50/80 等前方已编分片
        sess.evict_old_segments(30, 2).await;
        assert!(!sess.seg_path(0).exists());
        assert!(!sess.seg_path(19).exists());
        assert!(sess.seg_path(20).exists());
        assert!(sess.seg_path(30).exists());
        assert!(sess.seg_path(50).exists(), "严禁删除前方已编分片 50");
        assert!(sess.seg_path(80).exists(), "严禁删除前方已编分片 80");
        assert!(!sess.work_dir.join("init_1.mp4").exists());
        assert!(sess.work_dir.join("init_2.mp4").exists());
        assert!(!sess.work_dir.join("ff_1.m3u8").exists());
        assert!(sess.work_dir.join("ff_2.m3u8").exists());

        // active_gen == 0（门控启动窗口）绝不能误删刚写出的 init_2.mp4 / ff_2.m3u8
        sess.evict_old_segments(30, 0).await;
        assert!(sess.work_dir.join("init_2.mp4").exists());
        assert!(sess.work_dir.join("ff_2.m3u8").exists());

        // 解析专属 ff_{gen}.m3u8 进度不受历史残留 seg_80 污染
        std::fs::write(
            sess.work_dir.join("ff_3.m3u8"),
            "#EXTM3U\n#EXTINF:4.0,\nseg_10.m4s\n#EXTINF:4.0,\nseg_11.m4s\n",
        )
        .unwrap();
        assert_eq!(sess.parse_worker_highest_seg(3, 10), 11);

        sess.stop_and_cleanup().await;
    }

    #[test]
    fn subtitle_key_validation_and_chunk_window_dedup_and_ass_empty_lines() {
        assert_eq!(parse_sub_key("ext"), Some(("ext", None)));
        assert_eq!(parse_sub_key("emb-0"), Some(("emb-0", None)));
        assert_eq!(parse_sub_key("emb-0_12"), Some(("emb-0", Some(12))));
        assert_eq!(parse_sub_key("emb-0_+1"), None);
        assert_eq!(parse_sub_key("emb-0_001"), None);
        assert_eq!(parse_sub_key("emb-0_999999999999"), None);
        assert_eq!(parse_sub_key("ext_0"), None);

        // 跨 60s 边界按起时 [start_ms, end_ms) 唯一归属，防双影叠字
        let sample_vtt = "WEBVTT\n\n00:00:58.000 --> 00:01:01.500\n跨边界句\n\n00:01:00.200 --> 00:01:03.000\n第二分钟首句\n";
        let chunk0 = filter_vtt_cues_by_start_window(sample_vtt, 0, Some(60_000));
        let chunk1 = filter_vtt_cues_by_start_window(sample_vtt, 60_000, Some(120_000));
        assert!(chunk0.contains("跨边界句") && !chunk0.contains("第二分钟首句"));
        assert!(!chunk1.contains("跨边界句") && chunk1.contains("第二分钟首句"));

        // ASS 连续 \N\N 不产生空行截断 Cue
        let ass_dbl = "[Events]\nFormat: Start, End, Text\nDialogue: 0:00:01.0,0:00:04.0,中文字幕\\N\\NEnglish line\n";
        let vtt = convert_subtitle_bytes_to_vtt(ass_dbl.as_bytes(), "ass");
        assert!(vtt.contains("中文字幕\nEnglish line"));
        assert!(!vtt.contains("中文字幕\n\nEnglish line"));
    }

    #[tokio::test]
    async fn silent_60fps_video_omits_aac_codec_and_slices_cleanly_with_real_ffmpeg() {
        let meta = TranscodeMediaMeta {
            duration_sec: 3,
            fps: Some(60.0),
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv420p".into()),
            src_dims: Some((2160, 3840)),
            no_audio_stream: true,
            ..TranscodeMediaMeta::default()
        };
        let plan = PlaybackPlan {
            tier: PlaybackTier::Transcode1080pH264,
            protocol: StreamProtocol::VodHls,
            effective_mode: MediaTranscodeMode::Compat1080p,
            preserve_hdr10: false,
            label: "1080p".into(),
            reason: "test".into(),
        };
        let caps = detect_ffmpeg_capabilities();

        // 1. 纯逻辑契约断言：竖屏对称分辨率 1080x1920 + Level 4.2 (avc1.64002a) + 无音轨禁写 mp4a.40.2 与 -c:a
        let args = build_hls_ffmpeg_args_ext(
            Path::new("silent_60.mp4"),
            PlaybackTier::Transcode1080pH264,
            TranscodeBackend::HybridHw,
            false,
            false,
            false,
            0,
            0,
            &meta,
            &caps,
            "init_1.mp4",
            Path::new("seg_%d.m4s"),
            Path::new("ff_1.m3u8"),
        );
        assert!(args.contains(&"-an".to_string()));
        assert!(!args.contains(&"-c:a".to_string()));
        let lvl_idx = args.iter().position(|a| a == "-level").unwrap();
        assert_eq!(args[lvl_idx + 1], "4.2");

        let dummy_sess = HlsSession::create(
            format!("silent-pl-{}", uuid::Uuid::new_v4().simple()),
            PathBuf::from("silent_60.mp4"),
            None,
            meta,
            plan.clone(),
            0,
            0,
        )
        .unwrap();
        let master = dummy_sess.render_master_playlist();
        assert!(master.contains("RESOLUTION=1080x1920"));
        assert!(master.contains("CODECS=\"avc1.64002a\""));
        assert!(!master.contains("mp4a.40.2"), "无音轨视频严禁在 master.m3u8 虚报 AAC 音轨");
        dummy_sess.stop_and_cleanup().await;

        // 2. 若本机装有 FFmpeg，真刀真枪实测生成 1080p@60fps 无音轨 MP4 并走通 HlsSession 首片预热与切片落盘
        let Some(ref ffmpeg_bin) = caps.ffmpeg_path else {
            return;
        };
        let tmp_mp4 = std::env::temp_dir().join(format!(
            "heyosync_silent60_{}.mp4",
            uuid::Uuid::new_v4().simple()
        ));
        let gen_status = TokioCommand::new(ffmpeg_bin)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1920x1080:rate=60",
                "-t",
                "2.5",
                "-an",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&tmp_mp4)
            .status()
            .await;
        if !gen_status.is_ok_and(|s| s.success()) {
            let _ = tokio::fs::remove_file(&tmp_mp4).await;
            return;
        }

        let live_meta = TranscodeMediaMeta {
            duration_sec: 3,
            fps: Some(60.0),
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv420p".into()),
            src_dims: Some((1920, 1080)),
            no_audio_stream: true,
            ..TranscodeMediaMeta::default()
        };
        let live_sess = HlsSession::create(
            format!("silent-live-{}", uuid::Uuid::new_v4().simple()),
            tmp_mp4.clone(),
            None,
            live_meta,
            plan,
            0,
            0,
        )
        .unwrap();
        live_sess.spawn_warmup();
        let init_path = live_sess
            .get_init_segment_path()
            .await
            .expect("60fps 无音轨 HLS init.mp4 应成功落盘");
        let seg0_path = live_sess
            .get_media_segment_path(0)
            .await
            .expect("60fps 无音轨 HLS seg_0.m4s 应成功落盘");
        assert!(tokio::fs::metadata(&init_path).await.unwrap().len() > 64);
        assert!(tokio::fs::metadata(&seg0_path).await.unwrap().len() > 128);

        live_sess.stop_and_cleanup().await;
        let _ = tokio::fs::remove_file(&tmp_mp4).await;
    }
}
