//! 基于 DXGI Desktop Duplication 的多显示器整屏低开销捕获（支持设备名精确匹配、Map 内零中转直转 NV12、Win11 HDR 校准与黑屏遮罩）

use crate::convert::{
    bgra_to_nv12_scaled_into, downsample_bgra_to_rgba, make_black_nv12_into,
    rgba16f_hdr_to_bgra8_sdr,
};
#[cfg(windows)]
use crate::gpu_vp::D3d11GpuVideoProcessor;
use crate::source::{CaptureError, CapturedFrameView, GpuNv12FrameResult, VideoCaptureSource};

#[cfg(windows)]
pub struct DxgiMonitorCapturer {
    monitor_index: usize,
    device_name: Option<String>,
    title: String,
    width: u32,
    height: u32,
    is_hdr: bool,
    // 严格遵守 D3D11 COM 生命周期顺序：所有子资源先于 context 与 device 析构
    duplication: Option<windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication>,
    gpu_vp: Option<D3d11GpuVideoProcessor>,
    gpu_src_tex: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    gpu_src_desc: Option<(u32, u32, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)>,
    gpu_vp_dirty: bool,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    staging_desc: Option<(u32, u32, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT)>,
    staging_dirty: bool,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    hdr_bgra_scratch: Vec<u8>,
    cached_nv12: Vec<u8>,
    cached_nv12_dims: (u32, u32, u32, u32),
    black_nv12: Vec<u8>,
}

#[cfg(windows)]
impl Drop for DxgiMonitorCapturer {
    fn drop(&mut self) {
        // 先显式释放所有 D3D11/DXGI 子资源，再清空管线状态并 Flush，确保 COM 引用干净退场
        self.duplication = None;
        self.gpu_vp = None;
        self.gpu_src_tex = None;
        self.staging = None;
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

#[cfg(windows)]
// D3D11 设备对象仅在捕获专用工作线程内持有与驱动，支持跨线程移交所有权
unsafe impl Send for DxgiMonitorCapturer {}

#[cfg(windows)]
impl DxgiMonitorCapturer {
    unsafe fn find_adapter_and_output(
        monitor_index: usize,
        device_name: Option<&str>,
    ) -> Result<
        (
            windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
            windows::Win32::Graphics::Dxgi::IDXGIOutput,
            Option<String>,
        ),
        CaptureError,
    > {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

        let factory: IDXGIFactory1 = CreateDXGIFactory1()
            .map_err(|e| CaptureError::Platform(format!("CreateDXGIFactory1 失败: {e}")))?;

        let mut cur_idx = 0usize;
        let mut exact_match = None;
        let mut index_fallback = None;
        let mut resolved_dev_name = device_name.map(str::to_string);
        let mut adapter_idx = 0u32;

        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            adapter_idx += 1;
            let mut out_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(out_idx) {
                out_idx += 1;
                let out_name = output.GetDesc().ok().map(|d| {
                    let len = d
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(d.DeviceName.len());
                    String::from_utf16_lossy(&d.DeviceName[..len])
                });

                if let (Some(target), Some(ref actual)) = (device_name, &out_name) {
                    if actual.eq_ignore_ascii_case(target) {
                        resolved_dev_name = Some(actual.clone());
                        exact_match = Some((adapter.clone(), output));
                        break;
                    }
                }
                if cur_idx == monitor_index && index_fallback.is_none() {
                    index_fallback = Some((adapter.clone(), output, out_name));
                }
                cur_idx += 1;
            }
            if exact_match.is_some() {
                break;
            }
        }

        if let Some((a, o)) = exact_match {
            Ok((a, o, resolved_dev_name))
        } else if let Some((a, o, name_opt)) = index_fallback {
            if resolved_dev_name.is_none() {
                resolved_dev_name = name_opt;
            }
            Ok((a, o, resolved_dev_name))
        } else {
            Err(CaptureError::TargetGone)
        }
    }

    unsafe fn duplicate_output_on_device(
        output: &windows::Win32::Graphics::Dxgi::IDXGIOutput,
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication, CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        use windows::Win32::Graphics::Dxgi::{IDXGIOutput1, IDXGIOutput5};

        // 优先通过 IDXGIOutput5 请求同时支持 HDR16F 与 SDR BGRA8，防止 HDR 桌面直接被截断过曝
        if let Ok(out5) = output.cast::<IDXGIOutput5>() {
            let fmts = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM];
            if let Ok(dup) = out5.DuplicateOutput1(device, 0, &fmts) {
                return Ok(dup);
            }
        }
        let out1: IDXGIOutput1 = output
            .cast()
            .map_err(|e| CaptureError::Platform(format!("cast IDXGIOutput1 失败: {e}")))?;
        out1.DuplicateOutput(device)
            .map_err(|e| CaptureError::Platform(format!("DuplicateOutput 失败: {e}")))
    }

    pub fn open(
        monitor_index: usize,
        device_name: Option<&str>,
        title: String,
    ) -> Result<Self, CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            D3D11_SDK_VERSION,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        use windows::Win32::Graphics::Dxgi::IDXGIOutput6;

        unsafe {
            let (adapter, output, resolved_dev_name) =
                Self::find_adapter_and_output(monitor_index, device_name)?;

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
            if D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .is_err()
            {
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
            }

            let device = device.ok_or_else(|| CaptureError::Platform("D3D11Device 为空".into()))?;
            let context =
                context.ok_or_else(|| CaptureError::Platform("D3D11DeviceContext 为空".into()))?;

            let duplication = Self::duplicate_output_on_device(&output, &device)?;
            let gpu_vp = D3d11GpuVideoProcessor::new(&device, &context).ok();

            let mut cap = Self {
                monitor_index,
                device_name: resolved_dev_name,
                title,
                width,
                height,
                is_hdr,
                duplication: Some(duplication),
                gpu_vp,
                gpu_src_tex: None,
                gpu_src_desc: None,
                gpu_vp_dirty: true,
                staging: None,
                staging_desc: None,
                staging_dirty: false,
                context,
                device,
                hdr_bgra_scratch: Vec::new(),
                cached_nv12: Vec::new(),
                cached_nv12_dims: (0, 0, 0, 0),
                black_nv12: Vec::new(),
            };
            // 打开后仅调用无递归单次抓取预取首帧桌面快照，绝不反向递归调用 recreate_duplication
            let _ = cap.acquire_once_to_gpu(60);
            Ok(cap)
        }
    }

    /// 遇到 UAC 弹窗、锁屏恢复、分辨率/HDR 热切换触发 ACCESS_LOST 时：
    /// 1) 驱动健康（device_healthy == true）时优先复用现有 `self.device` 原位重建 `IDXGIOutputDuplication`，
    ///    若安全桌面暂报 E_ACCESSDENIED 则保留 `self.device` 与 `self.gpu_vp` 直接返回 `AccessLost`，解锁后 100% 原位恢复 GPU 直通；
    /// 2) 仅当驱动真正丢失（DEVICE_REMOVED/RESET）时才重建整套 `ID3D11Device`，且仅在 `Self::open` 成功后才原子替换 `*self`。
    fn recreate_duplication(&mut self) -> Result<(), CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        use windows::Win32::Graphics::Dxgi::IDXGIOutput6;

        // 先显式释放旧 IDXGIOutputDuplication COM 实例，并立即失效 GPU/CPU 旧帧缓存杜绝幽灵旧帧
        self.duplication = None;
        self.gpu_src_tex = None;
        self.gpu_src_desc = None;
        self.gpu_vp_dirty = true;
        self.staging = None;
        self.staging_desc = None;
        self.staging_dirty = false;
        self.cached_nv12_dims = (0, 0, 0, 0);
        if let Some(ref mut vp) = self.gpu_vp {
            vp.invalidate_cache();
        }

        unsafe {
            self.context.Flush();
            let device_healthy = self.device.GetDeviceRemovedReason().is_ok();
            if device_healthy {
                let (_, output, resolved_name) = match Self::find_adapter_and_output(
                    self.monitor_index,
                    self.device_name.as_deref(),
                ) {
                    Ok(found) => found,
                    Err(CaptureError::TargetGone) => return Err(CaptureError::TargetGone),
                    Err(_) => return Err(CaptureError::AccessLost),
                };

                if let Ok(dup) = Self::duplicate_output_on_device(&output, &self.device) {
                    if let Ok(desc) = output.GetDesc() {
                        let r = desc.DesktopCoordinates;
                        self.width = (r.right - r.left).unsigned_abs().max(2);
                        self.height = (r.bottom - r.top).unsigned_abs().max(2);
                    }
                    self.is_hdr = output
                        .cast::<IDXGIOutput6>()
                        .ok()
                        .and_then(|o6| o6.GetDesc1().ok())
                        .is_some_and(|d| {
                            d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        });
                    if resolved_name.is_some() {
                        self.device_name = resolved_name;
                    }
                    self.duplication = Some(dup);
                    if self.gpu_vp.is_none() {
                        self.gpu_vp = D3d11GpuVideoProcessor::new(&self.device, &self.context).ok();
                    }
                    // 无递归单次预抓首帧，确保锁屏/分辨率恢复后下一帧立即渲染新画面
                    let _ = self.acquire_once_to_gpu(60);
                    tracing::info!(
                        "DXGI OutputDuplication 已在原 D3D11Device 上原位无缝重建 ({}x{}, HDR={})",
                        self.width,
                        self.height,
                        self.is_hdr
                    );
                    return Ok(());
                }

                // 驱动健康但当前处于 UAC / 锁屏安全桌面导致 E_ACCESSDENIED：
                // 完整保留 self.device 与 self.gpu_vp，等待安全桌面退出后下一次重试原位满血恢复！
                return Err(CaptureError::AccessLost);
            }
        }

        // 仅在真正发生显卡驱动 DEVICE_REMOVED / RESET 时重建整套设备，且仅成功后原子替换 *self
        let rebuilt = Self::open(
            self.monitor_index,
            self.device_name.as_deref(),
            self.title.clone(),
        )?;
        *self = rebuilt;
        Ok(())
    }

    /// 纯单次无递归捕获桌面帧并执行 VRAM->VRAM 拷贝（绝不调用 `recreate_duplication`，数学上杜绝互递归栈溢出）
    fn acquire_once_to_gpu(&mut self, timeout_ms: u32) -> Result<bool, CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
        use windows::Win32::Graphics::Dxgi::{
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        };

        let Some(dup) = self.duplication.as_ref() else {
            return Err(CaptureError::AccessLost);
        };

        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            let res = dup.AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);

            if let Err(err) = res {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(false);
                }
                if err.code() == DXGI_ERROR_ACCESS_LOST {
                    return Err(CaptureError::AccessLost);
                }
                return Err(CaptureError::Platform(format!("AcquireNextFrame 失败: {err}")));
            }

            let Some(res_obj) = resource else {
                let _ = dup.ReleaseFrame();
                return Ok(false);
            };

            let tex: ID3D11Texture2D = match res_obj.cast() {
                Ok(t) => t,
                Err(e) => {
                    let _ = dup.ReleaseFrame();
                    return Err(CaptureError::Platform(format!("转换桌面纹理失败: {e}")));
                }
            };

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);

            if self.gpu_src_desc != Some((desc.Width, desc.Height, desc.Format)) {
                let mut gdesc = desc;
                gdesc.Usage = D3D11_USAGE_DEFAULT;
                gdesc.BindFlags =
                    (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
                gdesc.CPUAccessFlags = 0;
                gdesc.MiscFlags = 0;
                let mut gt = None;
                if self
                    .device
                    .CreateTexture2D(&gdesc, None, Some(&mut gt))
                    .is_err()
                {
                    gdesc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                    self.device
                        .CreateTexture2D(&gdesc, None, Some(&mut gt))
                        .map_err(|e| {
                            let _ = dup.ReleaseFrame();
                            CaptureError::Platform(format!("CreateTexture2D gpu_src 失败: {e}"))
                        })?;
                }
                self.gpu_src_tex = gt;
                self.gpu_src_desc = Some((desc.Width, desc.Height, desc.Format));
                self.width = desc.Width;
                self.height = desc.Height;
                self.is_hdr = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
                if !self.is_hdr {
                    self.hdr_bgra_scratch = Vec::new();
                }
                if let Some(ref mut vp) = self.gpu_vp {
                    vp.invalidate_cache();
                }
            }

            if let Some(gpu_dst) = self.gpu_src_tex.as_ref() {
                self.context.CopyResource(gpu_dst, &tex);
                self.staging_dirty = true;
                self.gpu_vp_dirty = true;
            }
            let _ = dup.ReleaseFrame();
            Ok(true)
        }
    }

    /// 顶层抓取入口：遇 `ACCESS_LOST` 至多尝试 1 次 `recreate_duplication()`，随后直接返回由调用方退避
    fn acquire_to_gpu(&mut self, timeout_ms: u32) -> Result<bool, CaptureError> {
        if self.duplication.is_none() {
            return match self.recreate_duplication() {
                Ok(()) => Err(CaptureError::AccessLost),
                Err(CaptureError::TargetGone) => Err(CaptureError::TargetGone),
                Err(_) => Err(CaptureError::AccessLost),
            };
        }
        match self.acquire_once_to_gpu(timeout_ms) {
            Ok(updated) => Ok(updated),
            Err(CaptureError::AccessLost) => match self.recreate_duplication() {
                Err(CaptureError::TargetGone) => Err(CaptureError::TargetGone),
                _ => Err(CaptureError::AccessLost),
            },
            Err(e) => Err(e),
        }
    }

    /// 仅在需要 CPU 切片回退或每 500ms 抽取一次 320x180 缩略图时，按需将 gpu_src_tex 同步至 Staging
    fn sync_gpu_to_staging_if_needed(&mut self) -> Result<(), CaptureError> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };

        let Some((w, h, fmt)) = self.gpu_src_desc else {
            return Ok(());
        };
        if !self.staging_dirty && self.staging_desc == Some((w, h, fmt)) && self.staging.is_some() {
            return Ok(());
        }
        let Some(gpu_tex) = self.gpu_src_tex.as_ref() else {
            return Ok(());
        };

        unsafe {
            if self.staging_desc != Some((w, h, fmt)) || self.staging.is_none() {
                let mut sdesc = D3D11_TEXTURE2D_DESC::default();
                gpu_tex.GetDesc(&mut sdesc);
                sdesc.Usage = D3D11_USAGE_STAGING;
                sdesc.BindFlags = 0;
                sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                sdesc.MiscFlags = 0;
                let mut st = None;
                self.device
                    .CreateTexture2D(&sdesc, None, Some(&mut st))
                    .map_err(|e| {
                        CaptureError::Platform(format!("CreateTexture2D staging 失败: {e}"))
                    })?;
                self.staging = st;
                self.staging_desc = Some((w, h, fmt));
            }
            if let Some(staging) = self.staging.as_ref() {
                self.context.CopyResource(staging, gpu_tex);
                self.staging_dirty = false;
            }
        }
        Ok(())
    }

    /// 在 Map(staging) 作用域内直接完成 BGRA/HDR16F -> NV12 与可选 320x180 缩略图转换（SDR 全程零中转缓冲）
    fn convert_from_staging(
        &mut self,
        dw: u32,
        dh: u32,
        need_nv12: bool,
        want_preview: bool,
    ) -> Result<Option<Vec<u8>>, CaptureError> {
        use windows::Win32::Graphics::Direct3D11::{D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;

        let Some((w, h, fmt)) = self.staging_desc else {
            if need_nv12 {
                make_black_nv12_into(dw, dh, &mut self.cached_nv12);
                self.cached_nv12_dims = (0, 0, 0, 0);
            }
            return Ok(None);
        };
        let Some(staging) = self.staging.as_ref() else {
            if need_nv12 {
                make_black_nv12_into(dw, dh, &mut self.cached_nv12);
                self.cached_nv12_dims = (0, 0, 0, 0);
            }
            return Ok(None);
        };

        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| CaptureError::Platform(format!("Map staging 失败: {e}")))?;

            let pitch = mapped.RowPitch as usize;
            let min_row_bytes = (w as usize)
                * if fmt == DXGI_FORMAT_R16G16B16A16_FLOAT {
                    8
                } else {
                    4
                };
            if mapped.pData.is_null() || pitch < min_row_bytes {
                self.context.Unmap(staging, 0);
                return Err(CaptureError::Platform(
                    "DXGI Staging 映射地址或行距异常".into(),
                ));
            }
            let raw_slice =
                std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (h as usize));

            let preview = if fmt == DXGI_FORMAT_R16G16B16A16_FLOAT {
                let tight_pitch = (w as usize) * 4;
                if need_nv12 || self.hdr_bgra_scratch.len() != tight_pitch * (h as usize) {
                    rgba16f_hdr_to_bgra8_sdr(raw_slice, pitch, w, h, &mut self.hdr_bgra_scratch);
                }
                if need_nv12 {
                    bgra_to_nv12_scaled_into(
                        &self.hdr_bgra_scratch,
                        w,
                        h,
                        tight_pitch,
                        dw,
                        dh,
                        &mut self.cached_nv12,
                    );
                    self.cached_nv12_dims = (w, h, dw, dh);
                }
                if want_preview {
                    Some(downsample_bgra_to_rgba(
                        &self.hdr_bgra_scratch,
                        w,
                        h,
                        tight_pitch,
                        320,
                        180,
                    ))
                } else {
                    None
                }
            } else {
                if need_nv12 {
                    bgra_to_nv12_scaled_into(raw_slice, w, h, pitch, dw, dh, &mut self.cached_nv12);
                    self.cached_nv12_dims = (w, h, dw, dh);
                }
                if want_preview {
                    Some(downsample_bgra_to_rgba(raw_slice, w, h, pitch, 320, 180))
                } else {
                    None
                }
            };

            self.context.Unmap(staging, 0);
            Ok(preview)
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
    ) -> Result<(CapturedFrameView<'_>, Option<Vec<u8>>), CaptureError> {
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

        // 4ms 低阻塞抓取最新桌面帧：显式透传 AccessLost 与 TargetGone，不再吞错导致副屏拔出无感知
        let updated = match self.acquire_to_gpu(4) {
            Ok(u) => u,
            Err(CaptureError::AccessLost) => return Err(CaptureError::AccessLost),
            Err(CaptureError::TargetGone) => return Err(CaptureError::TargetGone),
            Err(_) => false,
        };
        let need_nv12 = updated
            || self.cached_nv12.is_empty()
            || self.cached_nv12_dims != (self.width, self.height, dw, dh);

        let preview = if need_nv12 || want_preview {
            self.sync_gpu_to_staging_if_needed()?;
            self.convert_from_staging(dw, dh, need_nv12, want_preview)?
        } else {
            None
        };

        Ok((
            CapturedFrameView {
                width: dw,
                height: dh,
                pts_us,
                nv12: &self.cached_nv12,
                is_hdr_tonemapped: self.is_hdr,
                is_black_mask: false,
                content_updated: updated,
            },
            preview,
        ))
    }

    fn d3d11_device(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11Device> {
        // HDR 桌面走 64KB ACES 色调映射 CPU NV12 路径；若未启用 GPU VP 则绝不向 MFT 暴露 D3D11Device（防 AMD AMF/QSV 拒收内存帧）
        if self.is_hdr || self.gpu_vp.is_none() {
            None
        } else {
            Some(&self.device)
        }
    }

    fn next_gpu_nv12_frame(
        &mut self,
        target_w: u32,
        target_h: u32,
        black_mask: bool,
        want_preview: bool,
    ) -> Option<GpuNv12FrameResult<'_>> {
        // Win11 HDR scRGB (RGBA16F) 保留走 64KB ACES 肩部压缩 LUT 校准以防部分显卡线性直切过曝；SDR BGRA8 100% 走全 GPU 零回读
        if self.is_hdr || self.gpu_vp.is_none() {
            return None;
        }
        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);

        if black_mask {
            let vp = self.gpu_vp.as_mut()?;
            return Some(
                vp.black_nv12_texture(dw, dh)
                    .map(|tex| (tex, false, None)),
            );
        }

        let updated = match self.acquire_to_gpu(4) {
            Ok(u) => u,
            Err(CaptureError::AccessLost) => return Some(Err(CaptureError::AccessLost)),
            Err(CaptureError::TargetGone) => return Some(Err(CaptureError::TargetGone)),
            Err(_) => false,
        };
        // 运行期间若 Win11 动态开启 HDR/ACM 导致当帧像素格式切为 RGBA16F，立刻退回 64KB LUT 防止单帧过曝闪烁
        if self.is_hdr {
            return None;
        }

        let preview = if want_preview {
            let _ = self.sync_gpu_to_staging_if_needed();
            self.convert_from_staging(dw, dh, false, true)
                .ok()
                .flatten()
        } else {
            None
        };

        let Some(src_tex) = self.gpu_src_tex.as_ref().cloned() else {
            let vp = self.gpu_vp.as_mut()?;
            return Some(
                vp.black_nv12_texture(dw, dh)
                    .map(|tex| (tex, false, preview)),
            );
        };
        let (sw, sh) = (self.width, self.height);
        let reuse_prev = !updated && !self.gpu_vp_dirty;
        let was_dirty = self.gpu_vp_dirty;
        let vp = self.gpu_vp.as_mut()?;
        match vp.convert_to_nv12(&src_tex, sw, sh, dw, dh, reuse_prev) {
            Ok(nv12_tex) => {
                self.gpu_vp_dirty = false;
                Some(Ok((nv12_tex, updated || was_dirty, preview)))
            }
            Err(CaptureError::Unsupported) => None,
            Err(e) => Some(Err(e)),
        }
    }
}
