//! HeyoSync V1 私有低延迟二进制媒体帧头编解码（TCP 19841）

pub const FRAME_MAGIC: [u8; 4] = *b"HYSC";
pub const FRAME_HEADER_LEN: usize = 20;
pub const MAX_FRAME_PAYLOAD: u32 = 4 * 1024 * 1024;

pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_CONFIG: u8 = 0x02;
pub const FLAG_DISCONTINUITY: u8 = 0x04;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamType {
    H264AnnexB = 1,
    AacAdts = 2,
    HevcAnnexB = 3,
    PcmS16Le = 4,
}

impl TryFrom<u8> for StreamType {
    type Error = ();

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::H264AnnexB),
            2 => Ok(Self::AacAdts),
            3 => Ok(Self::HevcAnnexB),
            4 => Ok(Self::PcmS16Le),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaFrameHeader {
    pub stream_type: StreamType,
    pub flags: u8,
    pub pts_us: u64,
    pub payload_len: u32,
}

impl MediaFrameHeader {
    /// 序列化为 20 字节定长大端头
    pub fn encode(&self) -> [u8; FRAME_HEADER_LEN] {
        let mut buf = [0u8; FRAME_HEADER_LEN];
        buf[0..4].copy_from_slice(&FRAME_MAGIC);
        buf[4] = self.stream_type as u8;
        buf[5] = self.flags;
        buf[8..16].copy_from_slice(&self.pts_us.to_be_bytes());
        buf[16..20].copy_from_slice(&self.payload_len.to_be_bytes());
        buf
    }

    /// 校验魔数与上限后解码 20 字节头
    pub fn decode(buf: &[u8; FRAME_HEADER_LEN]) -> Result<Self, &'static str> {
        if buf[0..4] != FRAME_MAGIC {
            return Err("无效媒体帧魔数");
        }
        let stream_type = StreamType::try_from(buf[4]).map_err(|_| "未知流类型")?;
        let flags = buf[5];
        let pts_us = u64::from_be_bytes(buf[8..16].try_into().unwrap());
        let payload_len = u32::from_be_bytes(buf[16..20].try_into().unwrap());
        if payload_len == 0 || payload_len > MAX_FRAME_PAYLOAD {
            return Err("媒体帧负载为空或超出 4MB 上限");
        }
        Ok(Self {
            stream_type,
            flags,
            pts_us,
            payload_len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_encode_decode() {
        let h = MediaFrameHeader {
            stream_type: StreamType::H264AnnexB,
            flags: FLAG_KEYFRAME | FLAG_CONFIG,
            pts_us: 1_234_567_890,
            payload_len: 65_536,
        };
        let bytes = h.encode();
        assert_eq!(&bytes[0..4], b"HYSC");
        let parsed = MediaFrameHeader::decode(&bytes).expect("decode valid header");
        assert_eq!(parsed, h);
    }

    #[test]
    fn reject_oversized_and_empty_frame() {
        let oversized = MediaFrameHeader {
            stream_type: StreamType::H264AnnexB,
            flags: 0,
            pts_us: 0,
            payload_len: MAX_FRAME_PAYLOAD + 1,
        };
        assert!(MediaFrameHeader::decode(&oversized.encode()).is_err());

        let empty = MediaFrameHeader {
            stream_type: StreamType::HevcAnnexB,
            flags: 0,
            pts_us: 0,
            payload_len: 0,
        };
        assert!(MediaFrameHeader::decode(&empty.encode()).is_err());
    }
}
