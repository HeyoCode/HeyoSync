//! HeyoSync Windows Media Foundation H.264 硬编与 AAC-LC 音频编码引擎

pub mod mf_aac;
pub mod mf_h264;
pub mod packet;

pub use packet::{
    annexb_to_avcc_sample, build_aac_lc_asc, build_annexb_sps_pps, build_annexb_vps_sps_pps,
    inspect_h264_annexb, inspect_hevc_annexb, negotiate_encode_profile,
    negotiate_encode_profile_for_codec, normalize_h264_idr_annexb, normalize_hevc_irap_annexb,
    profile_for_preset, split_annexb_nals, wrap_aac_adts, AudioCodecConfig, CodecError,
    EncodedKind, EncodedPacket, VideoCodecConfig, VideoCodecKind, VideoEncodeProfile,
};

#[cfg(windows)]
pub use mf_aac::MfAacEncoder;
#[cfg(windows)]
pub use mf_h264::{MfH264Encoder, MfVideoEncoder};
