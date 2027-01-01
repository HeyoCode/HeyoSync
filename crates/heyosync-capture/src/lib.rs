//! HeyoSync Windows 屏幕/单窗口隐私捕获、HDR 校准与双层防回声音频采集引擎

pub mod audio_guard;
pub mod audio_loopback;
pub mod audio_router;
pub mod audio_virtual;
pub mod convert;
pub mod dxgi;
pub mod enumerate;
pub mod gpu_vp;
pub mod source;
pub mod wgc;

pub use audio_guard::{force_recover_system_audio, recover_if_dirty};
pub use audio_loopback::{AAC_FRAME_SAMPLES, LPCM_10MS_SAMPLES};
pub use audio_virtual::{detect_installed_virtual_sink, list_playback_endpoints, AudioEndpointInfo};
pub use enumerate::list_capture_sources;
pub use source::{
    CaptureError, CaptureSourceInfo, CaptureSourceKind, CapturedFrameView, VideoCaptureSource,
};

#[cfg(windows)]
pub use audio_router::{ActiveAudioRouter, AudioRouterInfo};
#[cfg(windows)]
pub use dxgi::DxgiMonitorCapturer;
#[cfg(windows)]
pub use wgc::WindowPrivacyCapturer;

/// 按前端选择的 CaptureSourceInfo 构造具体视频捕获器（DXGI 整屏 或 WGC/PrintWindow 单窗口）
#[cfg(windows)]
pub fn open_capture_source(src: &CaptureSourceInfo) -> Result<Box<dyn VideoCaptureSource>, CaptureError> {
    match src.kind {
        CaptureSourceKind::Monitor => {
            let idx = src.monitor_index.unwrap_or(0);
            Ok(Box::new(DxgiMonitorCapturer::open(
                idx,
                src.device_name.as_deref(),
                src.title.clone(),
            )?))
        }
        CaptureSourceKind::Window => {
            let hwnd = src.hwnd.ok_or(CaptureError::TargetGone)?;
            Ok(Box::new(WindowPrivacyCapturer::open(hwnd, src.title.clone())?))
        }
    }
}
