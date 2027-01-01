//! 纯 Rust 标准 188 字节 MPEG-TS 实时流复用器（H.264 Annex-B + AAC ADTS + MPEG-2 CRC32 + PCR）
//! 专用于免装 DLNA 实时屏幕投屏兜底通道（配合 transferMode.dlna.org: Streaming）

pub const TS_PACKET_SIZE: usize = 188;
const PID_PAT: u16 = 0x0000;
const PID_PMT: u16 = 0x1000;
const PID_VIDEO: u16 = 0x0100;
const PID_AUDIO: u16 = 0x0101;

/// 标准 MPEG-2 PSI CRC32（多项式 0x04C11DB7，初值 0xFFFFFFFF，无取反）
fn mpeg2_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

pub struct LiveTsMuxer {
    cc_pat: u8,
    cc_pmt: u8,
    cc_video: u8,
    cc_audio: u8,
}

impl Default for LiveTsMuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTsMuxer {
    pub fn new() -> Self {
        Self {
            cc_pat: 0,
            cc_pmt: 0,
            cc_video: 0,
            cc_audio: 0,
        }
    }

    /// 输出 PAT + PMT（每逢关键帧刷新一次，确保电视任意时刻切入都能秒解）
    pub fn write_pat_pmt(&mut self, out: &mut Vec<u8>) {
        // === PAT ===
        let mut pat_sec = vec![
            0x00,       // table_id = PAT
            0xB0, 0x0D, // section_syntax_indicator=1, length=13
            0x00, 0x01, // transport_stream_id = 1
            0xC1,       // version=0, current_next=1
            0x00, 0x00, // section_number, last_section_number
            0x00, 0x01, // program_number = 1
            (0xE0 | ((PID_PMT >> 8) as u8)),
            (PID_PMT & 0xFF) as u8,
        ];
        let crc = mpeg2_crc32(&pat_sec);
        pat_sec.extend_from_slice(&crc.to_be_bytes());
        self.write_psi_packet(PID_PAT, &pat_sec, self.cc_pat, out);
        self.cc_pat = (self.cc_pat + 1) & 0x0F;

        // === PMT（视频 H.264 0x1B + 音频 AAC ADTS 0x0F）===
        let mut pmt_sec = vec![
            0x02,       // table_id = PMT
            0xB0, 0x17, // section_length = 23 (9 header + 5 video + 5 audio + 4 crc)
            0x00, 0x01, // program_number = 1
            0xC1,       // version=0, current_next=1
            0x00, 0x00,
            (0xE0 | ((PID_VIDEO >> 8) as u8)),
            (PID_VIDEO & 0xFF) as u8, // PCR_PID = PID_VIDEO
            0xF0, 0x00, // program_info_length = 0
            // Video stream: H.264 (0x1B)
            0x1B,
            (0xE0 | ((PID_VIDEO >> 8) as u8)),
            (PID_VIDEO & 0xFF) as u8,
            0xF0, 0x00,
            // Audio stream: AAC ADTS (0x0F)
            0x0F,
            (0xE0 | ((PID_AUDIO >> 8) as u8)),
            (PID_AUDIO & 0xFF) as u8,
            0xF0, 0x00,
        ];
        let crc = mpeg2_crc32(&pmt_sec);
        pmt_sec.extend_from_slice(&crc.to_be_bytes());
        self.write_psi_packet(PID_PMT, &pmt_sec, self.cc_pmt, out);
        self.cc_pmt = (self.cc_pmt + 1) & 0x0F;
    }

    fn write_psi_packet(&self, pid: u16, section: &[u8], cc: u8, out: &mut Vec<u8>) {
        let mut pkt = [0xFFu8; TS_PACKET_SIZE];
        pkt[0] = 0x47;
        pkt[1] = 0x40 | ((pid >> 8) as u8 & 0x1F); // payload_unit_start_indicator = 1
        pkt[2] = (pid & 0xFF) as u8;
        pkt[3] = 0x10 | (cc & 0x0F); // payload only
        pkt[4] = 0x00; // pointer_field = 0
        let copy_len = section.len().min(TS_PACKET_SIZE - 5);
        pkt[5..5 + copy_len].copy_from_slice(&section[..copy_len]);
        out.extend_from_slice(&pkt);
    }

    /// 封装一帧 H.264 Annex-B 视频帧为 MPEG-TS 分片（关键帧前自动插入 PAT/PMT 与随机访问标志 + PCR）
    pub fn mux_video_h264(&mut self, annexb: &[u8], pts_us: u64, is_keyframe: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(annexb.len() + 1024);
        if is_keyframe {
            self.write_pat_pmt(&mut out);
        }

        // H.264 over MPEG-TS 建议以 AUD (00 00 00 01 09 F0) 起头提升广电/电视硬解兼容性
        let has_aud = annexb.len() >= 5
            && annexb[0] == 0
            && annexb[1] == 0
            && ((annexb[2] == 0 && annexb[3] == 1 && (annexb[4] & 0x1F) == 9)
                || (annexb[2] == 1 && (annexb[3] & 0x1F) == 9));

        let mut payload = Vec::with_capacity(annexb.len() + 6);
        if !has_aud {
            payload.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x09, 0xF0]);
        }
        payload.extend_from_slice(annexb);

        let pts_90k = (pts_us.saturating_mul(9) / 100) & 0x1_FFFF_FFFF;
        let pes = build_pes_packet(0xE0, pts_90k, &payload, true);
        let cc = self.cc_video;
        let next_cc = write_pes_as_ts(PID_VIDEO, &pes, Some(pts_90k), is_keyframe, cc, &mut out);
        self.cc_video = next_cc;
        out
    }

    /// 封装一帧带 7 字节 ADTS 头的 AAC 音频为 MPEG-TS 分片
    pub fn mux_audio_adts(&mut self, adts_frame: &[u8], pts_us: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(adts_frame.len() + 256);
        let pts_90k = (pts_us.saturating_mul(9) / 100) & 0x1_FFFF_FFFF;
        let pes = build_pes_packet(0xC0, pts_90k, adts_frame, false);
        let cc = self.cc_audio;
        let next_cc = write_pes_as_ts(PID_AUDIO, &pes, None, false, cc, &mut out);
        self.cc_audio = next_cc;
        out
    }
}

fn encode_pts_5bytes(pts_90k: u64) -> [u8; 5] {
    let p = pts_90k & 0x1_FFFF_FFFF;
    [
        0x21 | ((((p >> 30) & 0x07) as u8) << 1),
        ((p >> 22) & 0xFF) as u8,
        0x01 | ((((p >> 15) & 0x7F) as u8) << 1),
        ((p >> 7) & 0xFF) as u8,
        0x01 | (((p & 0x7F) as u8) << 1),
    ]
}

fn build_pes_packet(stream_id: u8, pts_90k: u64, payload: &[u8], unbounded_video: bool) -> Vec<u8> {
    let pes_len: u16 = if unbounded_video {
        0 // MPEG-TS 视频 PES 允许 0（不限长度）
    } else {
        (8 + payload.len()).min(u16::MAX as usize) as u16
    };
    let mut pes = Vec::with_capacity(14 + payload.len());
    pes.extend_from_slice(&[0x00, 0x00, 0x01, stream_id]);
    pes.extend_from_slice(&pes_len.to_be_bytes());
    pes.extend_from_slice(&[0x80, 0x80, 0x05]); // PTS only, header_data_len = 5
    pes.extend_from_slice(&encode_pts_5bytes(pts_90k));
    pes.extend_from_slice(payload);
    pes
}

fn write_pes_as_ts(
    pid: u16,
    pes: &[u8],
    pcr_90k: Option<u64>,
    random_access: bool,
    mut cc: u8,
    out: &mut Vec<u8>,
) -> u8 {
    let mut offset = 0usize;
    let mut first = true;

    while offset < pes.len() {
        let mut pkt = [0xFFu8; TS_PACKET_SIZE];
        pkt[0] = 0x47;
        pkt[1] = (if first { 0x40 } else { 0x00 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;

        let remaining = pes.len() - offset;
        let need_pcr = first && pcr_90k.is_some();

        if need_pcr {
            let pcr = pcr_90k.unwrap() & 0x1_FFFF_FFFF;
            // adaptation field: 1(len) + 1(flags) + 6(PCR) = 8 bytes => 最多 176 字节 payload
            let max_payload = TS_PACKET_SIZE - 4 - 8;
            let take = remaining.min(max_payload);
            let stuff = max_payload - take;
            let af_len = 7 + stuff; // 不含 af_len 本身
            pkt[3] = 0x30 | (cc & 0x0F); // adaptation + payload
            pkt[4] = af_len as u8;
            pkt[5] = 0x10 | if random_access { 0x40 } else { 0x00 }; // PCR_flag (+ RAI)
            pkt[6] = ((pcr >> 25) & 0xFF) as u8;
            pkt[7] = ((pcr >> 17) & 0xFF) as u8;
            pkt[8] = ((pcr >> 9) & 0xFF) as u8;
            pkt[9] = ((pcr >> 1) & 0xFF) as u8;
            pkt[10] = (((pcr & 0x01) as u8) << 7) | 0x7E;
            pkt[11] = 0x00;
            let p_start = 4 + 1 + af_len;
            pkt[p_start..p_start + take].copy_from_slice(&pes[offset..offset + take]);
            offset += take;
        } else if remaining < TS_PACKET_SIZE - 4 {
            // 尾包不足 184 字节：用 adaptation field 填充对齐 188 字节
            let pad_total = (TS_PACKET_SIZE - 4) - remaining;
            pkt[3] = 0x30 | (cc & 0x0F);
            pkt[4] = (pad_total - 1) as u8;
            if pad_total >= 2 {
                pkt[5] = 0x00;
            }
            let p_start = 4 + pad_total;
            pkt[p_start..p_start + remaining].copy_from_slice(&pes[offset..offset + remaining]);
            offset += remaining;
        } else {
            pkt[3] = 0x10 | (cc & 0x0F);
            let take = TS_PACKET_SIZE - 4;
            pkt[4..TS_PACKET_SIZE].copy_from_slice(&pes[offset..offset + take]);
            offset += take;
        }

        out.extend_from_slice(&pkt);
        cc = (cc + 1) & 0x0F;
        first = false;
    }
    cc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muxes_valid_188_byte_aligned_ts_packets_with_sync_bytes() {
        let mut muxer = LiveTsMuxer::new();
        let fake_idr = vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0x99, 0x11];
        let ts_v = muxer.mux_video_h264(&fake_idr, 1_000_000, true);
        let (chunks, rem) = ts_v.as_chunks::<TS_PACKET_SIZE>();
        assert!(rem.is_empty());
        // 至少包含 PAT + PMT + 1 个视频包
        assert!(chunks.len() >= 3);
        for chunk in chunks {
            assert_eq!(chunk[0], 0x47, "每个 TS 包必须以 0x47 同步字节开头");
        }

        let fake_adts = vec![0xFF, 0xF1, 0x4C, 0x80, 0x02, 0x1F, 0xFC, 0xAA, 0xBB];
        let ts_a = muxer.mux_audio_adts(&fake_adts, 1_000_000);
        let (a_chunks, a_rem) = ts_a.as_chunks::<TS_PACKET_SIZE>();
        assert!(a_rem.is_empty());
        assert!(!a_chunks.is_empty() && a_chunks[0][0] == 0x47);
    }
}
