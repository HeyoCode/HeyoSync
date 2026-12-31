//! 基于 DXGI Desktop Duplication 的多显示器整屏低开销捕获（支持 Win11 HDR 自动色调映射与黑屏遮罩）

use crate::convert::{
    bgra_to_nv12_scaled_into, downsample_bgra_to_rgba, make_black_nv12, rgba16f_hdr_to_bgra8_sdr,
};
use crate::source::{CaptureError, CapturedVideoFrame, VideoCaptureSource};

#[cfg(windows)]
pub struct DxgiMonitorCapturer {
    monitor_index: usize,
    title: String,
    width: u32,
    height: u32,
    is_hdr: bool,
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    duplication: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    staging_desc: Option<(u32, u32, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)>,
    last_bgra: Vec<u8>,
    cached_nv12: Vec<u8>,
    cached_nv12_dims: (u32, u32, u32, u32),
}

#[cfg(windows)]
// D3D11 设备对象仅在捕获专用工作线程内持有与驱动，支持跨线程移交所有权
unsafe impl Send for DxgiMonitorCapturer {}

#[cfg(windows)]
impl DxgiMonitorCapturer {
    pub fn open(monitor_index: usize, title: String) -> Result<Self, CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutput5, IDXGIOutput6,
        };

        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()
                .map_err(|e| CaptureError::Platform(format!("CreateDXGIFactory1 失败: {e}")))?;

            let mut cur_idx = 0usize;
            let mut found = None;
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut out_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(out_idx) {
                    out_idx += 1;
                    if cur_idx == monitor_index {
                        found = Some((adapter.clone(), output));
                        break;
                    }
                    cur_idx += 1;
                }
                if found.is_some() {
                    break;
                }
            }

            let (adapter, output) = found.ok_or(CaptureError::TargetGone)?;
            let desc = output
                .GetDesc()
                .map_err(|e| CaptureError::Platform(format!("IDXGIOutput::GetDesc 失败: {e}")))?;
            let r = desc.DesktopCoordinates;
            let width = (r.right - r.left).unsigned_abs().max(2);
            let height = (r.bottom - r.top).unsigned_abs().max(2);

            let is_hdr = output
                .cast::<IDXGIOutput6>()
                .ok()
                .and_then(|o6| o6.GetDesc1().ok())
                .is_some_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);

            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| CaptureError::Platform(format!("D3D11CreateDevice 失败: {e}")))?;

            let device = device.ok_or_else(|| CaptureError::Platform("D3D11Device 为空".into()))?;
            let context =
                context.ok_or_else(|| CaptureError::Platform("D3D11DeviceContext 为空".into()))?;

            // 优先通过 IDXGIOutput5 请求同时支持 HDR16F 与 SDR BGRA8，防止 HDR 桌面直接被截断过曝
            let duplication = if let Ok(out5) = output.cast::<IDXGIOutput5>() {
                let fmts = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
                match out5.DuplicateOutput1(&device, 0, &fmts) {
                    Ok(dup) => dup,
                    Err(_) => {
                        let out1: IDXGIOutput1 = output.cast().map_err(|e| {
                            CaptureError::Platform(format!("cast IDXGIOutput1 失败: {e}"))
                        })?;
                        out1.DuplicateOutput(&device).map_err(|e| {
                            CaptureError::Platform(format!("DuplicateOutput 失败: {e}"))
                        })?
                    }
                }
            } else {
                let out1: IDXGIOutput1 = output
                    .cast()
                    .map_err(|e| CaptureError::Platform(format!("cast IDXGIOutput1 失败: {e}")))?;
                out1.DuplicateOutput(&device)
                    .map_err(|e| CaptureError::Platform(format!("DuplicateOutput 失败: {e}")))?
            };

            let mut cap = Self {
                monitor_index,
                title,
                width,
                height,
                is_hdr,
                device,
                context,
                duplication,
                staging: None,
                staging_desc: None,
                last_bgra: vec![0u8; (width as usize) * (height as usize) * 4],
                cached_nv12: Vec::new(),
                cached_nv12_dims: (0, 0, 0, 0),
            };
            // 打开后立即预抓一帧真实桌面，避免静态桌面首帧输出纯黑
            let _ = cap.acquire_latest_bgra(80);
            Ok(cap)
        }
    }

    fn recreate_duplication(&mut self) -> Result<(), CaptureError> {
        let rebuilt = Self::open(self.monitor_index, self.title.clone())?;
        *self = rebuilt;
        Ok(())
    }

    fn acquire_latest_bgra(&mut self, timeout_ms: u32) -> Result<bool, CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
        use windows::Win32::Graphics::Dxgi::{
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        };

        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let res = self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);

            if let Err(err) = res {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    // 静态桌面无变化：沿用 last_bgra 保持稳定帧率
                    return Ok(false);
                }
                if err.code() == DXGI_ERROR_ACCESS_LOST {
                    let _ = self.recreate_duplication();
                    return Err(CaptureError::AccessLost);
                }
                return Err(CaptureError::Platform(format!("AcquireNextFrame 失败: {err}")));
            }

            let Some(res_obj) = resource else {
                let _ = self.duplication.ReleaseFrame();
                return Ok(false);
            };

            let tex: ID3D11Texture2D = match res_obj.cast() {
                Ok(t) => t,
                Err(e) => {
                    let _ = self.duplication.ReleaseFrame();
                    return Err(CaptureError::Platform(format!("转换桌面纹理失败: {e}")));
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);

            // 若分辨率或格式改变（例如用户热开关 Win11 HDR），动态重建 Staging 纹理
            if self.staging_desc != Some((desc.Width, desc.Height, desc.Format)) {
                let mut sdesc = desc;
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut st = None;
                self.device
                    .CreateTexture2D(&sdesc, None, Some(&mut st))
                    .map_err(|e| {
                        let _ = self.duplication.ReleaseFrame();
                        CaptureError::Platform(format!("CreateTexture2D staging 失败: {e}"))
                    })?;
                self.staging = st;
                self.staging_desc = Some((desc.Width, desc.Height, desc.Format));
                self.width = desc.Width;
                self.height = desc.Height;
                self.is_hdr = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            }

            let staging = self
                .staging
                .as_ref()
                .ok_or_else(|| CaptureError::Platform("Staging 纹理缺失".into()))?;
            self.context.CopyResource(staging, &tex);
            let _ = self.duplication.ReleaseFrame();

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::Platform(format!("Map staging 失败: {e}")))?;

            let pitch = mapped.RowPitch as usize;
            let h = desc.Height as usize;
            let w = desc.Width as usize;
            let raw_slice = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);

            if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                rgba16f_hdr_to_bgra8_sdr(raw_slice, pitch, desc.Width, desc.Height, &mut self.last_bgra);
            } else {
                self.last_bgra.resize(w * h * 4, 255);
                for y in 0..h {
                    let s = &raw_slice[y * pitch..y * pitch + w * 4];
                    let d = &mut self.last_bgra[y * w * 4..(y + 1) * w * 4];
                    d.copy_from_slice(s);
                }
            }

            self.context.Unmap(staging, 0);
            Ok(true)
        }
    }
}

#[cfg(windows)]
impl VideoCaptureSource for DxgiMonitorCapturer {
    fn source_title(&self) -> &str {
        &self.title
    }

    fn source_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn is_hdr(&self) -> bool {
        self.is_hdr
    }

    fn next_nv12_frame(
        &mut self,
        target_w: u32,
        target_h: u32,
        pts_us: u64,
        black_mask: bool,
        want_preview: bool,
    ) -> Result<(CapturedVideoFrame, Option<Vec<u8>>), CaptureError> {
        if black_mask {
            let nv12 = make_black_nv12(target_w, target_h);
            return Ok((
                CapturedVideoFrame {
                    width: (target_w & !1).max(2),
                    height: (target_h & !1).max(2),
                    pts_us,
                    nv12,
                    is_hdr_tonemapped: false,
                    is_black_mask: true,
                },
                None,
            ));
        }

        // 4ms 低阻塞抓取最新桌面帧：若桌面静止无更新，直接复用已算好的 cached_nv12，跳过 2K/4K CPU 缩放转换
        let updated = self.acquire_latest_bgra(4).unwrap_or(false);
        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);
        let w = self.width;
        let h = self.height;
        let pitch = (w as usize) * 4;

        if updated
            || self.cached_nv12.is_empty()
            || self.cached_nv12_dims != (w, h, dw, dh)
        {
            bgra_to_nv12_scaled_into(
                &self.last_bgra,
                w,
                h,
                pitch,
                dw,
                dh,
                &mut self.cached_nv12,
            );
            self.cached_nv12_dims = (w, h, dw, dh);
        }

        let preview = if want_preview {
            Some(downsample_bgra_to_rgba(&self.last_bgra, w, h, pitch, 320, 180))
        } else {
            None
        };

        Ok((
            CapturedVideoFrame {
                width: dw,
                height: dh,
                pts_us,
                nv12: self.cached_nv12.clone(),
                is_hdr_tonemapped: self.is_hdr,
                is_black_mask: false,
            },
            preview,
        ))
    }
}
