//! 安全 HTTP 1.1 Range 媒体服务器、按需硬件兼容转码流、UPnP AVTransport/RenderingControl 播放控制与实时 MPEG-TS 兜底流

pub mod didl;
pub mod live_ts_server;
pub mod media_server;
pub mod soap;
pub mod transcode;
pub mod ts_muxer;

pub use live_ts_server::LiveTsServer;
pub use media_server::{HostedMediaHandle, MediaHttpServer, MediaTransferSnapshot};
pub use soap::{DlnaClient, DlnaPositionInfo};
pub use transcode::{
    detect_ffmpeg_capabilities, probe_media_file, FfmpegCapabilities, MediaProbeInfo,
    MediaTranscodeMode, ProbedAudioTrack,
};
pub use ts_muxer::LiveTsMuxer;
