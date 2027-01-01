//! 纯 Rust 标准 ISO BMFF 实时 fMP4 封装器（ftyp + moov 初始化段 & 低延迟单帧 moof + mdat 分片）
//! 严格兼容现代浏览器 MediaSource Extensions (MSE) `video/mp4; codecs="avc1.xxxxxx, mp4a.40.2"`

use heyosync_codec::{annexb_to_avcc_sample, AudioCodecConfig, EncodedKind, EncodedPacket, VideoCodecConfig};

pub const VIDEO_TRACK_ID: u32 = 1;
pub const AUDIO_TRACK_ID: u32 = 2;
/// 统一采用 90 kHz 视频时钟刻度、48 kHz 音频时钟刻度（与标准播放器完全对齐）
pub const VIDEO_TIMESCALE: u32 = 90_000;
pub const AUDIO_TIMESCALE: u32 = 48_000;

fn write_box(out: &mut Vec<u8>, tag: &[u8; 4], payload: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(tag);
    payload(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn write_full_box(
    out: &mut Vec<u8>,
    tag: &[u8; 4],
    version: u8,
    flags: u32,
    payload: impl FnOnce(&mut Vec<u8>),
) {
    write_box(out, tag, |buf| {
        buf.push(version);
        buf.push(((flags >> 16) & 0xFF) as u8);
        buf.push(((flags >> 8) & 0xFF) as u8);
        buf.push((flags & 0xFF) as u8);
        payload(buf);
    });
}

/// 生成 MSE 直播初始化分片（ftyp + moov）
pub fn build_init_segment(
    video: &VideoCodecConfig,
    audio: Option<&AudioCodecConfig>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(1024);

    // ftyp
    write_box(&mut out, b"ftyp", |b| {
        b.extend_from_slice(b"iso5"); // major_brand
        b.extend_from_slice(&512u32.to_be_bytes());
        b.extend_from_slice(b"iso5");
        b.extend_from_slice(b"iso6");
        b.extend_from_slice(b"mp41");
    });

    // moov
    write_box(&mut out, b"moov", |moov| {
        // mvhd (version 0)
        write_full_box(moov, b"mvhd", 0, 0, |b| {
            b.extend_from_slice(&0u32.to_be_bytes()); // creation_time
            b.extend_from_slice(&0u32.to_be_bytes()); // modification_time
            b.extend_from_slice(&1000u32.to_be_bytes()); // timescale
            b.extend_from_slice(&0u32.to_be_bytes()); // duration (live = 0)
            b.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
            b.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
            b.extend_from_slice(&[0u8; 10]); // reserved
            // 3x3 unity matrix
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b.extend_from_slice(&[0u8; 24]); // pre_defined
            let next_id: u32 = if audio.is_some() { 3 } else { 2 };
            b.extend_from_slice(&next_id.to_be_bytes());
        });

        write_video_trak(moov, video);
        if let Some(a) = audio {
            write_audio_trak(moov, a);
        }

        // mvex（告诉 MSE 这是分段直播 fMP4）
        write_box(moov, b"mvex", |mvex| {
            write_trex(mvex, VIDEO_TRACK_ID);
            if audio.is_some() {
                write_trex(mvex, AUDIO_TRACK_ID);
            }
        });
    });

    out
}

fn write_trex(out: &mut Vec<u8>, track_id: u32) {
    write_full_box(out, b"trex", 0, 0, |b| {
        b.extend_from_slice(&track_id.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
        b.extend_from_slice(&0u32.to_be_bytes()); // default_sample_duration
        b.extend_from_slice(&0u32.to_be_bytes()); // default_sample_size
        b.extend_from_slice(&0u32.to_be_bytes()); // default_sample_flags
    });
}

fn write_video_trak(moov: &mut Vec<u8>, cfg: &VideoCodecConfig) {
    write_box(moov, b"trak", |trak| {
        // tkhd (flags=3: enabled + in_movie)
        write_full_box(trak, b"tkhd", 0, 0x03, |b| {
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&VIDEO_TRACK_ID.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes()); // reserved
            b.extend_from_slice(&0u32.to_be_bytes()); // duration
            b.extend_from_slice(&[0u8; 8]); // reserved
            b.extend_from_slice(&0u16.to_be_bytes()); // layer
            b.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
            b.extend_from_slice(&0u16.to_be_bytes()); // volume (0 for video)
            b.extend_from_slice(&0u16.to_be_bytes()); // reserved
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b.extend_from_slice(&((cfg.width << 16).to_be_bytes()));
            b.extend_from_slice(&((cfg.height << 16).to_be_bytes()));
        });

        write_box(trak, b"mdia", |mdia| {
            write_full_box(mdia, b"mdhd", 0, 0, |b| {
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(&VIDEO_TIMESCALE.to_be_bytes());
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(&0x55C4u16.to_be_bytes()); // language: und
                b.extend_from_slice(&0u16.to_be_bytes());
            });
            write_full_box(mdia, b"hdlr", 0, 0, |b| {
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(b"vide");
                b.extend_from_slice(&[0u8; 12]);
                b.extend_from_slice(b"VideoHandler\0");
            });
            write_box(mdia, b"minf", |minf| {
                write_full_box(minf, b"vmhd", 0, 1, |b| {
                    b.extend_from_slice(&[0u8; 8]);
                });
                write_dinf(minf);
                write_box(minf, b"stbl", |stbl| {
                    write_full_box(stbl, b"stsd", 0, 0, |b| {
                        b.extend_from_slice(&1u32.to_be_bytes()); // entry_count
                        write_box(b, b"avc1", |avc1| {
                            avc1.extend_from_slice(&[0u8; 6]);
                            avc1.extend_from_slice(&1u16.to_be_bytes()); // data_ref_idx
                            avc1.extend_from_slice(&[0u8; 16]);
                            avc1.extend_from_slice(&(cfg.width as u16).to_be_bytes());
                            avc1.extend_from_slice(&(cfg.height as u16).to_be_bytes());
                            avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi
                            avc1.extend_from_slice(&0x0048_0000u32.to_be_bytes());
                            avc1.extend_from_slice(&0u32.to_be_bytes());
                            avc1.extend_from_slice(&1u16.to_be_bytes()); // frame_count
                            avc1.extend_from_slice(&[0u8; 32]); // compressorname
                            avc1.extend_from_slice(&0x0018u16.to_be_bytes()); // depth = 24
                            avc1.extend_from_slice(&0xFFFFu16.to_be_bytes()); // pre_defined = -1
                            write_box(avc1, b"avcC", |avcc| {
                                let profile = cfg.sps.get(1).copied().unwrap_or(0x4D);
                                let compat = cfg.sps.get(2).copied().unwrap_or(0x40);
                                let level = cfg.sps.get(3).copied().unwrap_or(0x28);
                                avcc.extend_from_slice(&[1, profile, compat, level, 0xFF, 0xE1]);
                                avcc.extend_from_slice(&(cfg.sps.len() as u16).to_be_bytes());
                                avcc.extend_from_slice(&cfg.sps);
                                avcc.push(1); // numOfPictureParameterSets
                                avcc.extend_from_slice(&(cfg.pps.len() as u16).to_be_bytes());
                                avcc.extend_from_slice(&cfg.pps);
                            });
                        });
                    });
                    write_empty_sample_tables(stbl);
                });
            });
        });
    });
}

fn write_audio_trak(moov: &mut Vec<u8>, cfg: &AudioCodecConfig) {
    write_box(moov, b"trak", |trak| {
        write_full_box(trak, b"tkhd", 0, 0x03, |b| {
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&AUDIO_TRACK_ID.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&[0u8; 8]);
            b.extend_from_slice(&0u16.to_be_bytes());
            b.extend_from_slice(&0u16.to_be_bytes());
            b.extend_from_slice(&0x0100u16.to_be_bytes()); // volume = 1.0
            b.extend_from_slice(&0u16.to_be_bytes());
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
        });

        write_box(trak, b"mdia", |mdia| {
            write_full_box(mdia, b"mdhd", 0, 0, |b| {
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(&cfg.sample_rate.to_be_bytes());
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(&0x55C4u16.to_be_bytes());
                b.extend_from_slice(&0u16.to_be_bytes());
            });
            write_full_box(mdia, b"hdlr", 0, 0, |b| {
                b.extend_from_slice(&0u32.to_be_bytes());
                b.extend_from_slice(b"soun");
                b.extend_from_slice(&[0u8; 12]);
                b.extend_from_slice(b"SoundHandler\0");
            });
            write_box(mdia, b"minf", |minf| {
                write_full_box(minf, b"smhd", 0, 0, |b| {
                    b.extend_from_slice(&[0u8; 4]);
                });
                write_dinf(minf);
                write_box(minf, b"stbl", |stbl| {
                    write_full_box(stbl, b"stsd", 0, 0, |b| {
                        b.extend_from_slice(&1u32.to_be_bytes());
                        write_box(b, b"mp4a", |mp4a| {
                            mp4a.extend_from_slice(&[0u8; 6]);
                            mp4a.extend_from_slice(&1u16.to_be_bytes());
                            mp4a.extend_from_slice(&[0u8; 8]);
                            mp4a.extend_from_slice(&cfg.channels.to_be_bytes());
                            mp4a.extend_from_slice(&16u16.to_be_bytes()); // sampleSize
                            mp4a.extend_from_slice(&[0u8; 4]);
                            mp4a.extend_from_slice(&(cfg.sample_rate << 16).to_be_bytes());
                            write_esds(mp4a, &cfg.asc);
                        });
                    });
                    write_empty_sample_tables(stbl);
                });
            });
        });
    });
}

fn write_esds(out: &mut Vec<u8>, asc: &[u8]) {
    debug_assert!(asc.len() <= 64, "AudioSpecificConfig 长度超出单字节描述上限");
    write_full_box(out, b"esds", 0, 0, |b| {
        let dec_spec_len = asc.len() as u8;
        let dec_cfg_len = 13 + 2 + dec_spec_len;
        let es_desc_len = 3 + 2 + dec_cfg_len + 3;
        // ES_Descriptor (tag 0x03)
        b.push(0x03);
        b.push(es_desc_len);
        b.extend_from_slice(&[0x00, 0x02, 0x00]); // ES_ID=2, flags=0
        // DecoderConfigDescriptor (tag 0x04)
        b.push(0x04);
        b.push(dec_cfg_len);
        b.push(0x40); // MPEG-4 Audio
        b.push(0x15); // AudioStream
        b.extend_from_slice(&[0x00, 0x00, 0x00]); // bufferSizeDB
        b.extend_from_slice(&192_000u32.to_be_bytes()); // maxBitrate
        b.extend_from_slice(&160_000u32.to_be_bytes()); // avgBitrate
        // DecoderSpecificInfo (tag 0x05)
        b.push(0x05);
        b.push(dec_spec_len);
        b.extend_from_slice(asc);
        // SLConfigDescriptor (tag 0x06)
        b.extend_from_slice(&[0x06, 0x01, 0x02]);
    });
}

fn write_dinf(minf: &mut Vec<u8>) {
    write_box(minf, b"dinf", |dinf| {
        write_full_box(dinf, b"dref", 0, 0, |b| {
            b.extend_from_slice(&1u32.to_be_bytes());
            write_full_box(b, b"url ", 0, 1, |_| {});
        });
    });
}

fn write_empty_sample_tables(stbl: &mut Vec<u8>) {
    for tag in [b"stts", b"stsc", b"stsz", b"stco"] {
        write_full_box(stbl, tag, 0, 0, |b| {
            if tag == b"stsz" {
                b.extend_from_slice(&0u32.to_be_bytes()); // sample_size
            }
            b.extend_from_slice(&0u32.to_be_bytes()); // entry_count = 0
        });
    }
}

/// 将单帧视频（Annex-B）或音频（Raw AAC-LC）封装为独立低延迟 `moof + mdat` 分片
pub fn build_media_segment(seq_no: u32, pkt: &EncodedPacket, base_pts_us: u64) -> Option<Vec<u8>> {
    use std::borrow::Cow;

    let rel_us = pkt.pts_us.saturating_sub(base_pts_us);
    let (track_id, decode_time, duration, sample_flags, payload): (u32, u64, u32, u32, Cow<'_, [u8]>) =
        match pkt.kind {
            EncodedKind::VideoH264 => {
                let avcc = annexb_to_avcc_sample(&pkt.data);
                if avcc.is_empty() {
                    return None;
                }
                let dts = rel_us.saturating_mul(VIDEO_TIMESCALE as u64) / 1_000_000;
                // 赋予 280ms 连续覆盖时长：MSE segments 模式下新帧按 tfdt 自动无缝截断前帧尾部，
                // 彻底消除静态 VFR 4fps（250ms 心跳间隔）下的 TimeRanges 空洞与周期性硬 Seek
                let dur = ((pkt.duration_us.max(280_000)).saturating_mul(VIDEO_TIMESCALE as u64)
                    / 1_000_000) as u32;
                // keyframe: sample_depends_on=2 (independent); non-keyframe: sample_is_non_sync_sample=1
                let flags: u32 = if pkt.is_keyframe { 0x0200_0000 } else { 0x0101_0000 };
                (VIDEO_TRACK_ID, dts, dur, flags, Cow::Owned(avcc))
            }
            EncodedKind::AudioAac => {
                if pkt.data.is_empty() {
                    return None;
                }
                let dts = rel_us.saturating_mul(AUDIO_TIMESCALE as u64) / 1_000_000;
                let dur = 1024u32; // AAC-LC 固定 1024 samples
                (
                    AUDIO_TRACK_ID,
                    dts,
                    dur,
                    0x0200_0000u32,
                    Cow::Borrowed(pkt.data.as_slice()),
                )
            }
            EncodedKind::VideoHevc | EncodedKind::AudioPcmS16Le => return None,
        };

    let mut out = Vec::with_capacity(128 + payload.len());
    let mut trun_data_offset_pos = 0usize;

    let moof_start = out.len();
    write_box(&mut out, b"moof", |moof| {
        write_full_box(moof, b"mfhd", 0, 0, |b| {
            b.extend_from_slice(&seq_no.to_be_bytes());
        });
        write_box(moof, b"traf", |traf| {
            // tfhd: flags = 0x020000 (default-base-is-moof)
            write_full_box(traf, b"tfhd", 0, 0x020000, |b| {
                b.extend_from_slice(&track_id.to_be_bytes());
            });
            // tfdt (version 1: 64-bit baseMediaDecodeTime)
            write_full_box(traf, b"tfdt", 1, 0, |b| {
                b.extend_from_slice(&decode_time.to_be_bytes());
            });
            // trun: flags = 0x000701 (data-offset + sample-duration + sample-size + sample-flags)
            write_full_box(traf, b"trun", 0, 0x000701, |b| {
                b.extend_from_slice(&1u32.to_be_bytes()); // sample_count = 1
                trun_data_offset_pos = b.len();
                b.extend_from_slice(&0i32.to_be_bytes()); // data_offset 占位
                b.extend_from_slice(&duration.to_be_bytes());
                b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                b.extend_from_slice(&sample_flags.to_be_bytes());
            });
        });
    });

    let moof_size = out.len() - moof_start;
    // mdat 数据起点位于 moof 起点之后 moof_size + 8 字节处
    let data_offset = (moof_size + 8) as i32;
    out[trun_data_offset_pos..trun_data_offset_pos + 4]
        .copy_from_slice(&data_offset.to_be_bytes());

    write_box(&mut out, b"mdat", |mdat| {
        mdat.extend_from_slice(&payload);
    });

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_fmp4_init_and_media_boxes() {
        let vcfg = VideoCodecConfig {
            codec: heyosync_codec::VideoCodecKind::H264,
            width: 1920,
            height: 1080,
            fps: 30,
            vps: None,
            sps: vec![0x67, 0x4D, 0x40, 0x28, 0x95, 0xA0],
            pps: vec![0x68, 0xEE, 0x3C, 0x80],
        };
        let acfg = AudioCodecConfig::aac_lc_48k_stereo();
        let init = build_init_segment(&vcfg, Some(&acfg));
        assert_eq!(&init[4..8], b"ftyp");
        assert!(init.windows(4).any(|w| w == b"moov"));
        assert!(init.windows(4).any(|w| w == b"avcC"));
        assert!(init.windows(4).any(|w| w == b"esds"));
        assert!(init.windows(4).any(|w| w == b"mvex"));

        let pkt = EncodedPacket {
            kind: EncodedKind::VideoH264,
            pts_us: 1_033_333,
            duration_us: 33_333,
            is_keyframe: true,
            data: vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21],
        };
        let seg = build_media_segment(1, &pkt, 1_000_000).expect("segment");
        assert_eq!(&seg[4..8], b"moof");
        assert!(seg.windows(4).any(|w| w == b"mdat"));
    }
}
