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
    #[serde(default)]
    pub device_name: Option<String>,
    pub hwnd: Option<isize>,
    pub pid: Option<u32>,
}

/// 零拷贝输出给编码管线的统一 NV12 视频帧借用视图（支持可选显存 GPU NV12 表面零回读直通）
#[derive(Debug, Clone, Copy)]
pub struct CapturedFrameView<'a> {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub nv12: &'a [u8],
    pub is_hdr_tonemapped: bool,
    pub is_black_mask: bool,
    /// 本帧画面相较上一帧是否发生了真实像素更新（用于 DWM 脏帧感知 VFR 静态省流 95%+）
    pub content_updated: bool,
}

#[cfg(windows)]
pub type GpuNv12FrameResult<'a> = Result<
    (
        &'a windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        bool,
        Option<Vec<u8>>,
    ),
    CaptureError,
>;

/// 统一视频采集源 Trait（整屏 DXGI / 单窗口 WGC / 未来 V2 虚拟扩展屏共用）
pub trait VideoCaptureSource: Send {
    fn source_title(&self) -> &str;
    fn source_size(&self) -> (u32, u32);
    fn is_hdr(&self) -> bool;
    /// 抓取一帧并缩放转为目标偶数宽高 NV12 零拷贝切片；若无新帧则直接复用内部缓存切片
    fn next_nv12_frame(
        &mut self,
        target_w: u32,
        target_h: u32,
        pts_us: u64,
        black_mask: bool,
        want_preview: bool,
    ) -> Result<(CapturedFrameView<'_>, Option<Vec<u8>>), CaptureError>;

    /// 返回捕获器持有的同显卡 `ID3D11Device`（供硬件编码器绑定 `IMFDXGIDeviceManager` 开启显存零回读直通）
    #[cfg(windows)]
    fn d3d11_device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        None
    }

    /// 全 GPU 显存零回读采集路径：在显存内通过 `ID3D11VideoProcessor` 直接产出目标分辨率 BT.709 NV12 纹理；
    /// 返回 `Some(Ok((&ID3D11Texture2D, content_updated, preview_rgba)))`，若当前源不支持 GPU 路径返回 `None` 自动无缝回退 `next_nv12_frame`。
    #[cfg(windows)]
    fn next_gpu_nv12_frame(
        &mut self,
        _target_w: u32,
        _target_h: u32,
        _black_mask: bool,
        _want_preview: bool,
    ) -> Option<GpuNv12FrameResult<'_>> {
        None
    }
}
