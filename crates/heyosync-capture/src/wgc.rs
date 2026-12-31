//! 单窗口隐私捕获：优先 Windows.Graphics.Capture（Win11 隐藏黄框），异常窗口回退离屏 PrintWindow 均不截入上层弹窗

use crate::convert::{bgra_to_nv12_scaled_into, downsample_bgra_to_rgba, make_black_nv12};
use crate::source::{CaptureError, CapturedVideoFrame, VideoCaptureSource};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub struct WindowPrivacyCapturer {
    hwnd_raw: isize,
    title: String,
    width: u32,
    height: u32,
    wgc: Option<WgcState>,
    last_bgra: Vec<u8>,
    cached_nv12: Vec<u8>,
    cached_nv12_dims: (u32, u32, u32, u32),
    got_first_frame: bool,
    last_fallback_grab: Instant,
}

#[cfg(windows)]
struct WgcState {
    _item: windows::Graphics::Capture::GraphicsCaptureItem,
    frame_pool: windows::Graphics::Capture::Direct3D11CaptureFramePool,
    _session: windows::Graphics::Capture::GraphicsCaptureSession,
    d3d_device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    d3d_ctx: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    staging_size: (u32, u32),
}

#[cfg(windows)]
unsafe impl Send for WindowPrivacyCapturer {}

#[cfg(windows)]
impl WindowPrivacyCapturer {
    pub fn open(hwnd_raw: isize, title: String) -> Result<Self, CaptureError> {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};

        let hwnd = HWND(hwnd_raw as *mut _);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return Err(CaptureError::TargetGone);
            }
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let width = (r.right - r.left).max(2) as u32;
            let height = (r.bottom - r.top).max(2) as u32;

            let wgc = Self::try_init_wgc(hwnd).ok();
            if wgc.is_some() {
                tracing::info!("单窗口捕获已启用 Windows.Graphics.Capture 隐私模式: {title}");
            } else {
                tracing::warn!("WGC 初始化降级，切入 PrintWindow 单窗口离屏隐私捕获: {title}");
            }

            let mut cap = Self {
                hwnd_raw,
                title,
                width,
                height,
                wgc,
                last_bgra: vec![0u8; (width as usize) * (height as usize) * 4],
                cached_nv12: Vec::new(),
                cached_nv12_dims: (0, 0, 0, 0),
                got_first_frame: false,
                last_fallback_grab: Instant::now() - Duration::from_secs(1),
            };
            // 打开瞬间立即填充初始窗口快照，防止静态窗口在 WGC 尚未推送重绘帧时持续输出纯黑画面
            if cap.grab_wgc_frame() || cap.grab_print_window_fallback() {
                cap.got_first_frame = true;
                cap.last_fallback_grab = Instant::now();
            }
            Ok(cap)
        }
    }

    unsafe fn try_init_wgc(hwnd: windows::Win32::Foundation::HWND) -> Result<WgcState, CaptureError> {
        use windows::core::Interface;
        use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
        use windows::Graphics::DirectX::DirectXPixelFormat;
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        };
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
        use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

        let _ = RoInitialize(RO_INIT_MULTITHREADED);

        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .map_err(|e| CaptureError::Platform(format!("WGC D3D11CreateDevice: {e}")))?;

        let d3d_device = device.ok_or_else(|| CaptureError::Platform("D3D11Device 为空".into()))?;
        let d3d_ctx = ctx.ok_or_else(|| CaptureError::Platform("D3D11Context 为空".into()))?;

        let dxgi_dev: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| CaptureError::Platform(format!("cast IDXGIDevice: {e}")))?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev)
            .map_err(|e| CaptureError::Platform(format!("CreateDirect3D11DeviceFromDXGIDevice: {e}")))?;
        let winrt_device: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| CaptureError::Platform(format!("cast IDirect3DDevice: {e}")))?;

        let interop: IGraphicsCaptureItemInterop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| CaptureError::Platform(format!("WGC Interop factory: {e}")))?;
        let item: GraphicsCaptureItem = interop
            .CreateForWindow(hwnd)
            .map_err(|e| CaptureError::Platform(format!("CreateForWindow: {e}")))?;

        let size = item
            .Size()
            .map_err(|e| CaptureError::Platform(format!("item.Size: {e}")))?;
        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| CaptureError::Platform(format!("CreateFreeThreaded: {e}")))?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| CaptureError::Platform(format!("CreateCaptureSession: {e}")))?;

        // Win11 Build 22000+ 隐藏屏幕黄色边框；低版本系统忽略不支持错误
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(true);
        session
            .StartCapture()
            .map_err(|e| CaptureError::Platform(format!("StartCapture: {e}")))?;

        Ok(WgcState {
            _item: item,
            frame_pool,
            _session: session,
            d3d_device,
            d3d_ctx,
            staging: None,
            staging_size: (0, 0),
        })
    }

    fn grab_wgc_frame(&mut self) -> bool {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;

        let Some(wgc) = self.wgc.as_mut() else {
            return false;
        };

        // 排空队列只保留最新一帧，最低延迟
        let mut latest = None;
        while let Ok(f) = wgc.frame_pool.TryGetNextFrame() {
            latest = Some(f);
        }
        let Some(frame) = latest else {
            return false;
        };

        unsafe {
            let Ok(surface) = frame.Surface() else {
                return false;
            };
            let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else {
                return false;
            };
            let Ok(tex) = access.GetInterface::<ID3D11Texture2D>() else {
                return false;
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            if desc.Width < 2 || desc.Height < 2 {
                return false;
            }

            if wgc.staging_size != (desc.Width, desc.Height) {
                let mut sdesc = desc;
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut st = None;
                if wgc.d3d_device.CreateTexture2D(&sdesc, None, Some(&mut st)).is_err() {
                    return false;
                }
                wgc.staging = st;
                wgc.staging_size = (desc.Width, desc.Height);
                self.width = desc.Width;
                self.height = desc.Height;
            }

            let Some(staging) = wgc.staging.as_ref() else {
                return false;
            };
            wgc.d3d_ctx.CopyResource(staging, &tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if wgc
                .d3d_ctx
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return false;
            }

            let pitch = mapped.RowPitch as usize;
            let w = desc.Width as usize;
            let h = desc.Height as usize;
            let slice = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h);
            self.last_bgra.resize(w * h * 4, 255);
            for y in 0..h {
                self.last_bgra[y * w * 4..(y + 1) * w * 4]
                    .copy_from_slice(&slice[y * pitch..y * pitch + w * 4]);
            }
            wgc.d3d_ctx.Unmap(staging, 0);
            true
        }
    }

    /// 兜底单窗口离屏渲染捕获（PrintWindow PW_RENDERFULLCONTENT），同样完全屏蔽遮挡弹窗
    fn grab_print_window_fallback(&mut self) -> bool {
        use std::mem::size_of;
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
            ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        };
        use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};

        let hwnd = HWND(self.hwnd_raw as *mut _);
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
                return false;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return false;
            }
            let w = (rect.right - rect.left).max(2) as i32;
            let h = (rect.bottom - rect.top).max(2) as i32;

            let hdc_scr = GetDC(None);
            let hdc_mem = CreateCompatibleDC(Some(hdc_scr));
            let hbm = CreateCompatibleBitmap(hdc_scr, w, h);
            let old = SelectObject(hdc_mem, hbm.into());

            // PW_RENDERFULLCONTENT = 0x2，支持 DirectComposition/Chromium 硬件加速应用窗口
            let ok = PrintWindow(hwnd, hdc_mem, PRINT_WINDOW_FLAGS(2)).as_bool();
            if ok {
                let mut bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w,
                        biHeight: -h, // top-down BGRA
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.last_bgra.resize((w as usize) * (h as usize) * 4, 255);
                let _ = GetDIBits(
                    hdc_mem,
                    hbm,
                    0,
                    h as u32,
                    Some(self.last_bgra.as_mut_ptr() as *mut _),
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                self.width = w as u32;
                self.height = h as u32;
            }

            let _ = SelectObject(hdc_mem, old);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(None, hdc_scr);
            ok
        }
    }
}

#[cfg(windows)]
impl VideoCaptureSource for WindowPrivacyCapturer {
    fn source_title(&self) -> &str {
        &self.title
    }

    fn source_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn is_hdr(&self) -> bool {
        false
    }

    fn next_nv12_frame(
        &mut self,
        target_w: u32,
        target_h: u32,
        pts_us: u64,
        black_mask: bool,
        want_preview: bool,
    ) -> Result<(CapturedVideoFrame, Option<Vec<u8>>), CaptureError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        unsafe {
            if !IsWindow(Some(HWND(self.hwnd_raw as *mut _))).as_bool() {
                return Err(CaptureError::TargetGone);
            }
        }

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

        let updated = if self.wgc.is_some() {
            let got = self.grab_wgc_frame();
            if got {
                self.got_first_frame = true;
                true
            } else if !self.got_first_frame
                && self.last_fallback_grab.elapsed() >= Duration::from_millis(120)
            {
                self.last_fallback_grab = Instant::now();
                let fb = self.grab_print_window_fallback();
                if fb {
                    self.got_first_frame = true;
                }
                fb
            } else {
                false
            }
        } else if self.last_fallback_grab.elapsed() >= Duration::from_millis(33) {
            // PrintWindow 跨进程合成开销较高，限频 30fps 并复用缓存帧，彻底避免阻塞拉低至 4~7fps
            self.last_fallback_grab = Instant::now();
            let fb = self.grab_print_window_fallback();
            if fb {
                self.got_first_frame = true;
            }
            fb
        } else {
            false
        };

        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);
        let w = self.width.max(2);
        let h = self.height.max(2);
        let pitch = (w as usize) * 4;
        if self.last_bgra.len() < pitch * (h as usize) {
            self.last_bgra.resize(pitch * (h as usize), 0);
        }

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
                is_hdr_tonemapped: false,
                is_black_mask: false,
            },
            preview,
        ))
    }
}
