//! 视频捕获源抽象与数据结构（为 V2 虚拟扩展屏预留统一 Trait 接口）

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("不支持的平台或未检测到有效捕获源")]
    Unsupported,
    #[error("目标显示器或窗口不存在或已关闭")]
    TargetGone,
    #[error("桌面捕获设备需要重建（DXGI_ERROR_ACCESS_LOST）")]
    AccessLost,
    #[error("Windows 图形/音频接口调用失败: {0}")]
    Platform(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureSourceKind {
    Monitor,
    Window,
}

/// 暴露给桌面前端用于选源卡片的画面源描述
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSourceInfo {
    pub id: String,
    pub kind: CaptureSourceKind,
    pub title: String,
    pub subtitle: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub is_hdr: bool,
    pub monitor_index: Option<usize>,
    pub hwnd: Option<isize>,
    pub pid: Option<u32>,
}

/// 输出给编码管线的统一 NV12 视频帧
#[derive(Debug, Clone)]
pub struct CapturedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub nv12: Vec<u8>,
    pub is_hdr_tonemapped: bool,
    pub is_black_mask: bool,
}

/// 统一视频采集源 Trait（整屏 DXGI / 单窗口 WGC / 未来 V2 虚拟扩展屏共用）
pub trait VideoCaptureSource: Send {
    fn source_title(&self) -> &str;
    fn source_size(&self) -> (u32, u32);
    fn is_hdr(&self) -> bool;
    /// 抓取一帧并缩放转为目标偶数宽高 NV12；若无新帧则复用最近帧以稳定帧率
    fn next_nv12_frame(
        &mut self,
        target_w: u32,
        target_h: u32,
        pts_us: u64,
        black_mask: bool,
        want_preview: bool,
    ) -> Result<(CapturedVideoFrame, Option<Vec<u8>>), CaptureError>;
}
