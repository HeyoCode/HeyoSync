//! HeyoSync 实时传输流复用、拥塞流控、网页极速免装接收端与私有低延迟 TV 客户端引擎

pub mod congestion;
pub mod fmp4_muxer;
pub mod tv_client;
pub mod web_server;

pub use congestion::{CongestionAction, CongestionController};
pub use fmp4_muxer::{build_init_segment, build_media_segment};
pub use tv_client::{
    PendingPinSession, RemotePinPoll, TvClientError, TvConnectOutcome, TvHelloAck, TvStreamClient,
    TV_CONTROL_PORT, TV_MEDIA_PORT,
};
pub use web_server::{render_qr_svg, WebReceiverServer};
