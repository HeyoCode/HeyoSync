//! 单窗口隐私捕获：优先 Windows.Graphics.Capture（Win11 隐藏黄框 + 动态缩放自适应 + Drop 显式关闭句柄），
//! 异常窗口回退离屏 PrintWindow，均不截入上层弹窗且热路径零拷贝直出 NV12 切片

use crate::convert::{bgra_to_nv12_scaled_into, downsample_bgra_to_rgba, make_black_nv12_into};
#[cfg(windows)]
use crate::gpu_vp::D3d11GpuVideoProcessor;
use crate::source::{CaptureError, CapturedFrameView, GpuNv12FrameResult, VideoCaptureSource};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub struct WindowPrivacyCapturer {
    hwnd_raw: isize,
    title: String,
    width: u32,
    height: u32,
    wgc: Option<WgcState>,
    fallback_bgra: Vec<u8>,
    cached_nv12: Vec<u8>,
    cached_nv12_dims: (u32, u32, u32, u32),
    black_nv12: Vec<u8>,
    got_wgc_frame: bool,
    last_fallback_grab: Instant,
}

#[cfg(windows)]
struct WgcState {
    // 子资源严格声明在 d3d_ctx / d3d_device 之前，确保按 D3D11 COM 规范逆序安全释放
    session: windows::Graphics::Capture::GraphicsCaptureSession,
    frame_pool: windows::Graphics::Capture::Direct3D11CaptureFramePool,
    _item: windows::Graphics::Capture::GraphicsCaptureItem,
    winrt_device: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
    pool_size: windows::Graphics::SizeInt32,
    gpu_vp: Option<D3d11GpuVideoProcessor>,
    gpu_src_tex: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    gpu_src_size: (u32, u32),
    gpu_vp_dirty: bool,
    under_half_since: Option<Instant>,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    staging_size: (u32, u32),
    staging_dirty: bool,
    d3d_ctx: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    d3d_device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
}

#[cfg(windows)]
impl Drop for WgcState {
    fn drop(&mut self) {
        // 显式关闭 WinRT 捕获会话与帧池、释放子纹理并 Flush 设备上下文，立即消除屏幕黄框与 COM 残留
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
        self.gpu_vp = None;
        self.gpu_src_tex = None;
        self.staging = None;
        unsafe {
            self.d3d_ctx.ClearState();
            self.d3d_ctx.Flush();
        }
    }
}

#[cfg(windows)]
unsafe impl Send for WindowPrivacyCapturer {}

#[cfg(windows)]
impl WindowPrivacyCapturer {
    pub fn open(hwnd_raw: isize, title: String) -> Result<Self, CaptureError> {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};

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
                fallback_bgra: Vec::new(),
                cached_nv12: Vec::new(),
                cached_nv12_dims: (0, 0, 0, 0),
                black_nv12: Vec::new(),
                got_wgc_frame: false,
                last_fallback_grab: Instant::now() - Duration::from_secs(1),
            };
            // WGC StartCapture 是异步 WinRT 调用，DWM 约需 8~16ms 产出首帧：
            // 对非最小化窗口以 2ms 步进短等最多 60ms，确保 Intel QSV / AMD AMF 开播预热第 1 帧即可走全 GPU 显存直通！
            let mut got_initial_wgc = cap.grab_wgc_to_staging();
            if !got_initial_wgc && cap.wgc.is_some() && !IsIconic(hwnd).as_bool() {
                let wait_until = Instant::now() + Duration::from_millis(60);
                while Instant::now() < wait_until {
                    std::thread::sleep(Duration::from_millis(2));
                    if cap.grab_wgc_to_staging() {
                        got_initial_wgc = true;
                        break;
                    }
                }
            }
            if got_initial_wgc {
                cap.got_wgc_frame = true;
                cap.last_fallback_grab = Instant::now();
            } else if cap.grab_print_window_fallback() {
                cap.last_fallback_grab = Instant::now();
            }
            Ok(cap)
        }
    }

    unsafe fn try_init_wgc(
        hwnd: windows::Win32::Foundation::HWND,
    ) -> Result<WgcState, CaptureError> {
        use windows::core::Interface;
        use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
        use windows::Graphics::DirectX::DirectXPixelFormat;
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            D3D11_SDK_VERSION,
        };
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
        use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

        let _ = RoInitialize(RO_INIT_MULTITHREADED);

        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut ctx = None;
        if D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .is_err()
        {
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
        }

        let d3d_device = device.ok_or_else(|| CaptureError::Platform("D3D11Device 为空".into()))?;
        let d3d_ctx = ctx.ok_or_else(|| CaptureError::Platform("D3D11Context 为空".into()))?;

        let dxgi_dev: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| CaptureError::Platform(format!("cast IDXGIDevice: {e}")))?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev).map_err(|e| {
            CaptureError::Platform(format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))
        })?;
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

        let gpu_vp = D3d11GpuVideoProcessor::new(&d3d_device, &d3d_ctx).ok();

        Ok(WgcState {
            session,
            frame_pool,
            _item: item,
            winrt_device,
            pool_size: size,
            gpu_vp,
            gpu_src_tex: None,
            gpu_src_size: (0, 0),
            gpu_vp_dirty: true,
            under_half_since: None,
            staging: None,
            staging_size: (0, 0),
            staging_dirty: false,
            d3d_ctx,
            d3d_device,
        })
    }

    fn grab_wgc_to_staging(&mut self) -> bool {
        use windows::core::Interface;
        use windows::Graphics::DirectX::DirectXPixelFormat;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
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

        let content_size = frame.ContentSize().ok();

        let copied = unsafe {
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
            // 先校验真实 ContentSize 防止最小化 (0x0) 窗口被 .max(2) 绕过拉成 2x2 废像素满屏
            if let Some(cs) = content_size {
                if cs.Width < 2 || cs.Height < 2 {
                    return false;
                }
            }
            let eff_w = content_size
                .map(|s| (s.Width as u32).min(desc.Width))
                .unwrap_or(desc.Width);
            let eff_h = content_size
                .map(|s| (s.Height as u32).min(desc.Height))
                .unwrap_or(desc.Height);
            if eff_w < 2 || eff_h < 2 {
                return false;
            }

            // 对物理承载纹理采用 256px 水位桶 + 滞回缩容（避免拖拽重建，同时防止拉超 4K 后永久锁死或长时占大显存）：
            // - 扩容立即触发；
            // - 曾超 4096px 回落至 <=4096px 时立即缩容；
            // - 窗口缩小至不足桶尺寸一半持续 2 秒后平滑缩容。
            let (cur_gw, cur_gh) = wgc.gpu_src_size;
            let need_grow = wgc.gpu_src_tex.is_none() || cur_gw < eff_w || cur_gh < eff_h;
            let recover_from_over_4k =
                (cur_gw > 4096 && eff_w <= 4096) || (cur_gh > 4096 && eff_h <= 4096);
            let is_under_half = cur_gw > 512 && eff_w.saturating_mul(2) < cur_gw
                || cur_gh > 512 && eff_h.saturating_mul(2) < cur_gh;
            let need_shrink = if recover_from_over_4k {
                wgc.under_half_since = None;
                true
            } else if is_under_half {
                let since = *wgc.under_half_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_secs(2) {
                    wgc.under_half_since = None;
                    true
                } else {
                    false
                }
            } else {
                wgc.under_half_since = None;
                false
            };

            if need_grow || need_shrink {
                let target_w = if need_shrink { eff_w } else { eff_w.max(cur_gw) };
                let target_h = if need_shrink { eff_h } else { eff_h.max(cur_gh) };
                let bucket_w = target_w.div_ceil(256).max(1) * 256;
                let bucket_h = target_h.div_ceil(256).max(1) * 256;
                let mut gdesc = desc;
                gdesc.Width = bucket_w;
                gdesc.Height = bucket_h;
                gdesc.Usage = D3D11_USAGE_DEFAULT;
                gdesc.BindFlags =
                    (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
                gdesc.CPUAccessFlags = 0;
                gdesc.MiscFlags = 0;
                let mut gt = None;
                if wgc
                    .d3d_device
                    .CreateTexture2D(&gdesc, None, Some(&mut gt))
                    .is_err()
                {
                    gdesc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                    if wgc
                        .d3d_device
                        .CreateTexture2D(&gdesc, None, Some(&mut gt))
                        .is_err()
                    {
                        return false;
                    }
                }
                wgc.gpu_src_tex = gt;
                wgc.gpu_src_size = (bucket_w, bucket_h);
                if let Some(ref mut vp) = wgc.gpu_vp {
                    vp.invalidate_cache();
                }
            }

            if let Some(gpu_dst) = wgc.gpu_src_tex.as_ref() {
                let (gw, gh) = wgc.gpu_src_size;
                let src_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: eff_w,
                    bottom: eff_h,
                    back: 1,
                };
                wgc.d3d_ctx
                    .CopySubresourceRegion(gpu_dst, 0, 0, 0, 0, &tex, 0, Some(&src_box));

                // 2px 同色边缘护栏（VRAM->VRAM 极窄条拷贝）：
                // 彻底阻断窗口缩小后桶内残留旧亮色脏像素在 GPU 双线性缩放时渗入有效区右/底边缘！
                if eff_w < gw {
                    let right_col = D3D11_BOX {
                        left: eff_w - 1,
                        top: 0,
                        front: 0,
                        right: eff_w,
                        bottom: eff_h,
                        back: 1,
                    };
                    for dx in 0..2u32 {
                        let dst_x = eff_w + dx;
                        if dst_x < gw {
                            wgc.d3d_ctx.CopySubresourceRegion(
                                gpu_dst,
                                0,
                                dst_x,
                                0,
                                0,
                                &tex,
                                0,
                                Some(&right_col),
                            );
                        }
                    }
                }
                if eff_h < gh {
                    let bottom_row = D3D11_BOX {
                        left: 0,
                        top: eff_h - 1,
                        front: 0,
                        right: eff_w,
                        bottom: eff_h,
                        back: 1,
                    };
                    for dy in 0..2u32 {
                        let dst_y = eff_h + dy;
                        if dst_y < gh {
                            wgc.d3d_ctx.CopySubresourceRegion(
                                gpu_dst,
                                0,
                                0,
                                dst_y,
                                0,
                                &tex,
                                0,
                                Some(&bottom_row),
                            );
                        }
                    }
                }
                if eff_w < gw && eff_h < gh {
                    let corner = D3D11_BOX {
                        left: eff_w - 1,
                        top: eff_h - 1,
                        front: 0,
                        right: eff_w,
                        bottom: eff_h,
                        back: 1,
                    };
                    for dy in 0..2u32 {
                        for dx in 0..2u32 {
                            let (dst_x, dst_y) = (eff_w + dx, eff_h + dy);
                            if dst_x < gw && dst_y < gh {
                                wgc.d3d_ctx.CopySubresourceRegion(
                                    gpu_dst,
                                    0,
                                    dst_x,
                                    dst_y,
                                    0,
                                    &tex,
                                    0,
                                    Some(&corner),
                                );
                            }
                        }
                    }
                }

                wgc.staging_dirty = true;
                wgc.gpu_vp_dirty = true;
                self.width = eff_w;
                self.height = eff_h;
                // WGC 成功产出真实纹理后释放任何首帧回退暂存
                if !self.fallback_bgra.is_empty() {
                    self.fallback_bgra = Vec::new();
                }
                true
            } else {
                false
            }
        };

        // 释放当前帧引用后，若目标窗口发生拉伸/缩放，立即 Recreate 帧池对齐新窗口尺寸防裁切
        drop(frame);
        if let Some(cs) = content_size {
            if cs.Width >= 2
                && cs.Height >= 2
                && (cs.Width != wgc.pool_size.Width || cs.Height != wgc.pool_size.Height)
                && wgc
                    .frame_pool
                    .Recreate(
                        &wgc.winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        2,
                        cs,
                    )
                    .is_ok()
            {
                wgc.pool_size = cs;
            }
        }
        copied
    }

    fn sync_wgc_gpu_to_staging_if_needed(&mut self) -> bool {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };

        let Some(wgc) = self.wgc.as_mut() else {
            return false;
        };
        let Some(gpu_tex) = wgc.gpu_src_tex.as_ref() else {
            return false;
        };
        let (gw, gh) = wgc.gpu_src_size;
        let copy_w = self.width.clamp(2, gw.max(2));
        let copy_h = self.height.clamp(2, gh.max(2));
        if !wgc.staging_dirty && wgc.staging_size == (copy_w, copy_h) && wgc.staging.is_some() {
            return true;
        }
        unsafe {
            // Staging 精确按当前窗口有效尺寸 (copy_w, copy_h) 分配与局部拷贝，杜绝缩窗后每次搬运整桶 35MB 废像素
            if wgc.staging_size != (copy_w, copy_h) || wgc.staging.is_none() {
                let mut sdesc = D3D11_TEXTURE2D_DESC::default();
                gpu_tex.GetDesc(&mut sdesc);
                sdesc.Width = copy_w;
                sdesc.Height = copy_h;
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut st = None;
                if wgc
                    .d3d_device
                    .CreateTexture2D(&sdesc, None, Some(&mut st))
                    .is_err()
                {
                    return false;
                }
                wgc.staging = st;
                wgc.staging_size = (copy_w, copy_h);
            }
            if let Some(staging) = wgc.staging.as_ref() {
                let copy_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: copy_w,
                    bottom: copy_h,
                    back: 1,
                };
                wgc.d3d_ctx
                    .CopySubresourceRegion(staging, 0, 0, 0, 0, gpu_tex, 0, Some(&copy_box));
                wgc.staging_dirty = false;
                return true;
            }
        }
        false
    }

    fn convert_from_wgc_staging(
        &mut self,
        dw: u32,
        dh: u32,
        need_nv12: bool,
        want_preview: bool,
    ) -> Option<Vec<u8>> {
        use windows::Win32::Graphics::Direct3D11::{D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ};

        let w = self.width.max(2);
        let h = self.height.max(2);
        let wgc = self.wgc.as_ref()?;
        let staging = wgc.staging.as_ref()?;
        let (tex_w, tex_h) = wgc.staging_size;
        if tex_w < w || tex_h < h {
            return None;
        }

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if wgc
                .d3d_ctx
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return None;
            }
            let pitch = mapped.RowPitch as usize;
            if mapped.pData.is_null() || pitch < (w as usize) * 4 {
                wgc.d3d_ctx.Unmap(staging, 0);
                return None;
            }
            let slice = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (h as usize));
            if need_nv12 {
                bgra_to_nv12_scaled_into(slice, w, h, pitch, dw, dh, &mut self.cached_nv12);
                self.cached_nv12_dims = (w, h, dw, dh);
            }
            let preview = if want_preview {
                Some(downsample_bgra_to_rgba(slice, w, h, pitch, 320, 180))
            } else {
                None
            };
            wgc.d3d_ctx.Unmap(staging, 0);
            preview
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
            let w = (rect.right - rect.left).max(2);
            let h = (rect.bottom - rect.top).max(2);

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
                self.fallback_bgra.resize((w as usize) * (h as usize) * 4, 255);
                let _ = GetDIBits(
                    hdc_mem,
                    hbm,
                    0,
                    h as u32,
                    Some(self.fallback_bgra.as_mut_ptr() as *mut _),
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
    ) -> Result<(CapturedFrameView<'_>, Option<Vec<u8>>), CaptureError> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        unsafe {
            if !IsWindow(Some(HWND(self.hwnd_raw as *mut _))).as_bool() {
                return Err(CaptureError::TargetGone);
            }
        }

        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);

        if black_mask {
            make_black_nv12_into(dw, dh, &mut self.black_nv12);
            return Ok((
                CapturedFrameView {
                    width: dw,
                    height: dh,
                    pts_us,
                    nv12: &self.black_nv12,
                    is_hdr_tonemapped: false,
                    is_black_mask: true,
                    content_updated: false,
                },
                None,
            ));
        }

        let updated = if self.wgc.is_some() {
            let got = self.grab_wgc_to_staging();
            if got {
                self.got_wgc_frame = true;
                true
            } else if !self.got_wgc_frame
                && self.last_fallback_grab.elapsed() >= Duration::from_millis(33)
            {
                self.last_fallback_grab = Instant::now();
                self.grab_print_window_fallback()
            } else {
                false
            }
        } else if self.last_fallback_grab.elapsed() >= Duration::from_millis(33) {
            // PrintWindow 跨进程合成开销较高，限频 30fps 并复用缓存帧，彻底避免阻塞拉低至 4~7fps
            self.last_fallback_grab = Instant::now();
            self.grab_print_window_fallback()
        } else {
            false
        };

        let w = self.width.max(2);
        let h = self.height.max(2);
        let need_nv12 =
            updated || self.cached_nv12.is_empty() || self.cached_nv12_dims != (w, h, dw, dh);

        let has_wgc_gpu = self.wgc.as_ref().is_some_and(|s| s.gpu_src_tex.is_some());
        let preview = if has_wgc_gpu {
            if (need_nv12 || want_preview) && self.sync_wgc_gpu_to_staging_if_needed() {
                self.convert_from_wgc_staging(dw, dh, need_nv12, want_preview)
            } else {
                None
            }
        } else {
            let pitch = (w as usize) * 4;
            if self.fallback_bgra.len() < pitch * (h as usize) {
                self.fallback_bgra.resize(pitch * (h as usize), 0);
            }
            if need_nv12 {
                bgra_to_nv12_scaled_into(
                    &self.fallback_bgra,
                    w,
                    h,
                    pitch,
                    dw,
                    dh,
                    &mut self.cached_nv12,
                );
                self.cached_nv12_dims = (w, h, dw, dh);
            }
            if want_preview {
                Some(downsample_bgra_to_rgba(
                    &self.fallback_bgra,
                    w,
                    h,
                    pitch,
                    320,
                    180,
                ))
            } else {
                None
            }
        };

        // 若因瞬态映射失败或目标分辨率变化导致 cached_nv12 长度不符，填充安全黑屏兜底并复位 dims
        let expected_nv12 = (dw as usize) * (dh as usize) * 3 / 2;
        if self.cached_nv12.len() != expected_nv12 {
            make_black_nv12_into(dw, dh, &mut self.cached_nv12);
            self.cached_nv12_dims = (0, 0, 0, 0);
        }

        Ok((
            CapturedFrameView {
                width: dw,
                height: dh,
                pts_us,
                nv12: &self.cached_nv12,
                is_hdr_tonemapped: false,
                is_black_mask: false,
                content_updated: updated,
            },
            preview,
        ))
    }

    fn d3d11_device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        self.wgc
            .as_ref()
            .filter(|s| s.gpu_vp.is_some())
            .map(|s| &s.d3d_device)
    }

    fn next_gpu_nv12_frame(
        &mut self,
        target_w: u32,
        target_h: u32,
        black_mask: bool,
        want_preview: bool,
    ) -> Option<GpuNv12FrameResult<'_>> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;

        unsafe {
            if !IsWindow(Some(HWND(self.hwnd_raw as *mut _))).as_bool() {
                return Some(Err(CaptureError::TargetGone));
            }
        }

        if self.wgc.as_ref().is_none_or(|w| w.gpu_vp.is_none()) {
            return None;
        }

        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);

        if black_mask {
            let vp = self.wgc.as_mut()?.gpu_vp.as_mut()?;
            return Some(vp.black_nv12_texture(dw, dh).map(|t| (t, false, None)));
        }

        let updated = self.grab_wgc_to_staging();
        if updated {
            self.got_wgc_frame = true;
        }
        // 若 WGC 尚未吐出首帧（如最小化或特殊 GDI 窗口正在走 PrintWindow 回退），让上层走 CPU 路径直到 WGC 显存帧就绪
        if self.wgc.as_ref().is_none_or(|w| w.gpu_src_tex.is_none()) {
            return None;
        }

        let preview = if want_preview && self.sync_wgc_gpu_to_staging_if_needed() {
            self.convert_from_wgc_staging(dw, dh, false, true)
        } else {
            None
        };

        let (sw, sh) = (self.width.max(2), self.height.max(2));
        let wgc = self.wgc.as_mut()?;
        let src_tex = wgc.gpu_src_tex.as_ref()?.clone();
        let reuse_prev = !updated && !wgc.gpu_vp_dirty;
        let was_dirty = wgc.gpu_vp_dirty;
        let vp = wgc.gpu_vp.as_mut()?;
        match vp.convert_to_nv12(&src_tex, sw, sh, dw, dh, reuse_prev) {
            Ok(nv12_tex) => {
                wgc.gpu_vp_dirty = false;
                Some(Ok((nv12_tex, updated || was_dirty, preview)))
            }
            Err(CaptureError::Unsupported) => None,
            Err(e) => Some(Err(e)),
        }
    }
}
