//! 统一音视频编码输出包、H.264/HEVC 双栈画质档位映射与比特流工具（Annex-B / AVCC / ADTS / ASC / LPCM）

use heyosync_core::QualityPreset;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("当前平台不支持 Windows Media Foundation 编码")]
    Unsupported,
    #[error("编码器初始化失败: {0}")]
    Init(String),
    #[error("编码帧处理失败: {0}")]
    Encode(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodecKind {
    #[default]
    H264,
    Hevc,
}

impl VideoCodecKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodedKind {
    VideoH264,
    VideoHevc,
    AudioAac,
    AudioPcmS16Le,
}

impl EncodedKind {
    pub fn is_video(self) -> bool {
        matches!(self, Self::VideoH264 | Self::VideoHevc)
    }
}

/// 统一编码输出数据包，供原生 TV（HEVC/H.264 + LPCM/AAC）、网页 WebSocket-fMP4 及 DLNA 实时 MPEG-TS 零重编广播
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub kind: EncodedKind,
    pub pts_us: u64,
    pub duration_us: u64,
    pub is_keyframe: bool,
    /// 视频为 H.264/HEVC Annex-B；音频为 Raw AAC-LC 帧或 48kHz Stereo S16LE LPCM
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct VideoCodecConfig {
    pub codec: VideoCodecKind,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub vps: Option<Vec<u8>>,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

impl VideoCodecConfig {
    /// 生成 RFC 6381 浏览器 MSE `codecs="avc1.PPCCLL"` 字符串
    pub fn avc1_codec_string(&self) -> String {
        if self.sps.len() >= 4 {
            format!(
                "avc1.{:02X}{:02X}{:02X}",
                self.sps[1], self.sps[2], self.sps[3]
            )
        } else {
            "avc1.42E01F".to_string()
        }
    }

    /// 导出带 4 字节起始码的完整 Annex-B 参数集（H.264 为 SPS+PPS，HEVC 为 VPS+SPS+PPS）
    pub fn annexb_config_bytes(&self) -> Vec<u8> {
        match self.codec {
            VideoCodecKind::H264 => build_annexb_sps_pps(&self.sps, &self.pps),
            VideoCodecKind::Hevc => {
                build_annexb_vps_sps_pps(self.vps.as_deref(), &self.sps, &self.pps)
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioCodecConfig {
    pub sample_rate: u32,
    pub channels: u16,
    /// ISO 14496-3 AudioSpecificConfig（48kHz Stereo AAC-LC 为 [0x11, 0x90]）
    pub asc: Vec<u8>,
}

impl AudioCodecConfig {
    pub fn aac_lc_48k_stereo() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            asc: build_aac_lc_asc(48_000, 2),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct VideoEncodeProfile {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub gop_frames: u32,
}

/// 根据捕获源原生分辨率、画质预设、编码标准（H.264 / HEVC）及目标电视硬解上限计算最优规格：
/// - `HEVC` 模式下：利用 64x64 CTU 与 SAO 环路滤波，在同等甚至更高文字锐度下**节省约 40% 局域网带宽**，并正式解锁 **原生 3840x2160@60fps**！
/// - `H.264` 模式下：保持 100% 老款 Android 5.0+ 电视、网页 MSE 与 DLNA 全兼容。
pub fn negotiate_encode_profile_for_codec(
    preset: QualityPreset,
    src_w: u32,
    src_h: u32,
    codec: VideoCodecKind,
    tv_max_w: Option<u32>,
    tv_max_h: Option<u32>,
    tv_max_blocks_per_sec: Option<u64>,
) -> VideoEncodeProfile {
    let max_w = tv_max_w.unwrap_or(3840).clamp(1280, 3840);
    let max_h = tv_max_h.unwrap_or(2160).clamp(720, 2160);
    let default_blocks = if codec == VideoCodecKind::Hevc {
        1_944_000 // HEVC Main 5.1 原生支持 4K@60fps (3840x2160@60 = 1,944,000 16x16 等效块/秒)
    } else {
        972_000
    };
    let max_bps_blocks = tv_max_blocks_per_sec.unwrap_or(default_blocks).max(244_800);

    let clean_sw = (src_w.max(640)) & !1;
    let clean_sh = (src_h.max(360)) & !1;
    let is_hevc = codec == VideoCodecKind::Hevc;

    match preset {
        QualityPreset::LowBandwidth => {
            let (w, h) = fit_within_even(clean_sw, clean_sh, 1280.min(max_w), 720.min(max_h));
            VideoEncodeProfile {
                width: w,
                height: h,
                fps: 30,
                bitrate_bps: if is_hevc { 3_200_000 } else { 5_000_000 },
                gop_frames: 60,
            }
        }
        QualityPreset::Presentation => {
            let (mut w, mut h) = fit_within_even(clean_sw, clean_sh, max_w, max_h);
            let fps = 30u32;
            while macroblocks_per_sec(w, h, fps) > max_bps_blocks && w > 1280 {
                let (nw, nh) = fit_within_even(w, h, (w * 3 / 4).max(1280), (h * 3 / 4).max(720));
                w = nw;
                h = nh;
            }
            let pixels = (w as u64) * (h as u64);
            let bitrate_bps = if pixels >= 3840 * 2000 {
                if is_hevc { 18_000_000 } else { 30_000_000 }
            } else if pixels >= 2400 * 1300 {
                if is_hevc { 13_000_000 } else { 22_000_000 }
            } else if is_hevc {
                8_500_000
            } else {
                14_000_000
            };
            VideoEncodeProfile {
                width: w,
                height: h,
                fps,
                bitrate_bps,
                gop_frames: fps * 2,
            }
        }
        QualityPreset::Cinema => {
            // HEVC 允许冲击原生 3840x2160@60fps；H.264 封顶 2560x1440@60fps
            let cap_w = if is_hevc { 3840.min(max_w) } else { 2560.min(max_w) };
            let cap_h = if is_hevc { 2160.min(max_h) } else { 1440.min(max_h) };
            let (mut w, mut h) = fit_within_even(clean_sw, clean_sh, cap_w, cap_h);
            let mut fps = 60u32;
            if macroblocks_per_sec(w, h, fps) > max_bps_blocks {
                let (w2k, h2k) = fit_within_even(clean_sw, clean_sh, 2560.min(max_w), 1440.min(max_h));
                if macroblocks_per_sec(w2k, h2k, 60) <= max_bps_blocks {
                    w = w2k;
                    h = h2k;
                } else {
                    let (w1080, h1080) =
                        fit_within_even(clean_sw, clean_sh, 1920.min(max_w), 1080.min(max_h));
                    if macroblocks_per_sec(w1080, h1080, 60) <= max_bps_blocks {
                        w = w1080;
                        h = h1080;
                    } else {
                        w = w1080;
                        h = h1080;
                        fps = 30;
                    }
                }
            }
            let pixels = (w as u64) * (h as u64);
            let bitrate_bps = if pixels >= 3840 * 2000 {
                // 4K@60fps HEVC 超清丝滑档：24 Mbps 即可达到 H.264 42 Mbps 等效画质
                if is_hevc { 24_000_000 } else { 34_000_000 }
            } else if pixels >= 2400 * 1300 {
                if is_hevc { 16_000_000 } else { 26_000_000 }
            } else if fps >= 60 {
                if is_hevc { 11_000_000 } else { 18_000_000 }
            } else if is_hevc {
                8_500_000
            } else {
                14_000_000
            };
            VideoEncodeProfile {
                width: w,
                height: h,
                fps,
                bitrate_bps,
                gop_frames: fps * 2,
            }
        }
    }
}

/// H.264 默认兼容协商入口
pub fn negotiate_encode_profile(
    preset: QualityPreset,
    src_w: u32,
    src_h: u32,
    tv_max_w: Option<u32>,
    tv_max_h: Option<u32>,
    tv_max_blocks_per_sec: Option<u64>,
) -> VideoEncodeProfile {
    negotiate_encode_profile_for_codec(
        preset,
        src_w,
        src_h,
        VideoCodecKind::H264,
        tv_max_w,
        tv_max_h,
        tv_max_blocks_per_sec,
    )
}

fn fit_within_even(sw: u32, sh: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if sw <= max_w && sh <= max_h {
        return ((sw & !1).max(2), (sh & !1).max(2));
    }
    let scale = (max_w as f64 / sw as f64).min(max_h as f64 / sh as f64);
    let w = (((sw as f64 * scale).round() as u32).max(2)) & !1;
    let h = (((sh as f64 * scale).round() as u32).max(2)) & !1;
    (w, h)
}

fn macroblocks_per_sec(w: u32, h: u32, fps: u32) -> u64 {
    let mb_w = (w as u64).div_ceil(16);
    let mb_h = (h as u64).div_ceil(16);
    mb_w * mb_h * (fps as u64)
}

/// 将场景化画质预设映射为默认 1080p 基准编码参数（无源尺寸时的兼容入口）
pub fn profile_for_preset(preset: QualityPreset) -> VideoEncodeProfile {
    negotiate_encode_profile(preset, 1920, 1080, Some(1920), Some(1080), Some(489_600))
}

/// 按起始码（00 00 01 / 00 00 00 01）拆分 Annex-B 码流为裸 NAL 单元列表（H.264 与 HEVC 通用）
pub fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            } else if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }

    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (pos, sc_len) = starts[idx];
        let body_start = pos + sc_len;
        let body_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if body_start < body_end {
            nals.push(&data[body_start..body_end]);
        }
    }
    nals
}

/// 组装标准 H.264 Annex-B 纯配置帧（`00 00 00 01 <SPS> 00 00 00 01 <PPS>`）
pub fn build_annexb_sps_pps(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(sps.len() + pps.len() + 8);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(sps);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(pps);
    out
}

/// 组装标准 H.265/HEVC Annex-B 纯配置帧（`00 00 00 01 <VPS> 00 00 00 01 <SPS> 00 00 00 01 <PPS>`）
pub fn build_annexb_vps_sps_pps(vps: Option<&[u8]>, sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let vps_len = vps.map_or(0, |v| v.len() + 4);
    let mut out = Vec::with_capacity(vps_len + sps.len() + pps.len() + 8);
    if let Some(v) = vps {
        if !v.is_empty() {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(v);
        }
    }
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(sps);
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(pps);
    out
}

/// 规范化 H.264 IDR 关键帧：剥离帧内可能残缺/零散的 SPS(7)/PPS(8)，统一前置唯一一套完整的 `SPS + PPS`，
/// 彻底杜绝半内联关键帧中出现双份 SPS 或双份 PPS。
pub fn normalize_h264_idr_annexb(data: &[u8], sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = build_annexb_sps_pps(sps, pps);
    out.reserve(data.len());
    for nal in split_annexb_nals(data) {
        if nal.is_empty() {
            continue;
        }
        let nal_type = nal[0] & 0x1F;
        if nal_type == 7 || nal_type == 8 {
            continue;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// 规范化 H.265/HEVC IRAP 关键帧：剥离帧内可能残缺/零散的 VPS(32)/SPS(33)/PPS(34)，统一前置唯一一套完整的 `VPS + SPS + PPS`。
pub fn normalize_hevc_irap_annexb(
    data: &[u8],
    vps: Option<&[u8]>,
    sps: &[u8],
    pps: &[u8],
) -> Vec<u8> {
    let mut out = build_annexb_vps_sps_pps(vps, sps, pps);
    out.reserve(data.len());
    for nal in split_annexb_nals(data) {
        if nal.is_empty() {
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3F;
        if nal_type == 32 || nal_type == 33 || nal_type == 34 {
            continue;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    out
}

/// 从 H.264 Annex-B 帧中提取 SPS (type=7)、PPS (type=8) 以及是否含 IDR 关键帧 (type=5)
pub fn inspect_h264_annexb(data: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>, bool) {
    let mut sps = None;
    let mut pps = None;
    let mut is_idr = false;
    for nal in split_annexb_nals(data) {
        if nal.is_empty() {
            continue;
        }
        match nal[0] & 0x1F {
            7 => sps = Some(nal.to_vec()),
            8 => pps = Some(nal.to_vec()),
            5 => is_idr = true,
            _ => {}
        }
    }
    (sps, pps, is_idr)
}

pub type HevcAnnexBInspection = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>, bool);

/// 从 H.265/HEVC Annex-B 帧中提取 VPS (32)、SPS (33)、PPS (34) 以及是否含 IRAP 关键帧 (19/20/21)
pub fn inspect_hevc_annexb(data: &[u8]) -> HevcAnnexBInspection {
    let mut vps = None;
    let mut sps = None;
    let mut pps = None;
    let mut is_irap = false;
    for nal in split_annexb_nals(data) {
        if nal.is_empty() {
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3F;
        match nal_type {
            32 => vps = Some(nal.to_vec()),
            33 => sps = Some(nal.to_vec()),
            34 => pps = Some(nal.to_vec()),
            19..=21 => is_irap = true, // IDR_W_RADL (19), IDR_N_LP (20), CRA_NUT (21)
            _ => {}
        }
    }
    (vps, sps, pps, is_irap)
}

/// 将 H.264 Annex-B 转换为 ISO BMFF / fMP4 所需的 4 字节长度前缀 AVCC 样本（剔除内联 SPS/PPS/AUD 避免部分 MSE 警告）
pub fn annexb_to_avcc_sample(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in split_annexb_nals(data) {
        if nal.is_empty() {
            continue;
        }
        let nal_type = nal[0] & 0x1F;
        // 跳过 AUD(9) 及已写入 avcC 的 SPS(7)/PPS(8)
        if nal_type == 7 || nal_type == 8 || nal_type == 9 {
            continue;
        }
        let len = nal.len() as u32;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// 生成标准 2 字节 ISO 14496-3 AudioSpecificConfig（AAC-LC, objectType=2）
pub fn build_aac_lc_asc(sample_rate: u32, channels: u16) -> Vec<u8> {
    let freq_idx: u16 = match sample_rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        _ => 3,
    };
    let obj_type: u16 = 2; // AAC-LC
    let ch = channels.min(7);
    let bits: u16 = (obj_type << 11) | (freq_idx << 7) | (ch << 3);
    vec![(bits >> 8) as u8, (bits & 0xFF) as u8]
}

/// 为 Raw AAC-LC 帧包裹 7 字节 ADTS 头（供 MPEG-TS 与原生 TV 接收端使用）
pub fn wrap_aac_adts(raw_aac: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let freq_idx: u8 = match sample_rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        _ => 3,
    };
    let profile: u8 = 1; // AAC-LC (objectType - 1)
    let ch = (channels.min(7)) as u8;
    // ADTS aac_frame_length 为 13-bit（上限 8191 字节），超长负载做安全截断防头位溢出
    let safe_payload = &raw_aac[..raw_aac.len().min(8191 - 7)];
    let frame_len = (safe_payload.len() + 7) as u16;

    let mut hdr = [0u8; 7];
    hdr[0] = 0xFF;
    hdr[1] = 0xF1; // MPEG-4, Layer 0, no CRC
    hdr[2] = (profile << 6) | (freq_idx << 2) | ((ch >> 2) & 0x01);
    hdr[3] = ((ch & 0x03) << 6) | (((frame_len >> 11) & 0x03) as u8);
    hdr[4] = ((frame_len >> 3) & 0xFF) as u8;
    hdr[5] = (((frame_len & 0x07) as u8) << 5) | 0x1F;
    hdr[6] = 0xFC;

    let mut out = Vec::with_capacity(safe_payload.len() + 7);
    out.extend_from_slice(&hdr);
    out.extend_from_slice(safe_payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_annexb_sps_pps_idr_and_converts_to_avcc() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28]); // SPS
        frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]); // PPS
        frame.extend_from_slice(&[0, 0, 1, 0x65, 0x88, 0x84, 0x21]); // IDR

        let (sps, pps, is_idr) = inspect_h264_annexb(&frame);
        assert_eq!(sps.unwrap(), vec![0x67, 0x64, 0x00, 0x28]);
        assert_eq!(pps.unwrap(), vec![0x68, 0xEE, 0x3C, 0x80]);
        assert!(is_idr);

        let avcc = annexb_to_avcc_sample(&frame);
        assert_eq!(avcc, vec![0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]);
    }

    #[test]
    fn parses_hevc_vps_sps_pps_idr_and_negotiates_4k60_with_40pct_bandwidth_saving() {
        let mut frame = Vec::new();
        frame.extend_from_slice(&[0, 0, 0, 1, 32 << 1, 0x01, 0xAA]); // VPS (32)
        frame.extend_from_slice(&[0, 0, 0, 1, 33 << 1, 0x01, 0xBB]); // SPS (33)
        frame.extend_from_slice(&[0, 0, 0, 1, 34 << 1, 0x01, 0xCC]); // PPS (34)
        frame.extend_from_slice(&[0, 0, 0, 1, 19 << 1, 0x01, 0x99]); // IDR_W_RADL (19)

        let (vps, sps, pps, is_irap) = inspect_hevc_annexb(&frame);
        assert_eq!(vps.as_deref(), Some(&[32 << 1, 0x01, 0xAA][..]));
        assert_eq!(sps.as_deref(), Some(&[33 << 1, 0x01, 0xBB][..]));
        assert_eq!(pps.as_deref(), Some(&[34 << 1, 0x01, 0xCC][..]));
        assert!(is_irap);

        let h264_2k60 = negotiate_encode_profile_for_codec(
            QualityPreset::Cinema,
            2560,
            1440,
            VideoCodecKind::H264,
            Some(3840),
            Some(2160),
            Some(972_000),
        );
        let hevc_2k60 = negotiate_encode_profile_for_codec(
            QualityPreset::Cinema,
            2560,
            1440,
            VideoCodecKind::Hevc,
            Some(3840),
            Some(2160),
            Some(1_944_000),
        );
        assert!(
            hevc_2k60.bitrate_bps < (h264_2k60.bitrate_bps * 65 / 100),
            "HEVC 2K@60 应比 H.264 节省约 38%+ 码率"
        );

        let hevc_4k60 = negotiate_encode_profile_for_codec(
            QualityPreset::Cinema,
            3840,
            2160,
            VideoCodecKind::Hevc,
            Some(3840),
            Some(2160),
            Some(1_944_000),
        );
        assert_eq!((hevc_4k60.width, hevc_4k60.height, hevc_4k60.fps), (3840, 2160, 60));
    }

    #[test]
    fn builds_valid_aac_lc_48k_asc_and_adts() {
        let asc = build_aac_lc_asc(48_000, 2);
        assert_eq!(asc, vec![0x11, 0x90]);

        let raw = vec![0xAA; 120];
        let adts = wrap_aac_adts(&raw, 48_000, 2);
        assert_eq!(adts.len(), 127);
        assert_eq!(adts[0], 0xFF);
        assert_eq!(adts[1], 0xF1);
    }

    #[test]
    fn normalizes_partial_inline_parameter_sets_without_duplicates() {
        // 模拟仅带 SPS 但缺 PPS 的半内联 H.264 IDR 关键帧
        let sps = vec![0x67, 0x64, 0x00, 0x28];
        let pps = vec![0x68, 0xEE, 0x3C, 0x80];
        let mut partial_h264 = Vec::new();
        partial_h264.extend_from_slice(&[0, 0, 0, 1]);
        partial_h264.extend_from_slice(&sps);
        partial_h264.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21]);

        let norm_h264 = normalize_h264_idr_annexb(&partial_h264, &sps, &pps);
        let nals = split_annexb_nals(&norm_h264);
        assert_eq!(nals.iter().filter(|n| (n[0] & 0x1F) == 7).count(), 1);
        assert_eq!(nals.iter().filter(|n| (n[0] & 0x1F) == 8).count(), 1);
        assert_eq!(nals.iter().filter(|n| (n[0] & 0x1F) == 5).count(), 1);

        // 模拟仅带 SPS+PPS 但缺 VPS 的半内联 HEVC IRAP 关键帧
        let vps = vec![32 << 1, 0x01, 0xAA];
        let hevc_sps = vec![33 << 1, 0x01, 0xBB];
        let hevc_pps = vec![34 << 1, 0x01, 0xCC];
        let mut partial_hevc = Vec::new();
        partial_hevc.extend_from_slice(&[0, 0, 0, 1]);
        partial_hevc.extend_from_slice(&hevc_sps);
        partial_hevc.extend_from_slice(&[0, 0, 0, 1]);
        partial_hevc.extend_from_slice(&hevc_pps);
        partial_hevc.extend_from_slice(&[0, 0, 0, 1, 19 << 1, 0x01, 0x99]);

        let norm_hevc =
            normalize_hevc_irap_annexb(&partial_hevc, Some(&vps), &hevc_sps, &hevc_pps);
        let hnals = split_annexb_nals(&norm_hevc);
        assert_eq!(hnals.iter().filter(|n| ((n[0] >> 1) & 0x3F) == 32).count(), 1);
        assert_eq!(hnals.iter().filter(|n| ((n[0] >> 1) & 0x3F) == 33).count(), 1);
        assert_eq!(hnals.iter().filter(|n| ((n[0] >> 1) & 0x3F) == 34).count(), 1);
        assert_eq!(hnals.iter().filter(|n| ((n[0] >> 1) & 0x3F) == 19).count(), 1);
    }
}
