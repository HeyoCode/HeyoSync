//! 安全 HTTP 1.1 Range 媒体服务器、智能 4 级决策引擎、按需点播 fMP4 HLS 引擎、UPnP AVTransport/RenderingControl 与实时 MPEG-TS 兜底流

pub mod didl;
pub mod hls;
pub mod live_ts_server;
pub mod media_server;
pub mod planner;
pub mod soap;
pub mod transcode;
pub mod ts_muxer;

pub use hls::{
    cleanup_stale_hls_dirs, convert_subtitle_bytes_to_vtt, shift_vtt_timestamps,
    shift_vtt_timestamps_ms, HlsSession, HlsSubtitleItem,
};
pub use live_ts_server::LiveTsServer;
pub use media_server::{HostedMediaHandle, MediaHttpServer, MediaTransferSnapshot};
pub use planner::{decide_playback_plan, PlaybackPlan, PlaybackTier, StreamProtocol, TvMediaCaps};
pub use soap::{DlnaClient, DlnaPositionInfo};
pub use transcode::{
    detect_ffmpeg_capabilities, probe_keyframe_ms_before, probe_media_file, FfmpegCapabilities,
    MediaProbeInfo, MediaTranscodeMode, ProbedAudioTrack, ProbedSubtitleTrack, TranscodeMediaMeta,
};
pub use ts_muxer::LiveTsMuxer;
