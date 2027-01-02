//! 本机 FFmpeg / FFprobe 智能探测、全 GPU / 混合硬编加速与“首包 0x47 门控”自动回退转码引擎
//! - 零捆绑增重：按需探测本机已有 ffmpeg/ffprobe，不增大桌面端安装包体积
//! - 专为 60GB+ 4K 10-bit / 杜比视界 / TrueHD / DTS-HD 蓝光原盘适配老款电视与百兆/2.4G Wi-Fi 设计
//! - 首包门控回退：在发出任何 HTTP 响应字节前先确认首个合法 `0x47` MPEG-TS 块就绪，遇 VC-1 / H.264 10-bit 等硬解盲区自动无缝降级管线并记录 stderr 日志

use bytes::Bytes;
use heyosync_core::append_log_line;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdout, Command as TokioCommand};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MediaTranscodeMode {
    /// 智能 4 级自动决策（默认：按电视硬件画像与片源参数自动匹配最优通路）
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// 零转码原画直推（0 CPU/GPU 占用）
    #[serde(rename = "direct")]
    Direct,
    /// 无损视频直通，仅将不兼容音轨实时转为 320k AAC
    #[serde(rename = "audio-compat", alias = "audio_compat")]
    AudioCompat,
    /// 4K HEVC GPU 智能压码（保留原生 4K 画质，适合支持 4K HEVC 硬解的电视）
    #[serde(rename = "compat-4k", alias = "compat4k", alias = "compat_4k")]
    Compat4k,
    /// 老电视流畅画质：GPU 硬件实时转码为 <=1080p 8-bit H.264 + AAC (10~12 Mbps)
    #[serde(
        rename = "compat-1080p",
        alias = "compat1080p",
        alias = "compat_1080p",
        alias = "compat"
    )]
    Compat1080p,
}

impl MediaTranscodeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::AudioCompat => "audio-compat",
            Self::Compat4k => "compat-4k",
            Self::Compat1080p => "compat-1080p",
        }
    }

    pub fn from_str_opt(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Self::Auto,
            "audio-compat" | "audio_compat" => Self::AudioCompat,
            "compat-4k" | "compat4k" | "compat_4k" => Self::Compat4k,
            "compat-1080p" | "compat1080p" | "compat_1080p" | "compat" => Self::Compat1080p,
            _ => Self::Direct,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscodeBackend {
    /// Vulkan 全 GPU libplacebo 色调映射（支持 HDR10 / HLG / 杜比视界 Profile 5）+ 硬件编码
    VulkanPlaceboHw,
    /// 全 GPU 零拷贝管线：CUDA 硬解 -> scale_cuda(format=nv12) -> h264_nvenc（实测 4K10bit > 11x 实时倍速）
    CudaFull,
    /// 混合自适应管线：`-hwaccel auto` + `fast_bilinear` + 硬件编码器（遇特殊流自动退软解不崩溃，实测 > 4x 倍速）
    HybridHw,
    /// 纯 CPU 保底管线：`libx264 -preset superfast`
    CpuSafe,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegCapabilities {
    pub available: bool,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
    pub video_encoder: String,
    pub is_hardware: bool,
    pub cuda_full_pipeline: bool,
    #[serde(default)]
    pub cuda_hevc_pipeline: bool,
    #[serde(default)]
    pub hdr_tonemap_filter: bool,
    #[serde(default)]
    pub hevc_encoder: Option<String>,
    #[serde(default)]
    pub hevc_10bit: bool,
    #[serde(default)]
    pub vulkan_libplacebo: bool,
    #[serde(default)]
    pub vulkan_libplacebo_hevc: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbedAudioTrack {
    pub audio_index: usize,
    pub codec: String,
    pub channels: u32,
    pub label: String,
    pub high_risk: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbedSubtitleTrack {
    /// 相对字幕流序号（`0:s:{sub_index}`）
    pub sub_index: usize,
    /// 容器全局流序号
    pub stream_index: usize,
    pub codec: String,
    pub language: String,
    pub title: String,
    pub label: String,
    /// true = 文本字幕（SRT/ASS/SSA/WebVTT/mov_text），可毫秒级抽取为 WebVTT；false = PGS/VobSub 图形字幕
    pub is_text: bool,
    pub is_default: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaProbeInfo {
    pub duration_sec: u64,
    pub bitrate_mbps: Option<f32>,
    #[serde(default)]
    pub video_bitrate_mbps: Option<f32>,
    #[serde(default)]
    pub container_format: String,
    #[serde(default)]
    pub fps: Option<f32>,
    pub video_codec: Option<String>,
    #[serde(default)]
    pub pix_fmt: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub rotation_deg: i32,
    #[serde(default)]
    pub no_audio_stream: bool,
    pub is_10bit_or_hdr: bool,
    #[serde(default)]
    pub is_hdr_pq_hlg: bool,
    #[serde(default)]
    pub is_hlg: bool,
    #[serde(default)]
    pub is_dv_profile5: bool,
    pub audio_tracks: Vec<ProbedAudioTrack>,
    #[serde(default)]
    pub subtitle_tracks: Vec<ProbedSubtitleTrack>,
    pub recommend_compat: bool,
    pub recommend_mode: Option<MediaTranscodeMode>,
    pub recommend_reason: Option<String>,
}

/// 传递给实时转码与点播 HLS 切片引擎的源媒体色彩、旋转、音轨与字幕元数据
#[derive(Debug, Clone, Default)]
pub struct TranscodeMediaMeta {
    pub duration_sec: u64,
    pub file_size_bytes: u64,
    pub fps: Option<f32>,
    pub video_codec: Option<String>,
    pub pix_fmt: Option<String>,
    pub src_dims: Option<(u32, u32)>,
    pub rotation_deg: i32,
    pub no_audio_stream: bool,
    pub is_hdr_pq_hlg: bool,
    pub is_hlg: bool,
    pub is_dv_profile5: bool,
    pub audio_track_channels: Vec<u32>,
    pub subtitle_tracks: Vec<ProbedSubtitleTrack>,
}

impl MediaProbeInfo {
    /// 经旋转矩阵校正后的真实显示宽高（rotation 为 90°/270° 时自动交换宽高）
    pub fn effective_display_dims(&self) -> Option<(u32, u32)> {
        let (w, h) = self.width.zip(self.height)?;
        if matches!(self.rotation_deg.rem_euclid(360), 90 | 270) {
            Some((h, w))
        } else {
            Some((w, h))
        }
    }
}

impl TranscodeMediaMeta {
    /// 经旋转矩阵校正后的真实显示宽高（FFmpeg autorotate 后送入滤镜图的尺寸）
    pub fn effective_display_dims(&self) -> Option<(u32, u32)> {
        let (w, h) = self.src_dims?;
        if matches!(self.rotation_deg.rem_euclid(360), 90 | 270) {
            Some((h, w))
        } else {
            Some((w, h))
        }
    }

    /// 预筛源流是否可安全走全 GPU `CudaFull`（`-hwaccel cuda -hwaccel_output_format cuda -> scale_cuda`），
    /// 杜绝 H.264 10-bit / YUV444P / VC-1 等不支持硬解的流撞墙报 `-40` 崩溃，以及手机旋转矩阵在硬件管线丢失导致画面横躺
    pub fn can_use_cuda_full(&self) -> bool {
        if self.src_dims.is_none() || self.rotation_deg.rem_euclid(360) != 0 {
            return false;
        }
        match self.video_codec.as_deref() {
            Some("h264") => match self.pix_fmt.as_deref() {
                Some("yuv420p" | "yuvj420p" | "nv12") => true,
                Some(_) => false,
                None => !self.is_hdr_pq_hlg && !self.is_dv_profile5,
            },
            Some("hevc" | "h265") => match self.pix_fmt.as_deref() {
                Some("yuv420p" | "yuvj420p" | "nv12" | "yuv420p10le" | "p010le" | "p010") => true,
                Some(_) => false,
                None => true,
            },
            // 未携带 ffprobe 编码名（如仅手动注入分辨率的门控兜底单测）时放行由门控实测
            None => true,
            Some(_) => false,
        }
    }
}

/// 根据源帧率动态选择 H.264 Level、HLS RFC 6381 `CODECS` 标识及超帧率钳制上限：
/// - `<= 30.5 fps`：High@L4.1 (`avc1.640029`)；
/// - `30.5..=60.5 fps`：High@L4.2 (`avc1.64002a`)，根治 1080p@50/60fps 在 `h264_nvenc -level 4.1` 下报 `-22 Invalid Level` 崩溃；
/// - `> 60.5 fps`（如手机 120/240fps 慢动作视频）：High@L4.2 并平滑降帧至 60fps，保护电视硬解上限。
pub(crate) fn pick_h264_level_and_fps_cap(
    fps: Option<f32>,
) -> (&'static str, &'static str, Option<u32>) {
    match fps {
        Some(f) if f.is_finite() && f > 60.5 => ("4.2", "avc1.64002a", Some(60)),
        Some(f) if f.is_finite() && f > 30.5 => ("4.2", "avc1.64002a", None),
        _ => ("4.1", "avc1.640029", None),
    }
}

/// 异步环形排空 FFmpeg `stderr`：在 `spawn()` 后立刻接管，彻底消除 Windows 4KB 匿名管道缓冲满导致的死锁，
/// 且以 2048 字节环形缓冲保留尾部诊断主干（绝不整段 `clear()` 丢日志）
pub(crate) struct StderrRingDrain {
    buf: Arc<StdMutex<VecDeque<u8>>>,
}

impl StderrRingDrain {
    const CAP: usize = 2048;

    pub fn spawn(stderr: Option<ChildStderr>, log_module: Option<(&'static str, String)>) -> Self {
        let buf = Arc::new(StdMutex::new(VecDeque::with_capacity(Self::CAP)));
        if let Some(mut pipe) = stderr {
            let shared = buf.clone();
            tokio::spawn(async move {
                let mut chunk = [0u8; 1024];
                while let Ok(n) = pipe.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = shared.lock() {
                        push_ring_bytes(&mut guard, &chunk[..n], Self::CAP);
                    }
                }
                if let Some((module, label)) = log_module {
                    let text = shared
                        .lock()
                        .ok()
                        .map(|g| {
                            let bytes: Vec<u8> = g.iter().copied().collect();
                            String::from_utf8_lossy(&bytes).trim().to_string()
                        })
                        .unwrap_or_default();
                    if !text.is_empty() {
                        append_log_line("WARN", module, &format!("FFmpeg ({label}) 提示: {text}"));
                    }
                }
            });
        }
        Self { buf }
    }

    pub fn tail_string(&self, max_chars: usize) -> String {
        let raw = self
            .buf
            .lock()
            .ok()
            .map(|g| {
                let bytes: Vec<u8> = g.iter().copied().collect();
                String::from_utf8_lossy(&bytes).trim().to_string()
            })
            .unwrap_or_default();
        if raw.is_empty() {
            return raw;
        }
        raw.chars()
            .rev()
            .take(max_chars)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    }
}

pub(crate) fn push_ring_bytes(ring: &mut VecDeque<u8>, data: &[u8], cap: usize) {
    if data.len() >= cap {
        ring.clear();
        ring.extend(&data[data.len() - cap..]);
        return;
    }
    let overflow = ring.len().saturating_add(data.len()).saturating_sub(cap);
    if overflow > 0 {
        ring.drain(..overflow);
    }
    ring.extend(data);
}

static CACHED_CAPS: OnceLock<FfmpegCapabilities> = OnceLock::new();

/// 检测并缓存本机可用 FFmpeg / FFprobe、最佳 H.264 编码器及 10-bit 全 CUDA 缩放管线能力
pub fn detect_ffmpeg_capabilities() -> FfmpegCapabilities {
    CACHED_CAPS.get_or_init(detect_ffmpeg_uncached).clone()
}

fn find_binary(name: &str) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    #[cfg(windows)]
    {
        for dir in [
            r"C:\ffmpeg\bin",
            r"C:\Program Files\ffmpeg\bin",
            r"C:\Program Files (x86)\ffmpeg\bin",
        ] {
            let cand = Path::new(dir).join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn detect_ffmpeg_uncached() -> FfmpegCapabilities {
    #[cfg(windows)]
    let (ff_name, fp_name) = ("ffmpeg.exe", "ffprobe.exe");
    #[cfg(not(windows))]
    let (ff_name, fp_name) = ("ffmpeg", "ffprobe");

    let Some(ffmpeg_path) = find_binary(ff_name) else {
        return FfmpegCapabilities {
            available: false,
            ffprobe_path: find_binary(fp_name).map(|p| p.to_string_lossy().into_owned()),
            ..FfmpegCapabilities::default()
        };
    };
    let ffprobe_path = find_binary(fp_name).or_else(|| {
        ffmpeg_path
            .parent()
            .map(|d| d.join(fp_name))
            .filter(|p| p.is_file())
    });

    let mut chosen = ("libx264".to_string(), false);
    for hw in ["h264_nvenc", "h264_qsv", "h264_amf"] {
        if probe_encoder_works(&ffmpeg_path, hw) {
            chosen = (hw.to_string(), true);
            break;
        }
    }

    let mut hevc_encoder = None;
    for hw in ["hevc_nvenc", "hevc_qsv", "hevc_amf"] {
        if probe_encoder_works(&ffmpeg_path, hw) {
            hevc_encoder = Some(hw.to_string());
            break;
        }
    }

    let hevc_10bit = hevc_encoder
        .as_deref()
        .is_some_and(|enc| probe_hevc_10bit_works(&ffmpeg_path, enc));
    let cuda_full_pipeline =
        chosen.0 == "h264_nvenc" && probe_cuda_10bit_scale_works(&ffmpeg_path);
    let cuda_hevc_pipeline = hevc_encoder.as_deref() == Some("hevc_nvenc")
        && probe_cuda_hevc_scale_works(&ffmpeg_path, hevc_10bit);
    let vulkan_libplacebo = chosen.1 && probe_vulkan_libplacebo_works(&ffmpeg_path, &chosen.0);
    let vulkan_libplacebo_hevc = hevc_encoder
        .as_deref()
        .is_some_and(|enc| probe_vulkan_libplacebo_works(&ffmpeg_path, enc));
    let hdr_tonemap_filter = probe_hdr_tonemap_works(&ffmpeg_path);

    FfmpegCapabilities {
        available: true,
        ffmpeg_path: Some(ffmpeg_path.to_string_lossy().into_owned()),
        ffprobe_path: ffprobe_path.map(|p| p.to_string_lossy().into_owned()),
        video_encoder: chosen.0,
        is_hardware: chosen.1,
        cuda_full_pipeline,
        cuda_hevc_pipeline,
        hdr_tonemap_filter,
        hevc_encoder,
        hevc_10bit,
        vulkan_libplacebo,
        vulkan_libplacebo_hevc,
    }
}

fn probe_hevc_10bit_works(ffmpeg_path: &Path, encoder: &str) -> bool {
    let mut cmd = StdCommand::new(ffmpeg_path);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=320x240:d=0.04",
        "-frames:v",
        "1",
        "-pix_fmt",
        "p010le",
        "-c:v",
        encoder,
        "-profile:v",
        "main10",
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.success())
}

/// 实测 Vulkan `libplacebo` 全 GPU HDR->SDR（兼容 HDR10 / HLG / 杜比视界 Profile 5）色调映射滤镜链，
/// 直接复用运行时 `build_vulkan_placebo_vf` 确保探测参数与实际推流 100% 同源（防 FFmpeg 6.x 假阳性）
fn probe_vulkan_libplacebo_works(ffmpeg_path: &Path, encoder: &str) -> bool {
    let vf = format!("format=p010le,{}", build_vulkan_placebo_vf(Some((160, 90))));
    let mut cmd = StdCommand::new(ffmpeg_path);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-init_hw_device",
        "vulkan=vk",
        "-filter_hw_device",
        "vk",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=320x180:d=0.04",
        "-frames:v",
        "1",
        "-vf",
        &vf,
        "-c:v",
        encoder,
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.success())
}

fn probe_encoder_works(ffmpeg_path: &Path, encoder: &str) -> bool {
    // QSV/NVENC/AMF 硬件编码原生支持 nv12（实测 h264_qsv/hevc_qsv 不支持 yuv420p）
    let pix_fmt = if encoder == "libx264" {
        "yuv420p"
    } else {
        "nv12"
    };
    let mut cmd = StdCommand::new(ffmpeg_path);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=320x240:d=0.04",
        "-frames:v",
        "1",
        "-pix_fmt",
        pix_fmt,
        "-c:v",
        encoder,
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.success())
}

/// 验证 `hwupload_cuda -> scale_cuda(format=nv12/p010) -> hevc_nvenc` 4K 全 GPU 零拷贝链路可用
fn probe_cuda_hevc_scale_works(ffmpeg_path: &Path, check_10bit: bool) -> bool {
    let vf = if check_10bit {
        "format=p010le,hwupload_cuda,scale_cuda=160:120:format=p010"
    } else {
        "format=p010le,hwupload_cuda,scale_cuda=160:120:format=nv12"
    };
    let mut cmd = StdCommand::new(ffmpeg_path);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-init_hw_device",
        "cuda=cu",
        "-filter_hw_device",
        "cu",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=320x240:d=0.04",
        "-frames:v",
        "1",
        "-vf",
        vf,
        "-c:v",
        "hevc_nvenc",
    ]);
    if check_10bit {
        cmd.args(["-profile:v", "main10"]);
    }
    cmd.args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.success())
}

/// 用真实 10-bit (`p010le`) 表面验证 `hwupload_cuda -> scale_cuda(format=nv12) -> h264_nvenc` 全链路可用
fn probe_cuda_10bit_scale_works(ffmpeg_path: &Path) -> bool {
    let mut cmd = StdCommand::new(ffmpeg_path);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-init_hw_device",
        "cuda=cu",
        "-filter_hw_device",
        "cu",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=320x240:d=0.04",
        "-frames:v",
        "1",
        "-vf",
        "format=p010le,hwupload_cuda,scale_cuda=160:120:format=nv12",
        "-c:v",
        "h264_nvenc",
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.success())
}

/// 实测本机 FFmpeg 是否内置了 `libzimg (zscale)` + `tonemap=hable` HDR->SDR 色调映射滤镜链
/// 显式指定 `rin=tv:p=bt709:m=gbr` 避免 FFmpeg 7+ `libzimg` 报 `code 3074: no path between colorspaces`
fn probe_hdr_tonemap_works(ffmpeg_path: &Path) -> bool {
    let vf = build_software_or_hybrid_vf_ext(None, true, true, false, "yuv420p");
    let mut cmd = StdCommand::new(ffmpeg_path);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=64x64:d=0.04",
        "-frames:v",
        "1",
        "-vf",
        &vf,
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.status().is_ok_and(|s| s.success())
}

/// 毫秒级局部探测 `<= target_sec` 之前最近一个视频关键帧的实际时间戳（毫秒），
/// 供 `DirectStream`（`-noaccurate_seek -c:v copy`）精确对齐外挂 WebVTT 字幕，避免字幕抢跑 1~10 秒
pub async fn probe_keyframe_ms_before(video_path: &Path, target_sec: u64) -> Option<u64> {
    if target_sec == 0 {
        return Some(0);
    }
    let caps = tokio::task::spawn_blocking(detect_ffmpeg_capabilities)
        .await
        .unwrap_or_else(|_| detect_ffmpeg_capabilities());
    let fp = caps.ffprobe_path?;
    let win_start = target_sec.saturating_sub(15);
    let interval = format!("{win_start}%+16");
    let mut cmd = TokioCommand::new(fp);
    cmd.args([
        "-v",
        "quiet",
        "-select_streams",
        "v:0",
        "-skip_frame",
        "nokey",
        "-read_intervals",
        &interval,
        "-show_entries",
        "packet=pts_time",
        "-of",
        "csv=p=0",
    ])
    .arg(video_path)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = tokio::time::timeout(Duration::from_millis(1800), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let target_ms = target_sec.saturating_mul(1000);
    let mut best_ms: Option<u64> = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let token = line.trim().trim_end_matches(',');
        if let Ok(sec) = token.parse::<f64>() {
            if sec.is_finite() && sec >= 0.0 {
                let ms = (sec * 1000.0).round() as u64;
                if ms <= target_ms.saturating_add(120) {
                    best_ms = Some(best_ms.map_or(ms, |prev| prev.max(ms)));
                }
            }
        }
    }
    best_ms
}

/// 按源分辨率等比计算不超过指定盒子的偶数目标宽高（横竖屏自适应对称包围盒 + 偶数对齐）：
/// - 横屏/方屏源视频（`sw >= sh`）：使用横屏包围盒 `max(max_w, max_h) × min(max_w, max_h)`；
/// - 竖屏源视频（`sh > sw`）：自动翻转包围盒为 `min(max_w, max_h) × max(max_w, max_h)`（如 `2160×3840 -> 1080×1920`），
///   彻底根治竖屏 4K 视频被误塞进横屏 `1920×1080` 压成 `608×1080` 损失 91% 像素的画质崩塌。
pub fn compute_target_dims(
    src_dims: Option<(u32, u32)>,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32)> {
    let (sw, sh) = src_dims?;
    if sw < 2 || sh < 2 || max_w < 2 || max_h < 2 {
        return None;
    }
    let (box_long, box_short) = if max_w >= max_h {
        (max_w, max_h)
    } else {
        (max_h, max_w)
    };
    let (eff_max_w, eff_max_h) = if sh > sw {
        (box_short, box_long)
    } else {
        (box_long, box_short)
    };
    let scale = (eff_max_w as f64 / sw as f64)
        .min(eff_max_h as f64 / sh as f64)
        .min(1.0);
    let tw = (((sw as f64 * scale).round() as u32).max(2)) & !1;
    let th = (((sh as f64 * scale).round() as u32).max(2)) & !1;
    Some((tw, th))
}

/// 按源分辨率等比计算不超过 1920x1080 的偶数目标宽高（供 `scale_cuda=W:H` 精确使用）
pub fn compute_target_1080p_dims(src_dims: Option<(u32, u32)>) -> Option<(u32, u32)> {
    compute_target_dims(src_dims, 1920, 1080)
}

/// 异步调用 ffprobe 分析本地影片总时长、分辨率、码率、HDR/10-bit 与多音轨信息（15s 超时兼容休眠移动机械盘唤醒）
pub async fn probe_media_file(video_path: &Path, size_bytes: u64) -> MediaProbeInfo {
    let caps = tokio::task::spawn_blocking(detect_ffmpeg_capabilities)
        .await
        .unwrap_or_else(|_| detect_ffmpeg_capabilities());
    let Some(fp) = caps.ffprobe_path else {
        return heuristic_probe_without_ffprobe(size_bytes);
    };

    let mut cmd = TokioCommand::new(fp);
    cmd.args([
        "-v",
        "quiet",
        "-probesize",
        "32M",
        "-analyzeduration",
        "5000000",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ])
    .arg(video_path)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = match tokio::time::timeout(Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(o)) if o.status.success() => o.stdout,
        _ => return heuristic_probe_without_ffprobe(size_bytes),
    };

    parse_ffprobe_json(&out, size_bytes)
        .unwrap_or_else(|| heuristic_probe_without_ffprobe(size_bytes))
}

fn heuristic_probe_without_ffprobe(size_bytes: u64) -> MediaProbeInfo {
    let is_huge = size_bytes >= 15 * 1024 * 1024 * 1024;
    MediaProbeInfo {
        recommend_compat: is_huge,
        recommend_mode: if is_huge {
            Some(MediaTranscodeMode::Compat1080p)
        } else {
            None
        },
        recommend_reason: if is_huge {
            Some("超大体积原盘影片，如老电视黑屏或卡顿建议一键切换「兼容转码」".into())
        } else {
            None
        },
        ..MediaProbeInfo::default()
    }
}

fn parse_hms_duration_sec(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Ok(sec) = trimmed.parse::<f64>() {
        if sec.is_finite() && sec > 0.0 {
            return Some(sec.round() as u64);
        }
    }
    let mut parts = trimmed.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let total = h * 3600.0 + m * 60.0 + s;
    if total.is_finite() && total > 0.0 {
        Some(total.round() as u64)
    } else {
        None
    }
}

fn normalize_rotation_deg(deg: f64) -> i32 {
    if !deg.is_finite() {
        return 0;
    }
    let rounded = (deg.round() as i32).rem_euclid(360);
    match rounded {
        45..=134 => 90,
        135..=224 => 180,
        225..=314 => 270,
        _ => 0,
    }
}

pub fn parse_ffprobe_json(json_bytes: &[u8], size_bytes: u64) -> Option<MediaProbeInfo> {
    let root: Value = serde_json::from_slice(json_bytes).ok()?;
    let format = root.get("format");

    let mut duration_sec = format
        .and_then(|f| f.get("duration"))
        .and_then(Value::as_str)
        .and_then(parse_hms_duration_sec)
        .unwrap_or(0);

    let container_format = format
        .and_then(|f| f.get("format_name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut video_codec = None;
    let mut pix_fmt = None;
    let mut video_bitrate_mbps = None;
    let mut fps = None;
    let mut width = None;
    let mut height = None;
    let mut rotation_deg = 0i32;
    let mut is_10bit_or_hdr = false;
    let mut is_hdr_pq_hlg = false;
    let mut is_hlg = false;
    let mut is_dv_profile5 = false;
    let mut audio_tracks = Vec::new();
    let mut subtitle_tracks = Vec::new();
    let mut audio_idx = 0usize;
    let mut sub_idx = 0usize;

    if let Some(streams) = root.get("streams").and_then(Value::as_array) {
        for (idx_fallback, st) in streams.iter().enumerate() {
            // 若 format.duration 缺失（部分 MKV/TS 封装），回退读取流时长或 tags.DURATION
            if duration_sec == 0 {
                if let Some(sd) = st
                    .get("duration")
                    .and_then(Value::as_str)
                    .and_then(parse_hms_duration_sec)
                    .or_else(|| {
                        st.get("tags")
                            .and_then(|t| t.get("DURATION").or_else(|| t.get("duration")))
                            .and_then(Value::as_str)
                            .and_then(parse_hms_duration_sec)
                    })
                {
                    duration_sec = sd;
                }
            }

            let ctype = st.get("codec_type").and_then(Value::as_str).unwrap_or("");
            if ctype == "video" && video_codec.is_none() {
                let is_attached_pic = st
                    .get("disposition")
                    .and_then(|d| d.get("attached_pic"))
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v == 1);
                if is_attached_pic {
                    continue;
                }
                let codec = st
                    .get("codec_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(codec.as_str(), "mjpeg" | "png" | "webp" | "bmp" | "gif") {
                    continue;
                }
                video_codec = if codec.is_empty() { None } else { Some(codec) };
                video_bitrate_mbps = st
                    .get("bit_rate")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|bps| bps.is_finite() && *bps > 0.0)
                    .map(|bps| (bps / 1_000_000.0) as f32);
                width = st.get("width").and_then(Value::as_u64).map(|v| v as u32);
                height = st.get("height").and_then(Value::as_u64).map(|v| v as u32);
                fps = st
                    .get("avg_frame_rate")
                    .and_then(Value::as_str)
                    .and_then(parse_ffprobe_rate)
                    .or_else(|| {
                        st.get("r_frame_rate")
                            .and_then(Value::as_str)
                            .and_then(parse_ffprobe_rate)
                    });

                let pix = st
                    .get("pix_fmt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !pix.is_empty() {
                    pix_fmt = Some(pix.clone());
                }
                let mut raw_rot: Option<f64> = st
                    .get("tags")
                    .and_then(|t| t.get("rotate").or_else(|| t.get("ROTATE")))
                    .and_then(Value::as_str)
                    .and_then(|s| s.trim().parse::<f64>().ok());
                let transfer = st
                    .get("color_transfer")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let primaries = st
                    .get("color_primaries")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let tag = st
                    .get("codec_tag_string")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let mut has_dv_side_data = false;
                let mut dv_profile: Option<u64> = None;
                let mut dv_compat_id: Option<u64> = None;
                if let Some(arr) = st.get("side_data_list").and_then(Value::as_array) {
                    for sd in arr {
                        if let Some(rot_val) = sd.get("rotation") {
                            if let Some(r) = rot_val
                                .as_f64()
                                .or_else(|| rot_val.as_i64().map(|v| v as f64))
                                .or_else(|| {
                                    rot_val.as_str().and_then(|s| s.trim().parse::<f64>().ok())
                                })
                            {
                                raw_rot = Some(r);
                            }
                        }
                        let stype = sd
                            .get("side_data_type")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if stype.contains("dovi") || stype.contains("dolby vision") {
                            has_dv_side_data = true;
                            if let Some(p) = sd.get("dv_profile").and_then(Value::as_u64) {
                                dv_profile = Some(p);
                            }
                            if let Some(cid) =
                                sd.get("dv_bl_signal_compatibility_id").and_then(Value::as_u64)
                            {
                                dv_compat_id = Some(cid);
                            }
                        }
                    }
                }
                rotation_deg = raw_rot.map_or(0, normalize_rotation_deg);

                // 杜比视界 Profile 5 采用专有 IPT-PQ-C2 色彩空间，常规 zscale 无法映射；
                // 若旧版 ffprobe 仅报 DOVI side_data 但缺失 dv_profile 且无 HDR10/HLG 兼容基底层信号，保守归入 DV5 防偏色
                let has_hdr_base_layer = transfer.contains("smpte2084")
                    || transfer.contains("arib-std-b67")
                    || matches!(dv_compat_id, Some(1 | 2 | 4));
                is_dv_profile5 = dv_profile == Some(5)
                    || tag.contains("dvhe.05")
                    || tag.contains("dvh1.05")
                    || (has_dv_side_data && dv_profile.is_none() && !has_hdr_base_layer);
                is_hlg = transfer.contains("arib-std-b67");

                is_hdr_pq_hlg = !is_dv_profile5
                    && (transfer.contains("smpte2084")
                        || is_hlg
                        || (primaries.contains("bt2020")
                            && (pix.contains("10") || pix.contains("12")))
                        || tag.contains("dvhe")
                        || tag.contains("dvh1")
                        || has_dv_side_data);

                is_10bit_or_hdr =
                    pix.contains("10") || pix.contains("12") || is_hdr_pq_hlg || is_dv_profile5;
            } else if ctype == "audio" {
                let codec = st
                    .get("codec_name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_ascii_lowercase();
                let channels = st.get("channels").and_then(Value::as_u64).unwrap_or(2) as u32;
                let lang = st
                    .get("tags")
                    .and_then(|t| t.get("language"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let title = st
                    .get("tags")
                    .and_then(|t| t.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let high_risk = matches!(
                    codec.as_str(),
                    "truehd" | "mlp" | "dts" | "dca" | "eac3" | "ac3" | "pcm_bluray" | "pcm_dvd"
                ) || (codec.starts_with("pcm_") && channels > 2);
                let mut label_parts = Vec::new();
                if !title.is_empty() {
                    label_parts.push(title.to_string());
                } else if !lang.is_empty() {
                    label_parts.push(lang.to_uppercase());
                } else {
                    label_parts.push(format!("音轨 {}", audio_idx + 1));
                }
                label_parts.push(format!("{} {}ch", codec.to_uppercase(), channels));
                audio_tracks.push(ProbedAudioTrack {
                    audio_index: audio_idx,
                    codec,
                    channels,
                    label: label_parts.join(" · "),
                    high_risk,
                });
                audio_idx += 1;
            } else if ctype == "subtitle" {
                let codec = st
                    .get("codec_name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_ascii_lowercase();
                let stream_index = st
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(idx_fallback);
                let language = st
                    .get("tags")
                    .and_then(|t| t.get("language"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = st
                    .get("tags")
                    .and_then(|t| t.get("title"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let is_default = st
                    .get("disposition")
                    .and_then(|d| d.get("default"))
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v == 1);
                let is_text = matches!(
                    codec.as_str(),
                    "subrip" | "srt" | "ass" | "ssa" | "webvtt" | "mov_text" | "text" | "smi"
                );
                let mut label_parts = Vec::new();
                if !title.is_empty() {
                    label_parts.push(title.clone());
                } else if !language.is_empty() {
                    label_parts.push(language.to_uppercase());
                } else {
                    label_parts.push(format!("字幕 {}", sub_idx + 1));
                }
                if !is_text {
                    label_parts.push(format!("{} 图形", codec.to_uppercase()));
                }
                subtitle_tracks.push(ProbedSubtitleTrack {
                    sub_index: sub_idx,
                    stream_index,
                    codec,
                    language,
                    title,
                    label: label_parts.join(" · "),
                    is_text,
                    is_default,
                });
                sub_idx += 1;
            }
        }
    }

    let bitrate_mbps = format
        .and_then(|f| f.get("bit_rate"))
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|bps| bps.is_finite() && *bps > 0.0)
        .map(|bps| (bps / 1_000_000.0) as f32)
        .or_else(|| {
            if duration_sec > 0 {
                Some(((size_bytes as f64 * 8.0) / (duration_sec as f64 * 1_000_000.0)) as f32)
            } else {
                None
            }
        });

    let (w0, h0) = (width.unwrap_or(0), height.unwrap_or(0));
    let is_4k = w0.max(h0) >= 3000 || w0.min(h0) >= 1800;
    let no_audio_stream = video_codec.is_some() && audio_tracks.is_empty();
    let is_high_bitrate =
        bitrate_mbps.unwrap_or(0.0) >= 42.0 || size_bytes >= 15 * 1024 * 1024 * 1024;
    let primary_audio_risky = audio_tracks.first().is_some_and(|a| a.high_risk);

    let (recommend_compat, recommend_mode, recommend_reason) = if is_dv_profile5 {
        (
            false,
            None,
            Some("检测到杜比视界 Profile 5 (IPT-PQ) 专有片源，建议保持「原画直推」由支持杜比视界的电视原生解码以防偏色".to_string()),
        )
    } else if is_high_bitrate || (is_4k && is_10bit_or_hdr) {
            let mut reasons = Vec::new();
            if is_4k && is_10bit_or_hdr {
                reasons.push("4K 10-bit/HDR".to_string());
            } else if is_4k {
                reasons.push("4K 高码率".to_string());
            }
            if let Some(mbps) = bitrate_mbps {
                if mbps >= 42.0 {
                    reasons.push(format!("{mbps:.0} Mbps"));
                }
            }
            if primary_audio_risky {
                if let Some(a) = audio_tracks.first() {
                    reasons.push(format!("{} 音轨", a.codec.to_uppercase()));
                }
            }
            (
                true,
                Some(MediaTranscodeMode::Compat1080p),
                Some(format!(
                    "检测到高规格原盘（{}），若老电视黑屏或卡顿建议一键切「兼容转码」",
                    reasons.join(" · ")
                )),
            )
        } else if primary_audio_risky {
            let codec_up = audio_tracks[0].codec.to_uppercase();
            (
                true,
                Some(MediaTranscodeMode::AudioCompat),
                Some(format!(
                    "主音轨为 {codec_up}，若电视无声或报错可切换「仅转音频」"
                )),
            )
        } else {
            (false, None, None)
        };

    Some(MediaProbeInfo {
        duration_sec,
        bitrate_mbps,
        video_bitrate_mbps,
        container_format,
        fps,
        video_codec,
        pix_fmt,
        width,
        height,
        rotation_deg,
        no_audio_stream,
        is_10bit_or_hdr,
        is_hdr_pq_hlg,
        is_hlg,
        is_dv_profile5,
        audio_tracks,
        subtitle_tracks,
        recommend_compat,
        recommend_mode,
        recommend_reason,
    })
}

fn parse_ffprobe_rate(raw: &str) -> Option<f32> {
    let (num_s, den_s) = raw.trim().split_once('/')?;
    let num: f64 = num_s.parse().ok()?;
    let den: f64 = den_s.parse().ok()?;
    if den <= 0.0 || num <= 0.0 {
        return None;
    }
    let val = (num / den) as f32;
    if val.is_finite() && (5.0..=240.0).contains(&val) {
        Some(val)
    } else {
        None
    }
}

/// 构造 Vulkan `libplacebo` 全 GPU HDR/DV5 -> BT.709 SDR 缩放与色调映射滤镜表达式
/// 强制附带 `force_divisible_by=2` 与 `setsar=1`，彻底杜绝非标准裁边或手机旋转片源输出奇数高或畸变 SAR
pub fn build_vulkan_placebo_vf(target_dims: Option<(u32, u32)>) -> String {
    let (tw, th) = target_dims.unwrap_or((1920, 1080));
    format!(
        "hwupload,libplacebo=w={tw}:h={th}:force_original_aspect_ratio=decrease:force_divisible_by=2:tonemapping=hable:colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv:format=nv12,hwdownload,format=nv12,setsar=1"
    )
}

/// 构造可选 Hable HDR->SDR 色调映射的视频缩放滤镜表达式（自带输入色彩兜底与 `setsar=1` 方形像素校准）
pub(crate) fn build_software_or_hybrid_vf_ext(
    target_dims: Option<(u32, u32)>,
    skip_scale: bool,
    apply_hdr_tonemap: bool,
    is_hlg: bool,
    out_pix_fmt: &str,
) -> String {
    let base_scale = if skip_scale {
        String::new()
    } else if let Some((tw, th)) = target_dims {
        format!("scale={tw}:{th}:flags=fast_bilinear,setsar=1")
    } else {
        "scale='min(1920,iw)':-2:flags=fast_bilinear,setsar=1".to_string()
    };
    let tail = if apply_hdr_tonemap {
        let in_trc = if is_hlg { "arib-std-b67" } else { "smpte2084" };
        // FFmpeg 7+ libzimg 要求首段显式给出 rin=tv:p=bt709:m=gbr，否则报 code 3074: no path between colorspaces
        format!(
            "zscale=tin={in_trc}:min=bt2020nc:pin=bt2020:rin=tv:t=linear:npl=100:p=bt709:m=gbr,format=gbrpf32le,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:p=bt709:r=tv,format={out_pix_fmt}"
        )
    } else {
        format!("format={out_pix_fmt}")
    };
    if base_scale.is_empty() {
        tail
    } else {
        format!("{base_scale},{tail}")
    }
}

/// 按指定后端策略构造 FFmpeg 实时 MPEG-TS 转码命令行参数
/// - 严禁加 `+nobuffer`（防止 60GB 100Mbps 原盘探测不到像素格式与次音轨参数）
/// - 全 CUDA 管线绝不追加 `-pix_fmt yuv420p`（防硬件表面格式转换崩溃）
/// - 4K HDR10/HLG 影片在支持 `zscale` 时自动挂载 Hable 色调映射，根治老 SDR 电视画面泛白发灰
/// - 5.1/7.1 环绕音轨自动启用 ITU 中置人声增强矩阵 (`FC * 0.707`) 并升级 `320k` 高音质 AAC
#[allow(clippy::too_many_arguments)]
pub fn build_ffmpeg_args_for_backend(
    video_path: &Path,
    mode: MediaTranscodeMode,
    backend: TranscodeBackend,
    start_sec: u64,
    audio_index: usize,
    encoder: &str,
    target_dims: Option<(u32, u32)>,
) -> Vec<String> {
    build_ffmpeg_args_with_options(
        video_path,
        mode,
        backend,
        start_sec,
        audio_index,
        encoder,
        target_dims,
        false,
        false,
        2,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_ffmpeg_args_with_options(
    video_path: &Path,
    mode: MediaTranscodeMode,
    backend: TranscodeBackend,
    start_sec: u64,
    audio_index: usize,
    encoder: &str,
    target_dims: Option<(u32, u32)>,
    apply_hdr_tonemap: bool,
    is_hlg: bool,
    src_audio_channels: u32,
) -> Vec<String> {
    build_ffmpeg_args_full(
        video_path,
        mode,
        backend,
        start_sec,
        audio_index,
        encoder,
        target_dims,
        apply_hdr_tonemap,
        is_hlg,
        src_audio_channels,
        None,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_ffmpeg_args_full(
    video_path: &Path,
    mode: MediaTranscodeMode,
    backend: TranscodeBackend,
    start_sec: u64,
    audio_index: usize,
    encoder: &str,
    target_dims: Option<(u32, u32)>,
    apply_hdr_tonemap: bool,
    is_hlg: bool,
    src_audio_channels: u32,
    fps: Option<f32>,
    no_audio_stream: bool,
) -> Vec<String> {
    let (h264_level, _, fps_cap) = pick_h264_level_and_fps_cap(fps);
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

    if mode != MediaTranscodeMode::AudioCompat {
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

    // `-ss` 置于 `-i` 之前：对 60GB+ 大文件实现毫秒级关键帧跳转；
    // AudioCompat (-c:v copy) 额外配 `-noaccurate_seek` + `-copyts -start_at_zero` 确保视频回退关键帧时音画误差 < 10ms
    if start_sec > 0 {
        if mode == MediaTranscodeMode::AudioCompat {
            args.push("-noaccurate_seek".to_string());
        }
        args.push("-ss".to_string());
        args.push(start_sec.to_string());
    }

    args.extend([
        "-i".to_string(),
        video_path.to_string_lossy().into_owned(),
        "-map".to_string(),
        "0:V:0".to_string(),
    ]);
    if no_audio_stream {
        args.push("-an".to_string());
    } else {
        args.extend(["-map".to_string(), format!("0:a:{audio_index}?")]);
    }
    args.extend(["-sn".to_string(), "-dn".to_string()]);
    if mode == MediaTranscodeMode::AudioCompat && start_sec > 0 {
        args.extend(["-copyts".to_string(), "-start_at_zero".to_string()]);
    }
    if mode != MediaTranscodeMode::AudioCompat {
        if let Some(max_fps) = fps_cap {
            args.extend(["-r".to_string(), max_fps.to_string()]);
        }
    }
    args.extend([
        "-avoid_negative_ts".to_string(),
        "make_zero".to_string(),
        "-max_interleave_delta".to_string(),
        "0".to_string(),
        "-max_muxing_queue_size".to_string(),
        "4096".to_string(),
    ]);

    match mode {
        MediaTranscodeMode::AudioCompat => {
            args.extend(["-c:v".to_string(), "copy".to_string()]);
        }
        MediaTranscodeMode::Compat1080p
        | MediaTranscodeMode::Compat4k
        | MediaTranscodeMode::Auto
        | MediaTranscodeMode::Direct => match backend {
            TranscodeBackend::VulkanPlaceboHw => {
                let vf = build_vulkan_placebo_vf(target_dims);
                args.extend([
                    "-vf".to_string(),
                    vf,
                    "-colorspace".to_string(),
                    "bt709".to_string(),
                    "-color_primaries".to_string(),
                    "bt709".to_string(),
                    "-color_trc".to_string(),
                    "bt709".to_string(),
                    "-color_range".to_string(),
                    "tv".to_string(),
                ]);
                match encoder {
                    "h264_nvenc" => {
                        args.extend([
                            "-c:v".to_string(),
                            "h264_nvenc".to_string(),
                            "-preset".to_string(),
                            "p3".to_string(),
                            "-tune".to_string(),
                            "hq".to_string(),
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
                            "-g".to_string(),
                            "48".to_string(),
                        ]);
                    }
                    "h264_qsv" | "h264_amf" => {
                        args.extend([
                            "-c:v".to_string(),
                            encoder.to_string(),
                            "-b:v".to_string(),
                            "10M".to_string(),
                            "-maxrate".to_string(),
                            "14M".to_string(),
                            "-bufsize".to_string(),
                            "20M".to_string(),
                            "-g".to_string(),
                            "48".to_string(),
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
                            "-g".to_string(),
                            "48".to_string(),
                        ]);
                    }
                }
            }
            TranscodeBackend::CudaFull => {
                // 全 GPU CUDA 表面严禁附加输出级 -colorspace/-color_range，否则 FFmpeg 7+ 会插入软件 auto_scale_0 触发 -40 失败
                let (tw, th) = target_dims.unwrap_or((1920, 1080));
                args.extend([
                    "-vf".to_string(),
                    format!("scale_cuda={tw}:{th}:format=nv12"),
                    "-c:v".to_string(),
                    "h264_nvenc".to_string(),
                    "-preset".to_string(),
                    "p2".to_string(),
                    "-tune".to_string(),
                    "ll".to_string(),
                    "-profile:v".to_string(),
                    "high".to_string(),
                    "-level".to_string(),
                    h264_level.to_string(),
                    "-b:v".to_string(),
                    "8M".to_string(),
                    "-maxrate".to_string(),
                    "12M".to_string(),
                    "-bufsize".to_string(),
                    "16M".to_string(),
                    "-g".to_string(),
                    "48".to_string(),
                ]);
            }
            TranscodeBackend::HybridHw => {
                let hw_pix = if encoder == "libx264" {
                    "yuv420p"
                } else {
                    "nv12"
                };
                let scale_expr = build_software_or_hybrid_vf_ext(
                    target_dims,
                    false,
                    apply_hdr_tonemap,
                    is_hlg,
                    hw_pix,
                );
                args.extend([
                    "-vf".to_string(),
                    scale_expr,
                    "-pix_fmt".to_string(),
                    hw_pix.to_string(),
                    "-colorspace".to_string(),
                    "bt709".to_string(),
                    "-color_primaries".to_string(),
                    "bt709".to_string(),
                    "-color_trc".to_string(),
                    "bt709".to_string(),
                    "-color_range".to_string(),
                    "tv".to_string(),
                ]);
                match encoder {
                    "h264_nvenc" => {
                        args.extend([
                            "-c:v".to_string(),
                            "h264_nvenc".to_string(),
                            "-preset".to_string(),
                            "p2".to_string(),
                            "-tune".to_string(),
                            "ll".to_string(),
                            "-profile:v".to_string(),
                            "high".to_string(),
                            "-level".to_string(),
                            h264_level.to_string(),
                            "-b:v".to_string(),
                            "8M".to_string(),
                            "-maxrate".to_string(),
                            "12M".to_string(),
                            "-bufsize".to_string(),
                            "16M".to_string(),
                            "-g".to_string(),
                            "48".to_string(),
                        ]);
                    }
                    "h264_qsv" | "h264_amf" => {
                        args.extend([
                            "-c:v".to_string(),
                            encoder.to_string(),
                            "-b:v".to_string(),
                            "8M".to_string(),
                            "-maxrate".to_string(),
                            "12M".to_string(),
                            "-bufsize".to_string(),
                            "16M".to_string(),
                            "-g".to_string(),
                            "48".to_string(),
                        ]);
                    }
                    _ => {
                        args.extend([
                            "-c:v".to_string(),
                            "libx264".to_string(),
                            "-preset".to_string(),
                            "superfast".to_string(),
                            "-tune".to_string(),
                            "zerolatency".to_string(),
                            "-profile:v".to_string(),
                            "high".to_string(),
                            "-level".to_string(),
                            h264_level.to_string(),
                            "-crf".to_string(),
                            "22".to_string(),
                            "-maxrate".to_string(),
                            "10M".to_string(),
                            "-bufsize".to_string(),
                            "16M".to_string(),
                            "-g".to_string(),
                            "48".to_string(),
                        ]);
                    }
                }
            }
            TranscodeBackend::CpuSafe => {
                let scale_expr = build_software_or_hybrid_vf_ext(
                    target_dims,
                    false,
                    apply_hdr_tonemap,
                    is_hlg,
                    "yuv420p",
                );
                args.extend([
                    "-vf".to_string(),
                    scale_expr,
                    "-pix_fmt".to_string(),
                    "yuv420p".to_string(),
                    "-colorspace".to_string(),
                    "bt709".to_string(),
                    "-color_primaries".to_string(),
                    "bt709".to_string(),
                    "-color_trc".to_string(),
                    "bt709".to_string(),
                    "-color_range".to_string(),
                    "tv".to_string(),
                    "-c:v".to_string(),
                    "libx264".to_string(),
                    "-preset".to_string(),
                    "superfast".to_string(),
                    "-tune".to_string(),
                    "zerolatency".to_string(),
                    "-profile:v".to_string(),
                    "high".to_string(),
                    "-level".to_string(),
                    h264_level.to_string(),
                    "-crf".to_string(),
                    "22".to_string(),
                    "-maxrate".to_string(),
                    "10M".to_string(),
                    "-bufsize".to_string(),
                    "16M".to_string(),
                    "-g".to_string(),
                    "48".to_string(),
                ]);
            }
        },
    }

    if !no_audio_stream {
        // 5.1/7.1 蓝光影院音轨自动启用 ITU 中置人声增强归一化下混（FC +3dB 防人声被环境爆炸声淹没）+ 320k 广播级高码率 AAC
        // AudioCompat (-c:v copy) 严禁附加 `:first_pts=0`，避免视频回退关键帧后音频强行归零造成数秒音画不同步
        let resample_tail = if mode == MediaTranscodeMode::AudioCompat {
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
        "-f".to_string(),
        "mpegts".to_string(),
        "-muxdelay".to_string(),
        "0".to_string(),
        "-muxpreload".to_string(),
        "0".to_string(),
        "-flush_packets".to_string(),
        "1".to_string(),
        "pipe:1".to_string(),
    ]);
    args
}

/// 启动带“首包 `0x47` 门控”与多级自动降级回退的转码流：
/// 在发出 HTTP `200 OK` 响应头前确认首个合法 MPEG-TS 数据块就绪，遇硬解不兼容（如 VC-1 / H.264 10-bit / 无色彩元数据流）自动切回退管线并写日志
pub async fn start_gated_transcode_stream(
    video_path: &Path,
    mode: MediaTranscodeMode,
    start_sec: u64,
    audio_index: usize,
    meta: &TranscodeMediaMeta,
) -> Result<(Child, ChildStdout, Bytes, String), String> {
    let caps = tokio::task::spawn_blocking(detect_ffmpeg_capabilities)
        .await
        .unwrap_or_else(|_| detect_ffmpeg_capabilities());
    let ffmpeg_path = caps.ffmpeg_path.ok_or_else(|| {
        "本机未检测到 ffmpeg，无法启用兼容转码（请安装 ffmpeg 或保持原画直推）".to_string()
    })?;

    // 入口钳制 audio_index，避免越界时 `-map 0:a:{idx}?` 静默产出无声视频
    let safe_audio_index = if audio_index < meta.audio_track_channels.len() {
        audio_index
    } else {
        0
    };
    let disp_dims = meta.effective_display_dims();
    let target_dims = compute_target_1080p_dims(disp_dims);
    let src_audio_channels = meta
        .audio_track_channels
        .get(safe_audio_index)
        .copied()
        .unwrap_or(2);
    let want_hdr_map = meta.is_hdr_pq_hlg || meta.is_dv_profile5;
    let is_4k_src = disp_dims.is_some_and(|(w, h)| w.max(h) >= 3000 || w.min(h) >= 1800);

    let mut candidates: Vec<(MediaTranscodeMode, TranscodeBackend, bool, String)> = Vec::new();
    if mode == MediaTranscodeMode::AudioCompat {
        candidates.push((
            MediaTranscodeMode::AudioCompat,
            TranscodeBackend::HybridHw,
            false,
            "视频原画直通 + 320k AAC 音频".to_string(),
        ));
        // 若源片为 AV1/VP9 等无法 copy 封装进 MPEG-TS 的视频流，自动无感降级 1080p 兼容转码防止返回 503
        if caps.is_hardware {
            candidates.push((
                MediaTranscodeMode::Compat1080p,
                TranscodeBackend::HybridHw,
                false,
                format!("1080p 自动兼容兜底 ({})", caps.video_encoder),
            ));
        }
        candidates.push((
            MediaTranscodeMode::Compat1080p,
            TranscodeBackend::CpuSafe,
            false,
            "1080p 自动兼容软编兜底 (libx264)".to_string(),
        ));
    } else {
        // 优先走 Vulkan libplacebo 全 GPU 色调映射（比纯 CPU zscale 快数倍，且原生支持 HDR10 / HLG / DV Profile 5）
        if want_hdr_map && caps.vulkan_libplacebo && caps.is_hardware {
            candidates.push((
                mode,
                TranscodeBackend::VulkanPlaceboHw,
                false,
                format!("1080p Vulkan GPU HDR 映射硬编 ({})", caps.video_encoder),
            ));
        }
        if caps.cuda_full_pipeline && meta.can_use_cuda_full() && target_dims.is_some() {
            candidates.push((
                mode,
                TranscodeBackend::CudaFull,
                false,
                "1080p 全 GPU 极速转码 (CUDA+NVENC)".to_string(),
            ));
        }
        // 仅非 4K 片源且不支持 Vulkan GPU 时才允许 CPU zscale 映射，彻底杜绝 4K 原盘掉进纯 CPU 浮点映射拖垮实时倍速
        if meta.is_hdr_pq_hlg && !is_4k_src && caps.hdr_tonemap_filter && caps.is_hardware {
            candidates.push((
                mode,
                TranscodeBackend::HybridHw,
                true,
                format!("1080p HDR->SDR 色调映射硬编 ({})", caps.video_encoder),
            ));
        }
        if caps.is_hardware {
            candidates.push((
                mode,
                TranscodeBackend::HybridHw,
                false,
                format!("1080p 硬件转码 ({})", caps.video_encoder),
            ));
        }
        candidates.push((
            mode,
            TranscodeBackend::CpuSafe,
            false,
            "1080p 兼容软编转码 (libx264)".to_string(),
        ));
    }

    let mut last_err = String::from("未产出有效 MPEG-TS 流");

    for (cand_mode, backend, apply_tonemap, label) in candidates {
        let args = build_ffmpeg_args_full(
            video_path,
            cand_mode,
            backend,
            start_sec,
            safe_audio_index,
            &caps.video_encoder,
            target_dims,
            apply_tonemap,
            meta.is_hlg,
            src_audio_channels,
            meta.fps,
            meta.no_audio_stream,
        );

        let mut cmd = TokioCommand::new(&ffmpeg_path);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                last_err = format!("启动 FFmpeg ({label}) 失败: {e}");
                continue;
            }
        };

        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            continue;
        };
        // spawn 后立刻异步排空 stderr，根绝 Windows 4KB 管道写满导致 12s 门控期间死锁 FFmpeg
        let stderr_drain =
            StderrRingDrain::spawn(child.stderr.take(), Some(("transcode", label.clone())));

        // 首包门控：最多等待 12s 读取至少 7 个 TS 包（1316 B）并校验 0x47 同步字
        const GATE_MIN_BYTES: usize = 188 * 7;
        let mut first_buf = Vec::with_capacity(16 * 1024);
        let mut tmp = [0u8; 8192];

        let gate_res = tokio::time::timeout(Duration::from_secs(12), async {
            while first_buf.len() < GATE_MIN_BYTES {
                let n = stdout.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                first_buf.extend_from_slice(&tmp[..n]);
            }
            Ok::<usize, std::io::Error>(first_buf.len())
        })
        .await;

        let valid_ts = matches!(gate_res, Ok(Ok(len)) if len >= 188)
            && first_buf.first() == Some(&0x47)
            && (first_buf.len() < 189 || first_buf[188] == 0x47);

        if valid_ts {
            return Ok((child, stdout, Bytes::from(first_buf), label));
        }

        // 当前候选管线未产出合法 TS 首包：杀掉进程并提取环形尾部 stderr 报错，无缝切换下一档回退管线
        let _ = child.kill().await;
        let _ = child.wait().await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        let err_msg = stderr_drain.tail_string(240);
        let reason = if err_msg.is_empty() {
            "首包超时或提前 EOF".to_string()
        } else {
            err_msg
        };
        append_log_line(
            "WARN",
            "transcode",
            &format!("管线 [{label}] 首包未就绪，自动降级回退: {reason}"),
        );
        last_err = format!("{label}: {reason}");
    }

    Err(format!("兼容转码启动失败（{last_err}）"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_60gb_4k_hdr_truehd_ffprobe_and_recommends_compat() {
        let sample = br#"{
          "format": { "duration": "7420.5", "bit_rate": "68500000" },
          "streams": [
            {
              "codec_type": "video",
              "codec_name": "hevc",
              "width": 3840,
              "height": 2160,
              "pix_fmt": "yuv420p10le",
              "color_transfer": "smpte2084"
            },
            {
              "codec_type": "audio",
              "codec_name": "truehd",
              "channels": 8,
              "tags": { "language": "eng", "title": "Atmos 7.1" }
            },
            {
              "codec_type": "audio",
              "codec_name": "aac",
              "channels": 2,
              "tags": { "language": "chi" }
            }
          ]
        }"#;
        let info = parse_ffprobe_json(sample, 64_000_000_000).unwrap();
        assert_eq!(info.duration_sec, 7421);
        assert!(info.is_10bit_or_hdr);
        assert!(info.recommend_compat);
        assert_eq!(info.recommend_mode, Some(MediaTranscodeMode::Compat1080p));
        assert_eq!(info.audio_tracks.len(), 2);
        assert!(info.audio_tracks[0].high_risk);
        assert!(!info.audio_tracks[1].high_risk);
    }

    #[test]
    fn cuda_full_args_exclude_software_pix_fmt_and_nobuffer_and_preserve_aspect() {
        assert_eq!(compute_target_1080p_dims(Some((3840, 1608))), Some((1920, 804)));
        assert_eq!(compute_target_1080p_dims(Some((1280, 720))), Some((1280, 720)));

        let args = build_ffmpeg_args_for_backend(
            Path::new(r"F:\Movies\60GB_Remux.mkv"),
            MediaTranscodeMode::Compat1080p,
            TranscodeBackend::CudaFull,
            1830,
            1,
            "h264_nvenc",
            Some((1920, 804)),
        );
        let ss_pos = args.iter().position(|a| a == "-ss").unwrap();
        let i_pos = args.iter().position(|a| a == "-i").unwrap();
        assert!(ss_pos < i_pos, "-ss 必须在 -i 之前以支持 60GB 大文件秒级 seek");
        assert!(args.contains(&"scale_cuda=1920:804:format=nv12".to_string()));
        assert!(!args.contains(&"-pix_fmt".to_string()), "全 CUDA 管线严禁混带软件 -pix_fmt yuv420p");
        assert!(!args.contains(&"-colorspace".to_string()), "全 CUDA 管线严禁附带输出级 -colorspace 防触发软件 auto_scale 报错");
        assert!(!args.iter().any(|a| a.contains("nobuffer")), "严禁对高码率本地原盘启用 +nobuffer");
        assert!(args.contains(&"-flush_packets".to_string()));
        assert!(args.contains(&"320k".to_string()));

        // 验证 4K HDR10 + 7.1 环绕音轨转码自动生成带兜底输入色彩的 Hable 色调映射与 ITU 中置人声增强矩阵
        let hdr_args = build_ffmpeg_args_with_options(
            Path::new(r"F:\Movies\4K_HDR_Atmos.mkv"),
            MediaTranscodeMode::Compat1080p,
            TranscodeBackend::HybridHw,
            0,
            0,
            "h264_nvenc",
            Some((1920, 1080)),
            true,
            false,
            8,
        );
        assert!(
            hdr_args.iter().any(|a| a.contains("tin=smpte2084")
                && a.contains("rin=tv:t=linear:npl=100:p=bt709:m=gbr")
                && a.contains("tonemap=tonemap=hable")),
            "HDR 转码必须携带 FFmpeg 7+ libzimg 合法色彩路径参数并启用 Hable 色调映射"
        );
        assert!(
            hdr_args.iter().any(|a| a.contains("0.707*FC")),
            "7.1 环绕音轨下混必须提升中置对白 FC 权重"
        );

        // 验证杜比视界 Profile 5 (IPT-PQ) 不会被误判为普通 PQ/HLG 去跑崩 zscale
        let dv5_json = br#"{
          "format": { "duration": "6000", "bit_rate": "25000000" },
          "streams": [
            {
              "codec_type": "video",
              "codec_name": "hevc",
              "codec_tag_string": "dvhe",
              "width": 3840,
              "height": 2160,
              "pix_fmt": "yuv420p10le",
              "side_data_list": [{ "side_data_type": "DOVI configuration record", "dv_profile": 5 }]
            }
          ]
        }"#;
        let dv5_info = parse_ffprobe_json(dv5_json, 18_000_000_000).unwrap();
        assert!(dv5_info.is_dv_profile5);
        assert!(!dv5_info.is_hdr_pq_hlg, "DV Profile 5 绝不应挂载常规 zscale");
    }

    #[test]
    fn transcode_mode_serde_matches_frontend_wire_names_and_aliases() {
        let pairs = [
            (MediaTranscodeMode::Auto, "\"auto\""),
            (MediaTranscodeMode::Direct, "\"direct\""),
            (MediaTranscodeMode::AudioCompat, "\"audio-compat\""),
            (MediaTranscodeMode::Compat4k, "\"compat-4k\""),
            (MediaTranscodeMode::Compat1080p, "\"compat-1080p\""),
        ];
        for (variant, expected_json) in pairs {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected_json);
            let parsed: MediaTranscodeMode = serde_json::from_str(expected_json).unwrap();
            assert_eq!(parsed, variant);
        }
        // 兼容历史别名防旧版请求报错
        assert_eq!(
            serde_json::from_str::<MediaTranscodeMode>("\"compat1080p\"").unwrap(),
            MediaTranscodeMode::Compat1080p
        );
        assert_eq!(
            serde_json::from_str::<MediaTranscodeMode>("\"compat4k\"").unwrap(),
            MediaTranscodeMode::Compat4k
        );
    }

    #[test]
    fn parses_embedded_text_and_bitmap_subtitle_tracks_and_fps() {
        let sample = r#"{
          "format": { "duration": "5400", "bit_rate": "32000000", "format_name": "matroska,webm" },
          "streams": [
            {
              "index": 0,
              "codec_type": "video",
              "codec_name": "hevc",
              "width": 3840,
              "height": 2160,
              "avg_frame_rate": "24000/1001"
            },
            {
              "index": 2,
              "codec_type": "subtitle",
              "codec_name": "subrip",
              "disposition": { "default": 1 },
              "tags": { "language": "chi", "title": "简体中文" }
            },
            {
              "index": 3,
              "codec_type": "subtitle",
              "codec_name": "hdmv_pgs_subtitle",
              "tags": { "language": "eng" }
            }
          ]
        }"#
        .as_bytes();
        let info = parse_ffprobe_json(sample, 21_600_000_000).unwrap();
        assert_eq!(info.container_format, "matroska,webm");
        assert!((info.fps.unwrap() - 23.976).abs() < 0.05);
        assert_eq!(info.subtitle_tracks.len(), 2);
        assert!(info.subtitle_tracks[0].is_text);
        assert!(info.subtitle_tracks[0].is_default);
        assert_eq!(info.subtitle_tracks[0].sub_index, 0);
        assert!(!info.subtitle_tracks[1].is_text);
        assert_eq!(info.subtitle_tracks[1].sub_index, 1);
    }

    #[test]
    fn vulkan_placebo_vf_enforces_even_dimensions_and_audio_compat_avoids_desync() {
        let vf_sized = build_vulkan_placebo_vf(Some((1916, 1080)));
        assert!(vf_sized.contains(":force_divisible_by=2:"));
        let vf_fallback = build_vulkan_placebo_vf(None);
        assert!(vf_fallback.contains(":force_divisible_by=2:"));

        let args = build_ffmpeg_args_with_options(
            Path::new(r"F:\Movies\Remux.mkv"),
            MediaTranscodeMode::AudioCompat,
            TranscodeBackend::HybridHw,
            600,
            0,
            "h264_nvenc",
            None,
            false,
            false,
            6,
        );
        assert!(args.contains(&"-noaccurate_seek".to_string()));
        assert!(args.contains(&"-copyts".to_string()));
        assert!(args.contains(&"-start_at_zero".to_string()));
        assert!(args.contains(&"0:V:0".to_string()));
        assert!(
            !args.iter().any(|a| a.contains("first_pts=0")),
            "AudioCompat (-c:v copy) 严禁带 first_pts=0 导致音画错位"
        );
    }

    #[test]
    fn ffprobe_skips_attached_pic_falls_back_stream_duration_and_guards_unknown_dovi() {
        let sample = br#"{
          "format": { "format_name": "matroska,webm" },
          "streams": [
            {
              "index": 0,
              "codec_type": "video",
              "codec_name": "webp",
              "disposition": { "attached_pic": 1 },
              "width": 600,
              "height": 900
            },
            {
              "index": 1,
              "codec_type": "video",
              "codec_name": "hevc",
              "width": 3840,
              "height": 2160,
              "bit_rate": "34000000",
              "pix_fmt": "yuv420p10le",
              "tags": { "DURATION": "01:30:00.500" },
              "side_data_list": [{ "side_data_type": "DOVI configuration record" }]
            }
          ]
        }"#;
        let info = parse_ffprobe_json(sample, 24_000_000_000).unwrap();
        assert_eq!(info.video_codec.as_deref(), Some("hevc"));
        assert_eq!(info.width, Some(3840));
        assert_eq!(info.duration_sec, 5401);
        assert!((info.video_bitrate_mbps.unwrap() - 34.0).abs() < 0.2);
        assert!(info.is_dv_profile5, "无 HDR 基底层信号的未知 DOVI 应保守归入 DV5");

        // 环形 stderr 缓冲超长时应保留尾部关键信息而非整段清零
        let mut ring = VecDeque::new();
        push_ring_bytes(&mut ring, &"A".repeat(1500).into_bytes(), 2048);
        push_ring_bytes(&mut ring, &"ERR_TAIL".repeat(100).into_bytes(), 2048);
        let text: String = ring.into_iter().map(|b| b as char).collect();
        assert_eq!(text.len(), 2048);
        assert!(text.ends_with("ERR_TAIL"));
        assert!(text.starts_with('A'));
    }

    #[test]
    fn portrait_scaling_rotation_cuda_precheck_and_60fps_level_42() {
        // 1. 竖屏 4K (2160×3840) 缩放到 1080p 时必须对称保留 1080×1920，绝不能压扁成 608×1080
        assert_eq!(
            compute_target_1080p_dims(Some((2160, 3840))),
            Some((1080, 1920))
        );
        assert_eq!(
            compute_target_dims(Some((2160, 3840)), 3840, 2160),
            Some((2160, 3840))
        );

        // 2. 解析含 side_data rotation=-90 与无音轨的竖屏 4K JSON
        let rotated_silent_json = br#"{
          "format": { "duration": "18.0", "bit_rate": "16600000" },
          "streams": [
            {
              "codec_type": "video",
              "codec_name": "h264",
              "width": 3840,
              "height": 2160,
              "pix_fmt": "yuv420p",
              "avg_frame_rate": "60/1",
              "side_data_list": [{ "side_data_type": "Display Matrix", "rotation": -90 }]
            }
          ]
        }"#;
        let info = parse_ffprobe_json(rotated_silent_json, 35_300_000).unwrap();
        assert_eq!(info.rotation_deg, 270);
        assert!(info.no_audio_stream);
        assert_eq!(info.effective_display_dims(), Some((2160, 3840)));

        // 3. CudaFull 预筛：旋转流、H.264 10-bit、YUV444P 均自动绕开 scale_cuda；HEVC 10-bit 正常放行
        let meta_rot = TranscodeMediaMeta {
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv420p".into()),
            src_dims: Some((3840, 2160)),
            rotation_deg: 270,
            ..TranscodeMediaMeta::default()
        };
        assert!(!meta_rot.can_use_cuda_full());
        assert_eq!(meta_rot.effective_display_dims(), Some((2160, 3840)));

        let meta_hi10 = TranscodeMediaMeta {
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv420p10le".into()),
            src_dims: Some((1920, 1080)),
            ..TranscodeMediaMeta::default()
        };
        assert!(!meta_hi10.can_use_cuda_full());

        let meta_444 = TranscodeMediaMeta {
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv444p".into()),
            src_dims: Some((1920, 1080)),
            ..TranscodeMediaMeta::default()
        };
        assert!(!meta_444.can_use_cuda_full());

        let meta_hevc10 = TranscodeMediaMeta {
            video_codec: Some("hevc".into()),
            pix_fmt: Some("yuv420p10le".into()),
            src_dims: Some((3840, 2160)),
            ..TranscodeMediaMeta::default()
        };
        assert!(meta_hevc10.can_use_cuda_full());

        // 4. 1080p@60fps 自动升 Level 4.2（根治 h264_nvenc -22 Invalid Level），120fps 降帧 60，无音轨带 -an
        let args_60 = build_ffmpeg_args_full(
            Path::new("60fps_silent.mp4"),
            MediaTranscodeMode::Compat1080p,
            TranscodeBackend::CudaFull,
            0,
            0,
            "h264_nvenc",
            Some((1080, 1920)),
            false,
            false,
            0,
            Some(60.0),
            true,
        );
        let lvl_pos = args_60.iter().position(|a| a == "-level").unwrap();
        assert_eq!(args_60[lvl_pos + 1], "4.2");
        assert!(args_60.contains(&"-an".to_string()));
        assert!(!args_60.contains(&"-c:a".to_string()));

        let args_120 = build_ffmpeg_args_full(
            Path::new("120fps.mp4"),
            MediaTranscodeMode::Compat1080p,
            TranscodeBackend::HybridHw,
            0,
            0,
            "h264_nvenc",
            Some((1920, 1080)),
            false,
            false,
            2,
            Some(120.0),
            false,
        );
        let r_pos = args_120.iter().position(|a| a == "-r").unwrap();
        assert_eq!(args_120[r_pos + 1], "60");
    }
}
