//! 影院级高清电影智能 4 级播放决策引擎（Tier 0 DirectPlay / Tier 1 DirectStream / Tier 2A 4K HEVC / Tier 2B 1080p H.264）
//! 依据电视端 HELLO_ACK 真实硬件解码画像、影片 FFprobe 元数据与本机 GPU 编码能力自动匹配最优低耗高画质链路

use crate::transcode::{FfmpegCapabilities, MediaProbeInfo, MediaTranscodeMode};
use serde::{Deserialize, Serialize};

/// 电视端通过 HELLO_ACK 上报的真实媒体解码能力画像
#[derive(Debug, Clone)]
pub struct TvMediaCaps {
    pub supports_hls: bool,
    pub supports_hevc: bool,
    pub hevc_main10: bool,
    pub supports_hdr10: bool,
    pub supports_dolby_vision: bool,
    pub max_avc_width: u32,
    pub max_avc_height: u32,
    pub max_hevc_width: u32,
    pub max_hevc_height: u32,
    pub total_ram_mb: u32,
    pub audio_codecs: Vec<String>,
}

/// 实际生效的 4 级播放策略档位（全显式 serde rename 固化前后端协议契约，防止重构漂移）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackTier {
    /// Tier 0：零转码原画直推（HTTP Range，保留原生 4K HDR / 杜比视界与内嵌/外挂字幕）
    #[serde(rename = "direct-play")]
    DirectPlay,
    /// Tier 1：无损视频直通 (-c:v copy) + 320k AAC 音频兼容（0 显卡编码开销，保留 100% 原始画质）
    #[serde(rename = "direct-stream")]
    DirectStream,
    /// Tier 2A：4K HEVC GPU 智能压码（18~22 Mbps，保留原生 4K 清晰度；HDR 电视保 10-bit，SDR 电视走 Vulkan GPU 映射）
    #[serde(rename = "transcode4k-hevc")]
    Transcode4kHevc,
    /// Tier 2B：1080p H.264 GPU 兼容转码（10~12 Mbps High@L4.1 + Vulkan GPU HDR->SDR 映射）
    #[serde(rename = "transcode1080p-h264")]
    Transcode1080pH264,
}

/// 实际采用的局域网点播传输协议
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StreamProtocol {
    HttpRange,
    VodHls,
    LegacyTs,
}

/// 智能决策最终执行方案
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackPlan {
    pub tier: PlaybackTier,
    pub protocol: StreamProtocol,
    pub effective_mode: MediaTranscodeMode,
    pub preserve_hdr10: bool,
    pub label: String,
    pub reason: String,
}

fn normalize_audio_codec(codec: &str) -> String {
    let lower = codec.trim().to_ascii_lowercase();
    // 蓝光/DVD 专用大端封包 LPCM 严禁当作普通 PCM 放行（老电视 AudioTrack 极易初始化失败或静音）
    if matches!(lower.as_str(), "pcm_bluray" | "pcm_dvd") {
        return lower;
    }
    if matches!(
        lower.as_str(),
        "pcm" | "lpcm" | "pcm_s16le" | "pcm_u8" | "pcm_s24le"
    ) {
        return "pcm".to_string();
    }
    match lower.as_str() {
        "dca" | "dts-hd" | "dts_hd" => "dts".to_string(),
        "mlp" => "truehd".to_string(),
        "mp4a" | "aac_latm" => "aac".to_string(),
        "ec-3" | "ec3" => "eac3".to_string(),
        "ac-3" => "ac3".to_string(),
        other => other.to_string(),
    }
}

fn tv_supports_audio_codec(tv: &TvMediaCaps, raw_codec: &str, channels: u32) -> bool {
    let norm = normalize_audio_codec(raw_codec);
    // 蓝光 LPCM 或超过 2 声道的非压缩 PCM 均不直接放行，交由 DirectStream 稳定下混 320k AAC
    if matches!(norm.as_str(), "pcm_bluray" | "pcm_dvd")
        || (norm == "pcm" && channels > 2)
        || (raw_codec.trim().to_ascii_lowercase().starts_with("pcm_") && norm != "pcm")
    {
        return false;
    }
    if tv.audio_codecs.is_empty() {
        // 旧版 TV 未上报 audio_ext 时采用保守基础白名单，绝不误杀常规 AAC/MP3
        return matches!(norm.as_str(), "aac" | "mp3" | "pcm");
    }
    tv.audio_codecs
        .iter()
        .any(|c| normalize_audio_codec(c) == norm)
}

fn is_video_copy_safe_for_remux(video_codec: Option<&str>) -> bool {
    matches!(video_codec, Some("h264" | "hevc" | "h265"))
}

/// 方向无关的解码器分辨率边界核验（自动对齐长边与短边，确保竖屏 `2160×3840` / `1080×1920` 不被横屏上限误杀）
pub fn fits_decoder_bounds(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> bool {
    if max_w == 0 || max_h == 0 {
        return false;
    }
    let (src_long, src_short) = if src_w >= src_h {
        (src_w, src_h)
    } else {
        (src_h, src_w)
    };
    let (lim_long, lim_short) = if max_w >= max_h {
        (max_w, max_h)
    } else {
        (max_h, max_w)
    };
    src_long <= lim_long && src_short <= lim_short
}

fn probe_can_use_cuda_full(probe: &MediaProbeInfo) -> bool {
    if probe.width.is_none() || probe.height.is_none() || probe.rotation_deg.rem_euclid(360) != 0 {
        return false;
    }
    match probe.video_codec.as_deref() {
        Some("h264") => match probe.pix_fmt.as_deref() {
            Some("yuv420p" | "yuvj420p" | "nv12") => true,
            Some(_) => false,
            None => !probe.is_10bit_or_hdr,
        },
        Some("hevc" | "h265") => match probe.pix_fmt.as_deref() {
            Some("yuv420p" | "yuvj420p" | "nv12" | "yuv420p10le" | "p010le" | "p010") => true,
            Some(_) => false,
            None => true,
        },
        _ => false,
    }
}

/// 按源片信息、电视硬件能力、用户偏好与本机 FFmpeg GPU 能力，计算出最稳妥的高画质播放方案
pub fn decide_playback_plan(
    probe: &MediaProbeInfo,
    tv_caps: Option<&TvMediaCaps>,
    requested_mode: MediaTranscodeMode,
    audio_index: usize,
    ffmpeg: &FfmpegCapabilities,
) -> PlaybackPlan {
    let use_hls = tv_caps.is_some_and(|c| c.supports_hls) && probe.duration_sec > 0;
    let transcode_proto = if use_hls {
        StreamProtocol::VodHls
    } else {
        StreamProtocol::LegacyTs
    };
    let proto_tag = if use_hls { "fMP4 HLS" } else { "TS" };

    // 1. 本机未装 FFmpeg 时，所有模式安全降级为原画直推
    if !ffmpeg.available {
        return PlaybackPlan {
            tier: PlaybackTier::DirectPlay,
            protocol: StreamProtocol::HttpRange,
            effective_mode: MediaTranscodeMode::Direct,
            preserve_hdr10: false,
            label: "零转码原画直推".to_string(),
            reason: if requested_mode == MediaTranscodeMode::Direct
                || requested_mode == MediaTranscodeMode::Auto
            {
                "本机未检测到 FFmpeg，当前以原画直推播放".to_string()
            } else {
                "本机未检测到 FFmpeg，已自动回退原画直推".to_string()
            },
        };
    }

    // 2. 用户显式指定原画直推
    if requested_mode == MediaTranscodeMode::Direct {
        return PlaybackPlan {
            tier: PlaybackTier::DirectPlay,
            protocol: StreamProtocol::HttpRange,
            effective_mode: MediaTranscodeMode::Direct,
            preserve_hdr10: false,
            label: "零转码原画直推".to_string(),
            reason: "已按选择以 0 转码原画直推，保留原始码率与封装".to_string(),
        };
    }

    let is_hdr_source = probe.is_hdr_pq_hlg && !probe.is_dv_profile5;
    let cuda_ok = probe_can_use_cuda_full(probe);
    // 必须结合 use_hls（含 duration_sec > 0），避免无时长视频产出 Transcode4kHevc + LegacyTs 货不对板
    let tv_supports_4k_hevc = use_hls
        && tv_caps.is_some_and(|c| {
            c.supports_hevc
                && c.max_hevc_width.max(c.max_hevc_height) >= 3840
                && c.max_hevc_width.min(c.max_hevc_height) >= 2160
        });
    let can_encode_4k_hevc = tv_supports_4k_hevc && ffmpeg.hevc_encoder.is_some();
    let preserve_hdr10_for_4k = is_hdr_source
        && tv_caps.is_some_and(|c| c.supports_hdr10 && c.hevc_main10)
        && ffmpeg.hevc_10bit;

    let build_4k_plan = |reason: String| -> PlaybackPlan {
        let hevc_enc = ffmpeg.hevc_encoder.as_deref().unwrap_or("hevc");
        let need_hdr_to_sdr =
            (probe.is_hdr_pq_hlg || probe.is_dv_profile5) && !preserve_hdr10_for_4k;
        let label = if preserve_hdr10_for_4k && ffmpeg.cuda_hevc_pipeline && cuda_ok {
            format!("4K HDR10 全 GPU 零拷贝 (CUDA+HEVC · {proto_tag})")
        } else if preserve_hdr10_for_4k {
            format!("4K HDR10 HEVC 硬编 ({hevc_enc} · {proto_tag})")
        } else if need_hdr_to_sdr && ffmpeg.vulkan_libplacebo_hevc {
            format!("4K HEVC GPU 映射 ({hevc_enc} · {proto_tag})")
        } else if !need_hdr_to_sdr && ffmpeg.cuda_hevc_pipeline && cuda_ok {
            format!("4K 全 GPU 零拷贝 (CUDA+HEVC · {proto_tag})")
        } else {
            format!("4K HEVC 硬编 ({hevc_enc} · {proto_tag})")
        };
        PlaybackPlan {
            tier: PlaybackTier::Transcode4kHevc,
            protocol: transcode_proto,
            effective_mode: MediaTranscodeMode::Compat4k,
            preserve_hdr10: preserve_hdr10_for_4k,
            label,
            reason,
        }
    };

    let build_1080p_plan = |reason: String| -> PlaybackPlan {
        let label = if (probe.is_hdr_pq_hlg || probe.is_dv_profile5)
            && ffmpeg.vulkan_libplacebo
            && ffmpeg.is_hardware
        {
            format!(
                "1080p Vulkan GPU HDR 映射 ({} · {proto_tag})",
                ffmpeg.video_encoder
            )
        } else if ffmpeg.cuda_full_pipeline && cuda_ok {
            format!("1080p 全 GPU 极速转码 (CUDA+NVENC · {proto_tag})")
        } else if ffmpeg.is_hardware {
            format!("1080p 硬件转码 ({} · {proto_tag})", ffmpeg.video_encoder)
        } else {
            format!("1080p 兼容软编 (libx264 · {proto_tag})")
        };
        PlaybackPlan {
            tier: PlaybackTier::Transcode1080pH264,
            protocol: transcode_proto,
            effective_mode: MediaTranscodeMode::Compat1080p,
            preserve_hdr10: false,
            label,
            reason,
        }
    };

    let build_audio_compat_plan = |reason: String| -> PlaybackPlan {
        if !is_video_copy_safe_for_remux(probe.video_codec.as_deref()) {
            return build_1080p_plan(format!(
                "源视频编码（{}）无法无损直通封包，已自动切至 1080p 兼容转码",
                probe.video_codec.as_deref().unwrap_or("unknown")
            ));
        }
        // Tier 1 无损视频直通采用实时重封装流（0 GPU 编码、任意 GOP 不 503、8ms 音画同步 + 偏移 WebVTT 字幕）
        PlaybackPlan {
            tier: PlaybackTier::DirectStream,
            protocol: StreamProtocol::LegacyTs,
            effective_mode: MediaTranscodeMode::AudioCompat,
            preserve_hdr10: false,
            label: "无损原画视频 + 320k AAC (极速直通)".to_string(),
            reason,
        }
    };

    // 3. 用户显式指定仅转音频 / 4K 压码 / 1080p 兼容
    match requested_mode {
        MediaTranscodeMode::AudioCompat => {
            return build_audio_compat_plan(
                "视频流无损直通（0 损耗），仅实时将音轨转为 320k 兼容 AAC".to_string(),
            );
        }
        MediaTranscodeMode::Compat4k => {
            if can_encode_4k_hevc {
                return build_4k_plan(
                    "已启用 4K HEVC GPU 智能压码，在保留 4K 清晰度的同时稳定带宽".to_string(),
                );
            }
            return build_1080p_plan(
                "当前电视或本机未就绪 4K HEVC 点播条件，已自动采用 1080p GPU 兼容转码".to_string(),
            );
        }
        MediaTranscodeMode::Compat1080p => {
            return build_1080p_plan(
                "已启用 1080p 高兼容 GPU 转码，适配老款电视与受限局域网带宽".to_string(),
            );
        }
        MediaTranscodeMode::Auto | MediaTranscodeMode::Direct => {}
    }

    // 4. 智能自动决策（Auto）
    let Some(tv) = tv_caps else {
        // 免装 DLNA 电视无硬件画像：对电视自带 DLNA 极难硬解的必败规格（AV1/VP9/H.264 10-bit/DV5）自动启用兼容流保护
        if matches!(probe.video_codec.as_deref(), Some("av1" | "vp9"))
            || probe.is_dv_profile5
            || (probe.video_codec.as_deref() == Some("h264") && probe.is_10bit_or_hdr)
        {
            return build_1080p_plan(format!(
                "检测到电视自带 DLNA 极易拒播的规格（{}），已自动启用 1080p 实时兼容流",
                probe.video_codec.as_deref().unwrap_or("DV5/10-bit")
            ));
        }
        return PlaybackPlan {
            tier: PlaybackTier::DirectPlay,
            protocol: StreamProtocol::HttpRange,
            effective_mode: MediaTranscodeMode::Direct,
            preserve_hdr10: false,
            label: "零转码原画直推 (DLNA)".to_string(),
            reason: "免装 DLNA 模式优先尝试原画直推，遇黑屏或无声可一键切换兼容模式".to_string(),
        };
    };

    // 若 ffprobe 超时/缺失未能获取编码元数据，但大体积启发式已标记 recommend_compat，绝不谎报“完全兼容”
    if probe.video_codec.is_none() && probe.recommend_compat {
        let why = probe
            .recommend_reason
            .clone()
            .unwrap_or_else(|| "未能及时探测超大原盘编码细节，已自动采用安全兼容方案".to_string());
        return match probe.recommend_mode {
            Some(MediaTranscodeMode::AudioCompat) => build_audio_compat_plan(why),
            _ => build_1080p_plan(why),
        };
    }

    let (src_w, src_h) = probe.effective_display_dims().unwrap_or((1920, 1080));
    let total_bitrate_mbps = probe.bitrate_mbps.unwrap_or(0.0);
    // 单轨 DirectStream 仅传输 1 路视频 + 0.32 Mbps AAC：按真实选中轨之外的副音轨区分估算（并设上限防低估视频码率）
    let mut audio_overhead_est = 0.0f32;
    for (i, a) in probe.audio_tracks.iter().enumerate() {
        let track_est: f32 = match a.codec.as_str() {
            "truehd" | "mlp" | "pcm_bluray" | "pcm_dvd" => 3.5,
            "dts" | "dca" | "dts-hd" => 1.5,
            "eac3" | "ac3" => 0.5,
            _ => 0.25,
        };
        if i == audio_index {
            // 当前所选音轨若为高码率无损，转 320k AAC 后也可净省码率
            audio_overhead_est += (track_est - 0.32).max(0.0);
        } else {
            audio_overhead_est += track_est;
        }
    }
    let capped_overhead = audio_overhead_est.min(total_bitrate_mbps * 0.35);
    let video_est_mbps = probe
        .video_bitrate_mbps
        .unwrap_or_else(|| (total_bitrate_mbps - capped_overhead).max(0.0));
    let max_direct_mbps = if tv.total_ram_mb < 1800 {
        35.0
    } else if tv.total_ram_mb <= 3200 {
        52.0
    } else {
        95.0
    };

    let mut video_blocker: Option<String> = None;
    match probe.video_codec.as_deref() {
        Some("h264") => {
            if !fits_decoder_bounds(src_w, src_h, tv.max_avc_width, tv.max_avc_height) {
                video_blocker = Some(format!(
                    "源片 {src_w}×{src_h} 超出电视 H.264 硬解上限 ({}×{})",
                    tv.max_avc_width, tv.max_avc_height
                ));
            } else if probe.is_10bit_or_hdr {
                video_blocker = Some("电视硬件解码器普遍不支持 H.264 10-bit".to_string());
            }
        }
        Some("hevc" | "h265") => {
            if !tv.supports_hevc {
                video_blocker = Some("当前电视不支持 HEVC (H.265) 硬件解码".to_string());
            } else if !fits_decoder_bounds(src_w, src_h, tv.max_hevc_width, tv.max_hevc_height) {
                video_blocker = Some(format!(
                    "源片 {src_w}×{src_h} 超出电视 HEVC 硬解上限 ({}×{})",
                    tv.max_hevc_width, tv.max_hevc_height
                ));
            } else if probe.is_10bit_or_hdr && !tv.hevc_main10 {
                video_blocker = Some("当前电视不支持 HEVC 10-bit Main10 硬解".to_string());
            } else if probe.is_dv_profile5 && !tv.supports_dolby_vision {
                if ffmpeg.vulkan_libplacebo || ffmpeg.vulkan_libplacebo_hevc {
                    video_blocker =
                        Some("杜比视界 Profile 5 需 GPU 色调映射以防非杜比视界电视紫绿偏色".to_string());
                } else {
                    video_blocker = Some("电视不支持杜比视界，Profile 5 直推可能出现紫绿偏色".to_string());
                }
            }
        }
        Some(other) => {
            video_blocker = Some(format!("源视频编码 {other} 可能不被电视原生硬解支持"));
        }
        None => {}
    }

    let mut direct_play_only_bitrate_blocker: Option<String> = None;
    if video_blocker.is_none() && total_bitrate_mbps > max_direct_mbps {
        if video_est_mbps > 0.0
            && video_est_mbps + 0.5 <= max_direct_mbps
            && is_video_copy_safe_for_remux(probe.video_codec.as_deref())
        {
            // 多条无损副音轨拉高了容器总码率，剥离副音轨走无损单轨 DirectStream 即可安全流畅播放
            direct_play_only_bitrate_blocker = Some(format!(
                "原盘含多条高码率音轨（总计 {total_bitrate_mbps:.0} Mbps），剥离副音轨后视频码率约 {video_est_mbps:.0} Mbps 可无损直通"
            ));
        } else {
            video_blocker = Some(format!(
                "源片码率 {total_bitrate_mbps:.0} Mbps 超过该电视安全直推上限 ({max_direct_mbps:.0} Mbps)"
            ));
        }
    }

    let selected_track = probe
        .audio_tracks
        .get(audio_index)
        .or_else(|| probe.audio_tracks.first());
    let audio_blocker = selected_track.and_then(|track| {
        if tv_supports_audio_codec(tv, &track.codec, track.channels) {
            None
        } else {
            Some(format!(
                "当前音轨 {} ({}ch) 需兼容转换",
                track.codec.to_uppercase(),
                track.channels
            ))
        }
    });

    // Tier 0: 视频 + 音轨全兼容且总码率安全 → 零损耗原画直推
    if video_blocker.is_none()
        && audio_blocker.is_none()
        && direct_play_only_bitrate_blocker.is_none()
    {
        return PlaybackPlan {
            tier: PlaybackTier::DirectPlay,
            protocol: StreamProtocol::HttpRange,
            effective_mode: MediaTranscodeMode::Direct,
            preserve_hdr10: false,
            label: "智能原画直推".to_string(),
            reason: "电视硬件完全兼容源片音视频规格，已自动零损耗直推".to_string(),
        };
    }

    // Tier 1: 视频完全兼容，仅音轨不支持或需剥离副音轨降码率 → 无损视频直通 + 仅转 320k AAC
    if video_blocker.is_none() {
        let why = audio_blocker
            .or(direct_play_only_bitrate_blocker)
            .unwrap_or_else(|| "音轨需要兼容转换".to_string());
        return build_audio_compat_plan(format!(
            "{why}；已自动保持原生视频 0 损耗直通，仅转 320k AAC"
        ));
    }

    // Tier 2A / 2B: 视频受限 → 优先 4K HEVC（若电视与本机支持且源片 > 1080p），否则 1080p H.264
    let why = video_blocker.unwrap_or_default();
    let is_above_1080p = src_w.max(src_h) > 1920 || src_w.min(src_h) > 1080;
    if can_encode_4k_hevc && is_above_1080p {
        return build_4k_plan(format!("{why}；已自动切至 4K HEVC GPU 智能压码保留超清画质"));
    }

    build_1080p_plan(format!("{why}；已自动切至 1080p GPU 流畅兼容模式"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcode::ProbedAudioTrack;

    fn full_gpu_caps() -> FfmpegCapabilities {
        FfmpegCapabilities {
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
        }
    }

    fn mitv4_caps() -> TvMediaCaps {
        TvMediaCaps {
            supports_hls: true,
            supports_hevc: true,
            hevc_main10: true,
            supports_hdr10: false,
            supports_dolby_vision: false,
            max_avc_width: 3840,
            max_avc_height: 2160,
            max_hevc_width: 3840,
            max_hevc_height: 2160,
            total_ram_mb: 2048,
            audio_codecs: vec!["lpcm".into(), "aac".into(), "mp3".into(), "ac3".into()],
        }
    }

    #[test]
    fn mitv4_4k_hevc_truehd_medium_bitrate_selects_tier1_lossless_direct_stream() {
        let probe = MediaProbeInfo {
            duration_sec: 7200,
            bitrate_mbps: Some(28.0),
            video_codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            is_10bit_or_hdr: true,
            is_hdr_pq_hlg: true,
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "truehd".into(),
                channels: 8,
                label: "TrueHD 7.1".into(),
                high_risk: true,
            }],
            ..MediaProbeInfo::default()
        };
        let plan = decide_playback_plan(
            &probe,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan.tier, PlaybackTier::DirectStream);
        assert_eq!(plan.protocol, StreamProtocol::LegacyTs);
        assert_eq!(plan.effective_mode, MediaTranscodeMode::AudioCompat);
    }

    #[test]
    fn mitv4_60gb_80mbps_remux_selects_tier2a_4k_hevc_instead_of_blurry_1080p() {
        let probe = MediaProbeInfo {
            duration_sec: 7200,
            bitrate_mbps: Some(78.0),
            video_codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            is_10bit_or_hdr: true,
            is_hdr_pq_hlg: true,
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "dts".into(),
                channels: 6,
                label: "DTS 5.1".into(),
                high_risk: true,
            }],
            ..MediaProbeInfo::default()
        };
        let plan = decide_playback_plan(
            &probe,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan.tier, PlaybackTier::Transcode4kHevc);
        assert_eq!(plan.protocol, StreamProtocol::VodHls);
        assert!(!plan.preserve_hdr10, "MiTV4 不支持 HDR10，应自动做 GPU HDR->SDR 映射");
    }

    #[test]
    fn legacy_1080p_h264_tv_falls_back_to_tier2b_1080p_h264_hls() {
        let old_tv = TvMediaCaps {
            supports_hls: true,
            supports_hevc: false,
            hevc_main10: false,
            supports_hdr10: false,
            supports_dolby_vision: false,
            max_avc_width: 1920,
            max_avc_height: 1080,
            max_hevc_width: 0,
            max_hevc_height: 0,
            total_ram_mb: 1024,
            audio_codecs: vec!["aac".into(), "mp3".into()],
        };
        let probe = MediaProbeInfo {
            duration_sec: 5400,
            bitrate_mbps: Some(22.0),
            video_codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            is_10bit_or_hdr: true,
            is_hdr_pq_hlg: true,
            ..MediaProbeInfo::default()
        };
        let plan = decide_playback_plan(
            &probe,
            Some(&old_tv),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan.tier, PlaybackTier::Transcode1080pH264);
        assert_eq!(plan.protocol, StreamProtocol::VodHls);
    }

    #[test]
    fn compatible_1080p_aac_selects_tier0_zero_transcode_direct_play() {
        let probe = MediaProbeInfo {
            duration_sec: 3600,
            bitrate_mbps: Some(12.0),
            video_codec: Some("h264".into()),
            width: Some(1920),
            height: Some(1080),
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "aac".into(),
                channels: 2,
                label: "AAC 2ch".into(),
                high_risk: false,
            }],
            ..MediaProbeInfo::default()
        };
        let plan = decide_playback_plan(
            &probe,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan.tier, PlaybackTier::DirectPlay);
        assert_eq!(plan.protocol, StreamProtocol::HttpRange);
    }

    #[test]
    fn playback_tier_explicit_serde_contract_matches_ts_union() {
        let pairs = [
            (PlaybackTier::DirectPlay, "\"direct-play\""),
            (PlaybackTier::DirectStream, "\"direct-stream\""),
            (PlaybackTier::Transcode4kHevc, "\"transcode4k-hevc\""),
            (PlaybackTier::Transcode1080pH264, "\"transcode1080p-h264\""),
        ];
        for (tier, wire) in pairs {
            assert_eq!(serde_json::to_string(&tier).unwrap(), wire);
            assert_eq!(serde_json::from_str::<PlaybackTier>(wire).unwrap(), tier);
        }
    }

    #[test]
    fn pcm_bluray_and_multichannel_pcm_do_not_bypass_to_direct_play() {
        let pcm_bluray_probe = MediaProbeInfo {
            duration_sec: 5400,
            bitrate_mbps: Some(30.0),
            video_codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "pcm_bluray".into(),
                channels: 6,
                label: "LPCM 5.1".into(),
                high_risk: true,
            }],
            ..MediaProbeInfo::default()
        };
        let plan = decide_playback_plan(
            &pcm_bluray_probe,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan.tier, PlaybackTier::DirectStream);

        // 普通双声道 pcm_s16le 匹配 lpcm 允许原画直推
        let stereo_pcm = MediaProbeInfo {
            duration_sec: 1800,
            bitrate_mbps: Some(12.0),
            video_codec: Some("h264".into()),
            width: Some(1920),
            height: Some(1080),
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "pcm_s16le".into(),
                channels: 2,
                label: "PCM 2ch".into(),
                high_risk: false,
            }],
            ..MediaProbeInfo::default()
        };
        let plan2 = decide_playback_plan(
            &stereo_pcm,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan2.tier, PlaybackTier::DirectPlay);
    }

    #[test]
    fn dv_profile5_is_not_direct_played_on_hdr10_only_tv_and_ffprobe_timeout_guards_huge_remux() {
        let mut hdr10_only_tv = mitv4_caps();
        hdr10_only_tv.supports_hdr10 = true;
        hdr10_only_tv.supports_dolby_vision = false;

        let dv5_probe = MediaProbeInfo {
            duration_sec: 6000,
            bitrate_mbps: Some(25.0),
            video_codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            is_10bit_or_hdr: true,
            is_dv_profile5: true,
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "aac".into(),
                channels: 2,
                label: "AAC".into(),
                high_risk: false,
            }],
            ..MediaProbeInfo::default()
        };
        let plan_dv = decide_playback_plan(
            &dv5_probe,
            Some(&hdr10_only_tv),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_dv.tier, PlaybackTier::Transcode4kHevc);
        assert!(!plan_dv.preserve_hdr10);

        // ffprobe 超时回退的超大原盘绝不能谎报 DirectPlay
        let timeout_probe = MediaProbeInfo {
            recommend_compat: true,
            recommend_mode: Some(MediaTranscodeMode::Compat1080p),
            recommend_reason: Some("超大原盘".into()),
            ..MediaProbeInfo::default()
        };
        let plan_to = decide_playback_plan(
            &timeout_probe,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_to.tier, PlaybackTier::Transcode1080pH264);

        // 旧 TV 空 audio_codecs 默认放行普通 AAC，不误杀
        let mut empty_audio_tv = mitv4_caps();
        empty_audio_tv.audio_codecs.clear();
        let aac_probe = MediaProbeInfo {
            duration_sec: 3600,
            bitrate_mbps: Some(12.0),
            video_codec: Some("h264".into()),
            width: Some(1920),
            height: Some(1080),
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "aac".into(),
                channels: 2,
                label: "AAC".into(),
                high_risk: false,
            }],
            ..MediaProbeInfo::default()
        };
        let plan_old = decide_playback_plan(
            &aac_probe,
            Some(&empty_audio_tv),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_old.tier, PlaybackTier::DirectPlay);
    }

    #[test]
    fn multitrack_lossless_audio_inflated_total_bitrate_prefers_direct_stream_over_reencode() {
        let probe = MediaProbeInfo {
            duration_sec: 7200,
            bitrate_mbps: Some(58.0),
            video_bitrate_mbps: Some(36.0),
            video_codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            is_10bit_or_hdr: true,
            is_hdr_pq_hlg: true,
            audio_tracks: vec![ProbedAudioTrack {
                audio_index: 0,
                codec: "aac".into(),
                channels: 2,
                label: "AAC".into(),
                high_risk: false,
            }],
            ..MediaProbeInfo::default()
        };
        let plan = decide_playback_plan(
            &probe,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan.tier, PlaybackTier::DirectStream);
    }

    #[test]
    fn portrait_4k_and_portrait_1080p_hit_zero_transcode_direct_play_and_dlna_guards_av1() {
        // 1. 用户实测场景：35.3MB · H.264 · 2160×3840 竖屏 4K · 16.6 Mbps · 无音轨 → 4K 电视直接零转码原画直推
        let portrait_4k = MediaProbeInfo {
            duration_sec: 18,
            bitrate_mbps: Some(16.6),
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv420p".into()),
            width: Some(2160),
            height: Some(3840),
            no_audio_stream: true,
            ..MediaProbeInfo::default()
        };
        let plan_p4k = decide_playback_plan(
            &portrait_4k,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_p4k.tier, PlaybackTier::DirectPlay);
        assert_eq!(plan_p4k.protocol, StreamProtocol::HttpRange);

        // 2. 手机拍摄带 90° 旋转矩阵的 3840×2160 视频（显示为 2160×3840）同样命中 Tier 0 原画直推
        let mut rotated_4k = portrait_4k.clone();
        rotated_4k.width = Some(3840);
        rotated_4k.height = Some(2160);
        rotated_4k.rotation_deg = 90;
        let plan_rot = decide_playback_plan(
            &rotated_4k,
            Some(&mitv4_caps()),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_rot.tier, PlaybackTier::DirectPlay);

        // 3. 竖屏 1080×1920 在老 1080p 电视（max_avc = 1920×1080）上亦正常命中原画直推
        let mut tv_1080 = mitv4_caps();
        tv_1080.max_avc_width = 1920;
        tv_1080.max_avc_height = 1080;
        let portrait_1080 = MediaProbeInfo {
            duration_sec: 60,
            bitrate_mbps: Some(8.0),
            video_codec: Some("h264".into()),
            width: Some(1080),
            height: Some(1920),
            ..MediaProbeInfo::default()
        };
        let plan_p1080 = decide_playback_plan(
            &portrait_1080,
            Some(&tv_1080),
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_p1080.tier, PlaybackTier::DirectPlay);

        // 4. 免装 DLNA (tv_caps = None) 遇到 AV1 或 H.264 10-bit 自动保护性切入 1080p 兼容流
        let av1_probe = MediaProbeInfo {
            duration_sec: 120,
            bitrate_mbps: Some(10.0),
            video_codec: Some("av1".into()),
            width: Some(1920),
            height: Some(1080),
            ..MediaProbeInfo::default()
        };
        let plan_dlna_av1 = decide_playback_plan(
            &av1_probe,
            None,
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_dlna_av1.tier, PlaybackTier::Transcode1080pH264);

        let h264_10bit_probe = MediaProbeInfo {
            duration_sec: 120,
            bitrate_mbps: Some(10.0),
            video_codec: Some("h264".into()),
            pix_fmt: Some("yuv420p10le".into()),
            is_10bit_or_hdr: true,
            width: Some(1920),
            height: Some(1080),
            ..MediaProbeInfo::default()
        };
        let plan_dlna_hi10 = decide_playback_plan(
            &h264_10bit_probe,
            None,
            MediaTranscodeMode::Auto,
            0,
            &full_gpu_caps(),
        );
        assert_eq!(plan_dlna_hi10.tier, PlaybackTier::Transcode1080pH264);
    }
}
