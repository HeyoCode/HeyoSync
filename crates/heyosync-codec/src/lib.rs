//! HeyoSync Windows Media Foundation H.264 硬编与 AAC-LC 音频编码引擎

pub mod mf_aac;
pub mod mf_h264;
pub mod packet;

pub use packet::{
    annexb_to_avcc_sample, build_aac_lc_asc, build_annexb_sps_pps, inspect_h264_annexb,
    negotiate_encode_profile, profile_for_preset, split_annexb_nals, wrap_aac_adts,
    AudioCodecConfig, CodecError, EncodedKind, EncodedPacket, VideoCodecConfig,
    VideoEncodeProfile,
};

#[cfg(windows)]
pub use mf_aac::MfAacEncoder;
#[cfg(windows)]
pub use mf_h264::MfH264Encoder;
