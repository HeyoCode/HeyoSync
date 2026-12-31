//! HeyoSync 核心领域模型、会话状态机、端口管理、故障诊断与跨边界契约定义

pub mod diag;
pub mod model;
pub mod net_ports;
pub mod protocol;
pub mod reconnect;

pub use diag::{
    append_log_line, classify_cast_failure, default_log_dir, read_recent_logs,
    redact_sensitive_text, TroubleshootHint,
};
pub use model::*;
pub use net_ports::{
    can_bind_tcp, inspect_tcp_port_owner, pick_available_tcp_port, prepare_service_ports,
    PortCheckItem, PortOwnerInfo, PortPrepareReport, DLNA_LIVE_TS_PORT_RANGE,
    DLNA_MEDIA_PORT_RANGE, WEB_RECEIVER_PORT_RANGE,
};
pub use reconnect::{ReconnectScheduler, HEARTBEAT_TIMEOUT, RECONNECT_WINDOW};
