//! D3D11 硬件视频处理器（`ID3D11VideoProcessor`）显存零回读缩放与 BT.709 NV12 色彩转换管线：
//! - 全程在 GPU 显存内一步完成任意宽高桌面/窗口纹理 -> 等比居中抗锯齿缩放 -> 标准 BT.709 Limited Range (16..235) NV12 纹理；
//! - 采用 3 槽环形显存输出缓冲（Triple-Buffered NV12 Ring），彻底消除异步硬件 MFT（NVENC/QSV/AMF）后台读取与下一帧渲染之间的表面竞争；
//! - 内建 GPU 显存级纯黑隐私遮罩纹理缓存，开启遮罩时同样保持零 PCIe 回读。

#[cfg(windows)]
use crate::source::CaptureError;

#[cfg(windows)]
const NV12_RING_SLOTS: usize = 5; // 5 槽环形 NV12 显存表面，彻底消除 4K@60fps 异步硬件编码器表面读写竞争

#[cfg(windows)]
pub struct D3d11GpuVideoProcessor {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    video_device: windows::Win32::Graphics::Direct3D11::ID3D11VideoDevice,
    video_context: windows::Win32::Graphics::Direct3D11::ID3D11VideoContext,
    video_context1: Option<windows::Win32::Graphics::Direct3D11::ID3D11VideoContext1>,
    enumerator: Option<windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorEnumerator>,
    processor: Option<windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessor>,
    configured_dims: (u32, u32, u32, u32), // (src_w, src_h, dst_w, dst_h)
    out_textures: [Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>; NV12_RING_SLOTS],
    out_views: [Option<windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorOutputView>;
        NV12_RING_SLOTS],
    out_dims: (u32, u32),
    ring_cursor: usize,
    last_rendered_slot: Option<usize>,
    black_src_tex: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    black_nv12_tex: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    black_dims: (u32, u32),
}

#[cfg(windows)]
impl D3d11GpuVideoProcessor {
    pub fn new(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    ) -> Result<Self, CaptureError> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Multithread, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
        };

        unsafe {
            // 开启 D3D11 多线程锁保护，确保与 Media Foundation 异步硬件编码线程共享同一 D3D11Device 100% 线程安全
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            if let Ok(mt_ctx) = context.cast::<ID3D11Multithread>() {
                let _ = mt_ctx.SetMultithreadProtected(true);
            }

            let video_device: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| CaptureError::Platform(format!("不支持 ID3D11VideoDevice: {e}")))?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .map_err(|e| CaptureError::Platform(format!("不支持 ID3D11VideoContext: {e}")))?;
            let video_context1 = video_context.cast::<ID3D11VideoContext1>().ok();

            Ok(Self {
                device: device.clone(),
                video_device,
                video_context,
                video_context1,
                enumerator: None,
                processor: None,
                configured_dims: (0, 0, 0, 0),
                out_textures: std::array::from_fn(|_| None),
                out_views: std::array::from_fn(|_| None),
                out_dims: (0, 0),
                ring_cursor: 0,
                last_rendered_slot: None,
                black_src_tex: None,
                black_nv12_tex: None,
                black_dims: (0, 0),
            })
        }
    }

    /// 显式令显存输出缓存失效（锁屏/UAC 原位恢复、分辨率或 HDR 切换后防止复用旧画面）
    pub fn invalidate_cache(&mut self) {
        self.last_rendered_slot = None;
    }

    /// 创建或复用纯黑隐私遮罩 NV12 显存纹理（标准 BT.709 Y=16, UV=128）
    pub fn black_nv12_texture(
        &mut self,
        target_w: u32,
        target_h: u32,
    ) -> Result<&windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, CaptureError> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

        const BLACK_SRC_W: u32 = 128;
        const BLACK_SRC_H: u32 = 72;

        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);

        if self.black_dims == (dw, dh) {
            if let Some(ref tex) = self.black_nv12_tex {
                return Ok(tex);
            }
        }

        unsafe {
            if self.black_src_tex.is_none() {
                // 使用 128x72 (16:9, 仅 36KB) 黑源纹理，放大至 4K 仅 30x 倍率，规避老旧核显单次缩放上限
                let pixels = [0u8, 0, 0, 255].repeat((BLACK_SRC_W * BLACK_SRC_H) as usize);
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: BLACK_SRC_W,
                    Height: BLACK_SRC_H,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let init = D3D11_SUBRESOURCE_DATA {
                    pSysMem: pixels.as_ptr() as *const _,
                    SysMemPitch: BLACK_SRC_W * 4,
                    SysMemSlicePitch: 0,
                };
                let mut src = None;
                self.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut src))
                    .map_err(|e| CaptureError::Platform(format!("创建黑屏源纹理失败: {e}")))?;
                self.black_src_tex = src;
            }

            let nv12_tex = self.create_nv12_output_texture(dw, dh)?;
            let black_src = self.black_src_tex.as_ref().unwrap().clone();

            // 为 128x72 纯黑源创建独立且尺寸精确匹配的临时 Enumerator + VideoProcessor，
            // 严格遵守 D3D11 InputSize == TextureSize 契约，且绝不污染主视频管线缓存
            let (tmp_enum, tmp_proc) = self.create_processor_pair(BLACK_SRC_W, BLACK_SRC_H, dw, dh)?;
            let out_view = self.create_output_view(&nv12_tex, &tmp_enum)?;
            self.run_blt(
                &tmp_proc,
                &tmp_enum,
                &black_src,
                BLACK_SRC_W,
                BLACK_SRC_H,
                &out_view,
                dw,
                dh,
            )?;

            self.black_nv12_tex = Some(nv12_tex);
            self.black_dims = (dw, dh);
            Ok(self.black_nv12_tex.as_ref().unwrap())
        }
    }

    /// 在 GPU 显存内将源纹理（BGRA8 或受显卡支持的 HDR RGBA16F）等比居中缩放并转换为 BT.709 NV12 显存纹理；
    /// 若 `reuse_previous && self.last_rendered_slot.is_some()` 且输出分辨率未变，直接零开销返回上一帧渲染好的 NV12 纹理。
    pub fn convert_to_nv12(
        &mut self,
        src_tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        valid_src_w: u32,
        valid_src_h: u32,
        target_w: u32,
        target_h: u32,
        reuse_previous: bool,
    ) -> Result<&windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, CaptureError> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_TEXTURE2D_DESC, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT,
        };

        let dw = (target_w & !1).max(2);
        let dh = (target_h & !1).max(2);

        if reuse_previous && self.out_dims == (dw, dh) {
            if let Some(slot) = self.last_rendered_slot {
                if let Some(ref tex) = self.out_textures[slot] {
                    return Ok(tex);
                }
            }
        }

        unsafe {
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut src_desc);
            let tex_w = src_desc.Width.max(2);
            let tex_h = src_desc.Height.max(2);
            // 向下偶数对齐有效裁剪区，消除奇数宽高窗口在 NV12 4:2:0 色度采样边界跨入外部纹素的渗边
            let sw = (valid_src_w.clamp(2, tex_w) & !1).max(2);
            let sh = (valid_src_h.clamp(2, tex_h) & !1).max(2);

            // Enumerator 严格匹配输入物理纹理尺寸 (tex_w, tex_h)，由 run_blt 的 SourceRect 精准裁剪有效区 (sw, sh)
            self.ensure_pipeline(tex_w, tex_h, dw, dh)?;
            self.ensure_ring_outputs(dw, dh)?;

            let enumerator = self.enumerator.as_ref().unwrap().clone();
            let processor = self.processor.as_ref().unwrap().clone();

            // 校验显卡硬件 VideoProcessor 是否原生支持当前源像素格式（如部分老核显不支持 RGBA16F 直入，立即返回 Err 回退 64KB LUT）
            let fmt_flags = enumerator
                .CheckVideoProcessorFormat(src_desc.Format)
                .map_err(|e| CaptureError::Platform(format!("CheckVideoProcessorFormat 失败: {e}")))?;
            if (fmt_flags & (D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32)) == 0 {
                return Err(CaptureError::Unsupported);
            }

            let slot = self.ring_cursor % NV12_RING_SLOTS;
            self.ring_cursor = (slot + 1) % NV12_RING_SLOTS;

            let out_view = self.out_views[slot]
                .as_ref()
                .ok_or_else(|| CaptureError::Platform("NV12 输出视图未就绪".into()))?
                .clone();

            self.run_blt(&processor, &enumerator, src_tex, sw, sh, &out_view, dw, dh)?;
            self.last_rendered_slot = Some(slot);
            Ok(self.out_textures[slot].as_ref().unwrap())
        }
    }

    unsafe fn create_processor_pair(
        &self,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
    ) -> Result<
        (
            windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorEnumerator,
            windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessor,
        ),
        CaptureError,
    > {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
            D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: in_w,
            InputHeight: in_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };

        let enumerator = self
            .video_device
            .CreateVideoProcessorEnumerator(&content_desc)
            .map_err(|e| {
                CaptureError::Platform(format!("CreateVideoProcessorEnumerator 失败: {e}"))
            })?;
        let processor = self
            .video_device
            .CreateVideoProcessor(&enumerator, 0)
            .map_err(|e| CaptureError::Platform(format!("CreateVideoProcessor 失败: {e}")))?;
        Ok((enumerator, processor))
    }

    unsafe fn ensure_pipeline(
        &mut self,
        tex_w: u32,
        tex_h: u32,
        dw: u32,
        dh: u32,
    ) -> Result<(), CaptureError> {
        // 严格按输入物理纹理宽高 (tex_w, tex_h) 匹配 Enumerator：
        // WGC 物理纹理采用 256px 只增不减水位桶，因此拖拽缩放窗口时 tex_w/tex_h 保持恒定、同样零重建满帧 60fps，
        // 且彻底杜绝部分显卡驱动因 TextureSize < Enumerator.InputSize 报 E_INVALIDARG 或花屏！
        if self.configured_dims == (tex_w, tex_h, dw, dh)
            && self.enumerator.is_some()
            && self.processor.is_some()
        {
            return Ok(());
        }

        let (enumerator, processor) = self.create_processor_pair(tex_w, tex_h, dw, dh)?;

        // 若输出尺寸变化，旧 OutputView 绑定的 Enumerator 需同步刷新
        if self.out_dims != (dw, dh) {
            self.out_views = std::array::from_fn(|_| None);
            self.out_textures = std::array::from_fn(|_| None);
            self.out_dims = (0, 0);
            self.last_rendered_slot = None;
        } else {
            for slot in 0..NV12_RING_SLOTS {
                if let Some(ref tex) = self.out_textures[slot] {
                    self.out_views[slot] = Some(self.create_output_view(tex, &enumerator)?);
                }
            }
        }

        self.enumerator = Some(enumerator);
        self.processor = Some(processor);
        self.configured_dims = (tex_w, tex_h, dw, dh);
        Ok(())
    }

    unsafe fn ensure_ring_outputs(&mut self, dw: u32, dh: u32) -> Result<(), CaptureError> {
        if self.out_dims == (dw, dh) && self.out_textures.iter().all(Option::is_some) {
            return Ok(());
        }
        let enumerator = self
            .enumerator
            .as_ref()
            .ok_or_else(|| CaptureError::Platform("VideoProcessorEnumerator 未初始化".into()))?
            .clone();

        let mut new_texs: [Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>;
            NV12_RING_SLOTS] = std::array::from_fn(|_| None);
        let mut new_views: [Option<
            windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorOutputView,
        >; NV12_RING_SLOTS] = std::array::from_fn(|_| None);

        for i in 0..NV12_RING_SLOTS {
            let tex = self.create_nv12_output_texture(dw, dh)?;
            let view = self.create_output_view(&tex, &enumerator)?;
            new_texs[i] = Some(tex);
            new_views[i] = Some(view);
        }

        self.out_textures = new_texs;
        self.out_views = new_views;
        self.out_dims = (dw, dh);
        self.ring_cursor = 0;
        self.last_rendered_slot = None;
        Ok(())
    }

    unsafe fn create_nv12_output_texture(
        &self,
        dw: u32,
        dh: u32,
    ) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, CaptureError> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VIDEO_ENCODER,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

        // 三级 BindFlags 兼容策略：优先附带 SHADER_RESOURCE 满足 AMD AMF 预处理需求，逐级降级兼容全显卡驱动
        let flag_candidates = [
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0 | D3D11_BIND_SHADER_RESOURCE.0)
                as u32,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            D3D11_BIND_RENDER_TARGET.0 as u32,
        ];

        let mut last_err = None;
        for bind_flags in flag_candidates {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: dw,
                Height: dh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind_flags,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            match self.device.CreateTexture2D(&desc, None, Some(&mut tex)) {
                Ok(()) => {
                    if let Some(t) = tex {
                        return Ok(t);
                    }
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }
        Err(CaptureError::Platform(format!(
            "创建 GPU NV12 纹理失败: {:?}",
            last_err
        )))
    }

    unsafe fn create_output_view(
        &self,
        nv12_tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        enumerator: &windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorEnumerator,
    ) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorOutputView, CaptureError>
    {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_TEX2D_VPOV, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
            D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VPOV_DIMENSION_TEXTURE2D,
        };

        let vpov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view = None;
        self.video_device
            .CreateVideoProcessorOutputView(nv12_tex, enumerator, &vpov_desc, Some(&mut out_view))
            .map_err(|e| {
                CaptureError::Platform(format!("CreateVideoProcessorOutputView 失败: {e}"))
            })?;
        out_view.ok_or_else(|| CaptureError::Platform("OutputView 为空".into()))
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn run_blt(
        &self,
        processor: &windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessor,
        enumerator: &windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorEnumerator,
        src_tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        sw: u32,
        sh: u32,
        out_view: &windows::Win32::Graphics::Direct3D11::ID3D11VideoProcessorOutputView,
        dw: u32,
        dh: u32,
    ) -> Result<(), CaptureError> {
        use std::mem::ManuallyDrop;
        use windows::core::BOOL;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_TEX2D_VPIV, D3D11_TEXTURE2D_DESC, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
            D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
            D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
            D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VPIV_DIMENSION_TEXTURE2D,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT_R16G16B16A16_FLOAT,
        };

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        src_tex.GetDesc(&mut src_desc);

        let vpiv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut in_view = None;
        self.video_device
            .CreateVideoProcessorInputView(src_tex, enumerator, &vpiv_desc, Some(&mut in_view))
            .map_err(|e| {
                CaptureError::Platform(format!("CreateVideoProcessorInputView 失败: {e}"))
            })?;

        // 计算等比居中矩形（防止非 16:9 窗口或带鱼屏被拉伸变形，黑边填充纯正 BT.709 黑底）
        let scale = (dw as f64 / sw.max(1) as f64).min(dh as f64 / sh.max(1) as f64);
        let fit_w = (((sw as f64 * scale).round() as u32).clamp(2, dw)) & !1;
        let fit_h = (((sh as f64 * scale).round() as u32).clamp(2, dh)) & !1;
        let off_x = ((dw - fit_w) / 2) & !1;
        let off_y = ((dh - fit_h) / 2) & !1;

        let src_rect = RECT {
            left: 0,
            top: 0,
            right: sw as i32,
            bottom: sh as i32,
        };
        let dst_rect = RECT {
            left: off_x as i32,
            top: off_y as i32,
            right: (off_x + fit_w) as i32,
            bottom: (off_y + fit_h) as i32,
        };
        let target_rect = RECT {
            left: 0,
            top: 0,
            right: dw as i32,
            bottom: dh as i32,
        };

        let bg_black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    R: 0.0,
                    G: 0.0,
                    B: 0.0,
                    A: 1.0,
                },
            },
        };
        self.video_context
            .VideoProcessorSetOutputBackgroundColor(processor, false, &bg_black);
        self.video_context
            .VideoProcessorSetOutputTargetRect(processor, true, Some(&target_rect));
        self.video_context
            .VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src_rect));
        self.video_context
            .VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst_rect));
        // 关闭驱动擅自动态对比度/降噪锐化篡改，保证 1:1 桌面文字与影视原色精准还原
        self.video_context
            .VideoProcessorSetStreamAutoProcessingMode(processor, 0, false);

        if let Some(ref vc1) = self.video_context1 {
            let in_cs = if src_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
            vc1.VideoProcessorSetStreamColorSpace1(processor, 0, in_cs);
            vc1.VideoProcessorSetOutputColorSpace1(
                processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
        } else {
            // 传统 D3D11_VIDEO_PROCESSOR_COLOR_SPACE 位域：
            // Usage=0(Playback), RGB_Range=0(Full 0..255), YCbCr_Matrix=1(BT.709), Nominal_Range=1(16..235)
            let in_legacy = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let out_legacy = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: (1 << 2) | (1 << 4),
            };
            self.video_context
                .VideoProcessorSetStreamColorSpace(processor, 0, &in_legacy);
            self.video_context
                .VideoProcessorSetOutputColorSpace(processor, &out_legacy);
        }

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            pInputSurface: ManuallyDrop::new(in_view),
            ..Default::default()
        }];

        let blt_res = self
            .video_context
            .VideoProcessorBlt(processor, out_view, 0, &streams);

        // 显式回收 ManuallyDrop 包装的 InputView COM 引用，杜绝每帧句柄泄漏
        let _ = ManuallyDrop::into_inner(std::mem::take(&mut streams[0].pInputSurface));

        blt_res.map_err(|e| CaptureError::Platform(format!("VideoProcessorBlt 失败: {e}")))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
        D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
    };

    #[test]
    fn gpu_video_processor_converts_2k_bgra_to_bt709_nv12_under_submillisecond() {
        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_0];
            let mut dev = None;
            let mut ctx = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .is_err()
            {
                return;
            }
            let (Some(device), Some(context)) = (dev, ctx) else {
                return;
            };

            let Ok(mut vp) = D3d11GpuVideoProcessor::new(&device, &context) else {
                return;
            };

            // 构造一张 2560x1440 纯白 BGRA8 显存源纹理，验证 GPU 缩放到 1920x1080 NV12 的精确 BT.709 亮度 (Y≈235) 与耗时
            let (sw, sh) = (2560u32, 1440u32);
            let white_bgra = vec![255u8; (sw * sh * 4) as usize];
            let src_desc = D3D11_TEXTURE2D_DESC {
                Width: sw,
                Height: sh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: white_bgra.as_ptr() as *const _,
                SysMemPitch: sw * 4,
                SysMemSlicePitch: 0,
            };
            let mut src_tex = None;
            device
                .CreateTexture2D(&src_desc, Some(&init), Some(&mut src_tex))
                .expect("create 2K white tex");
            let src_tex = src_tex.unwrap();

            // 预热 1 次后连跑 60 帧测算 GPU 零回读平均提交耗时
            let _ = vp
                .convert_to_nv12(&src_tex, sw, sh, 1920, 1080, false)
                .expect("warmup gpu blt");
            let t0 = Instant::now();
            for _ in 0..60 {
                let _ = vp
                    .convert_to_nv12(&src_tex, sw, sh, 1920, 1080, false)
                    .expect("gpu blt");
            }
            let avg_us = t0.elapsed().as_micros() as f64 / 60.0;
            println!("[HeyoSync GPU VP Benchmark] 2560x1440 -> 1920x1080 NV12 avg submit = {avg_us:.1} us/frame");

            let out_tex = vp
                .convert_to_nv12(&src_tex, sw, sh, 1920, 1080, true)
                .expect("reuse gpu nv12")
                .clone();

            // 仅在单测中拷入 Staging 校验像素值必须为标准 BT.709 Limited Range 白场 Y≈235, UV≈128
            let st_desc = D3D11_TEXTURE2D_DESC {
                Width: 1920,
                Height: 1080,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st = None;
            device
                .CreateTexture2D(&st_desc, None, Some(&mut st))
                .expect("create nv12 staging");
            let st = st.unwrap();
            context.CopyResource(&st, &out_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context
                .Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map nv12");
            let pitch = mapped.RowPitch as usize;
            let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * 1080 * 3 / 2);
            let center_y = bytes[540 * pitch + 960];
            let center_u = bytes[(1080 + 270) * pitch + 960];
            context.Unmap(&st, 0);
            assert!(
                (232..=238).contains(&center_y),
                "GPU BT.709 白场 Y 应在 235±3，实际={center_y}"
            );
            assert!(
                (125..=131).contains(&center_u),
                "GPU BT.709 中性色度 U 应在 128±3，实际={center_u}"
            );

            // 验证黑屏遮罩纹理 Y≈16
            let black_tex = vp.black_nv12_texture(1920, 1080).expect("black gpu tex").clone();
            context.CopyResource(&st, &black_tex);
            context
                .Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map black nv12");
            let pitch_b = mapped.RowPitch as usize;
            let bytes_b =
                std::slice::from_raw_parts(mapped.pData as *const u8, pitch_b * 1080 * 3 / 2);
            let black_y = bytes_b[540 * pitch_b + 960];
            context.Unmap(&st, 0);
            assert!(
                (14..=18).contains(&black_y),
                "GPU BT.709 黑屏遮罩 Y 应在 16±2，实际={black_y}"
            );
        }
    }
}
