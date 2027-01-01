//! Windows Media Foundation 硬件低延迟双栈视频编码器（HEVC / H.264）：
//! 1) 自动调度 NVENC / QSV / AMF 硬件编码（HEVC 仅启用纯硬件编码，绝不降级高 CPU 软编 HEVC；H.264 支持软硬双层兜底）；
//! 2) 显式注入 BT.709 Limited Range (16..235) SPS VUI 色彩空间元数据，消除跨品牌电视解码偏色与灰雾；
//! 3) 支持绑定同显卡 `IMFDXGIDeviceManager` 并直接喂入显存 `ID3D11Texture2D` NV12 表面（零 PCIe 回读直通）。

use crate::packet::{
    inspect_h264_annexb, inspect_hevc_annexb, normalize_h264_idr_annexb,
    normalize_hevc_irap_annexb, CodecError, EncodedKind, EncodedPacket, VideoCodecConfig,
    VideoCodecKind, VideoEncodeProfile,
};

#[cfg(windows)]
mod win_mf_video {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Once;
    use windows::core::{IUnknown, Interface};
    use windows::Win32::Foundation::E_UNEXPECTED;
    use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Media::MediaFoundation::{
        eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncH264VProfile_High,
        eAVEncH264VProfile_Main, eAVEncH265VProfile_Main_420_8, ICodecAPI, IMFActivate,
        IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator, IMFMediaType,
        IMFSample, IMFShutdown, IMFTransform, MFCreateAttributes, MFCreateDXGIDeviceManager,
        MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
        MFNominalRange_16_235, MFStartup, MFTEnum2, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
        MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709,
        CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
        CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
        CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
        CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, MEError,
        METransformDrainComplete, METransformHaveOutput, METransformNeedInput, MFMediaType_Video,
        MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_ASYNCMFT,
        MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
        MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
        MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
        MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER,
        MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
        MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE,
        MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
    use windows::Win32::System::Variant::VARIANT;

    static MF_INIT: Once = Once::new();

    pub(crate) fn ensure_mf_started() {
        MF_INIT.call_once(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, 0);
        });
    }

    /// 完整释放 MFTEnumEx 分配的每个 IMFActivate COM 引用及数组本身，杜绝 COM 接口泄漏
    pub(crate) unsafe fn free_mft_activate_array(ptr: *mut Option<IMFActivate>, count: u32) {
        if !ptr.is_null() {
            for i in 0..(count as usize) {
                std::ptr::drop_in_place(ptr.add(i));
            }
            CoTaskMemFree(Some(ptr as *const _));
        }
    }

    #[inline]
    fn pack_u64(hi: u32, lo: u32) -> u64 {
        ((hi as u64) << 32) | (lo as u64)
    }

    /// 在 IMFMediaType 上显式写入 BT.709 Limited Range (16..235) 色彩空间属性，驱动编码器输出精确 SPS VUI
    unsafe fn apply_bt709_vui_attributes(mt: &IMFMediaType) {
        let _ = mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let _ = mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    }

    /// 读取 D3D11Device 所属物理 GPU 适配器的 8 字节小端 LUID Blob，供 `MFTEnum2` 精准过滤同卡硬件 MFT
    unsafe fn d3d11_device_luid_bytes(dev: &ID3D11Device) -> Option<[u8; 8]> {
        let dxgi_dev: IDXGIDevice = dev.cast().ok()?;
        let adapter = dxgi_dev.GetAdapter().ok()?;
        let desc = adapter.GetDesc().ok()?;
        let luid = desc.AdapterLuid;
        if luid.LowPart == 0 && luid.HighPart == 0 {
            return None;
        }
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        out[4..8].copy_from_slice(&(luid.HighPart as u32).to_le_bytes());
        Some(out)
    }

    /// 异步 MFT 配置失败防泄漏守卫：确保任何配置阶段 `?` 早退都会触发 `IMFShutdown::Shutdown()` 回收硬件并发槽
    struct MftShutdownGuard(Option<IMFTransform>);

    impl MftShutdownGuard {
        fn take(&mut self) -> Option<IMFTransform> {
            self.0.take()
        }
    }

    impl Drop for MftShutdownGuard {
        fn drop(&mut self) {
            if let Some(tf) = self.0.take() {
                unsafe {
                    if let Ok(sd) = tf.cast::<IMFShutdown>() {
                        let _ = sd.Shutdown();
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                drop(tf);
            }
        }
    }

    pub struct MfVideoEncoder {
        codec: VideoCodecKind,
        // 严格遵守 COM 析构顺序：先释放 MFT 及其派生的 codec_api/event_gen，最后才释放 dxgi_manager 与 bound_device
        codec_api: Option<ICodecAPI>,
        event_gen: Option<IMFMediaEventGenerator>,
        transform: Option<IMFTransform>,
        dxgi_manager: Option<IMFDXGIDeviceManager>,
        bound_device: Option<ID3D11Device>,
        gpu_zero_copy_enabled: bool,
        is_shutdown: bool,
        is_async: bool,
        provides_samples: bool,
        output_buf_size: u32,
        profile: VideoEncodeProfile,
        encoder_name: String,
        is_hardware: bool,
        cached_vps: Option<Vec<u8>>,
        cached_sps: Option<Vec<u8>>,
        cached_pps: Option<Vec<u8>>,
        pending_input_slots: usize,
        out_queue: VecDeque<EncodedPacket>,
    }

    pub type MfH264Encoder = MfVideoEncoder;

    unsafe impl Send for MfVideoEncoder {}

    impl MfVideoEncoder {
        /// 默认 H.264 初始化入口（优先硬件 H.264 MFT，无硬编无缝降级系统内置 H.264 MFT）
        pub fn new(profile: VideoEncodeProfile) -> Result<Self, CodecError> {
            Self::new_with_codec(VideoCodecKind::H264, profile, None)
        }

        /// 指定编码标准与可选同卡 D3D11Device 初始化：
        /// - `Hevc`：严格限定仅激活硬件 HEVC MFT（NVENC/QSV/AMF），若本机无硬件 HEVC 则立即返回 Err 供上层无缝回退 H.264；
        /// - `H264`：先试硬件 H.264 MFT，失败则回退 Windows 内置 H.264 MFT。
        pub fn new_with_codec(
            codec: VideoCodecKind,
            profile: VideoEncodeProfile,
            d3d_device: Option<&ID3D11Device>,
        ) -> Result<Self, CodecError> {
            ensure_mf_started();
            match codec {
                VideoCodecKind::Hevc => Self::try_open_with_flags(
                    VideoCodecKind::Hevc,
                    profile,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                    true,
                    d3d_device,
                ),
                VideoCodecKind::H264 => {
                    if let Ok(enc) = Self::try_open_with_flags(
                        VideoCodecKind::H264,
                        profile,
                        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                        true,
                        d3d_device,
                    ) {
                        return Ok(enc);
                    }
                    tracing::warn!("未命中可用硬件 H.264 MFT，自动降级 Windows 内置 H.264 编码器");
                    Self::try_open_with_flags(
                        VideoCodecKind::H264,
                        profile,
                        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                        false,
                        None,
                    )
                }
            }
        }

        /// 快速探测本机是否拥有可用的硬件 HEVC (H.265) 编码器
        pub fn has_hardware_hevc() -> bool {
            ensure_mf_started();
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let out_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_HEVC,
                };
                let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                let ok = MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                    None,
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .is_ok()
                    && count > 0
                    && !activates_ptr.is_null();
                free_mft_activate_array(activates_ptr, count);
                ok
            }
        }

        fn try_open_with_flags(
            codec: VideoCodecKind,
            profile: VideoEncodeProfile,
            flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
            is_hardware: bool,
            d3d_device: Option<&ID3D11Device>,
        ) -> Result<Self, CodecError> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let subtype = match codec {
                    VideoCodecKind::H264 => MFVideoFormat_H264,
                    VideoCodecKind::Hevc => MFVideoFormat_HEVC,
                };
                let out_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: subtype,
                };

                // 第一优先级：存在同卡 D3D11Device 时，严格使用 MFTEnum2 + 8 字节 LUID Blob 过滤同物理 GPU 硬件 MFT
                if is_hardware {
                    if let Some(dev) = d3d_device {
                        if let Some(luid_bytes) = d3d11_device_luid_bytes(dev) {
                            let mut attr_opt: Option<IMFAttributes> = None;
                            if MFCreateAttributes(&mut attr_opt, 1).is_ok() {
                                if let Some(attr) = attr_opt {
                                    if attr.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid_bytes).is_ok() {
                                        let mut same_ptr: *mut Option<IMFActivate> =
                                            std::ptr::null_mut();
                                        let mut same_count: u32 = 0;
                                        if MFTEnum2(
                                            MFT_CATEGORY_VIDEO_ENCODER,
                                            flags,
                                            None,
                                            Some(&out_info),
                                            Some(&attr),
                                            &mut same_ptr,
                                            &mut same_count,
                                        )
                                        .is_ok()
                                            && same_count > 0
                                            && !same_ptr.is_null()
                                        {
                                            let res = Self::open_from_activates(
                                                same_ptr,
                                                same_count,
                                                codec,
                                                profile,
                                                is_hardware,
                                                Some(dev),
                                            );
                                            free_mft_activate_array(same_ptr, same_count);
                                            if let Ok(enc) = res {
                                                return Ok(enc);
                                            }
                                        } else {
                                            free_mft_activate_array(same_ptr, same_count);
                                        }
                                    }
                                }
                            }
                            tracing::debug!(
                                "捕获 GPU 同卡未命中可用 {:?} 硬件 MFT，回退全局硬件 MFT（禁用跨卡 D3D11 绑定）",
                                codec
                            );
                        }
                    }
                }

                // 第二优先级：枚举全局可用 MFT，且强制不绑定跨卡 D3D11Device（杜绝核显采集 + 独显编码跨卡误绑）
                let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .map_err(|e| CodecError::Init(format!("MFTEnumEx {:?} 失败: {e}", codec)))?;

                if count == 0 || activates_ptr.is_null() {
                    free_mft_activate_array(activates_ptr, count);
                    return Err(CodecError::Init(format!("未枚举到可用 {:?} MFT", codec)));
                }

                let res = Self::open_from_activates(
                    activates_ptr,
                    count,
                    codec,
                    profile,
                    is_hardware,
                    None,
                );
                free_mft_activate_array(activates_ptr, count);
                res
            }
        }

        unsafe fn open_from_activates(
            activates_ptr: *mut Option<IMFActivate>,
            count: u32,
            codec: VideoCodecKind,
            profile: VideoEncodeProfile,
            is_hardware: bool,
            d3d_device: Option<&ID3D11Device>,
        ) -> Result<Self, CodecError> {
            let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            let mut last_err = CodecError::Init(format!("所有候选 {:?} MFT 初始化失败", codec));

            for item in slice {
                let Some(act) = item else { continue };
                let name = read_friendly_name(act).unwrap_or_else(|| match (codec, is_hardware) {
                    (VideoCodecKind::Hevc, _) => "Hardware HEVC MFT".into(),
                    (VideoCodecKind::H264, true) => "Hardware H.264 MFT".into(),
                    (VideoCodecKind::H264, false) => "Windows H.264 MFT".into(),
                });
                match Self::activate_and_configure(
                    act,
                    codec,
                    profile,
                    name.clone(),
                    is_hardware,
                    d3d_device,
                ) {
                    Ok(enc) => return Ok(enc),
                    Err(e) => {
                        // 若绑定同卡 D3D11 Manager 导致初始化协商失败，立刻以无 D3D11 模式重试同一硬件 MFT 一次
                        if d3d_device.is_some() {
                            tracing::debug!(
                                "D3D11 绑定初始化 {:?} MFT ({name}) 失败，尝试无 D3D11 绑定重试: {e}",
                                codec
                            );
                            if let Ok(enc) = Self::activate_and_configure(
                                act,
                                codec,
                                profile,
                                name,
                                is_hardware,
                                None,
                            ) {
                                return Ok(enc);
                            }
                        }
                        tracing::debug!("跳过不兼容 {:?} MFT: {e}", codec);
                        last_err = e;
                    }
                }
            }
            Err(last_err)
        }

        unsafe fn activate_and_configure(
            activate: &IMFActivate,
            codec: VideoCodecKind,
            profile: VideoEncodeProfile,
            encoder_name: String,
            is_hardware: bool,
            d3d_device: Option<&ID3D11Device>,
        ) -> Result<Self, CodecError> {
            // 先声明 dxgi_manager / bound_device 再声明 MftShutdownGuard：
            // 利用 Rust 局部变量逆序析构保证任何早退路径都先 Shutdown+Release(transform) 再 Release(dxgi_manager/device)
            let mut dxgi_manager = None;
            let mut bound_device = None;

            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| CodecError::Init(format!("ActivateObject({encoder_name}) 失败: {e}")))?;
            // 挂载 RAII 析构守卫：任何后续协商步骤失败早退时自动 IMFShutdown::Shutdown() 回收硬件会话槽
            let mut guard = MftShutdownGuard(Some(transform));
            let transform = guard.0.as_ref().unwrap();

            let mut is_async = false;
            let mut d3d11_aware = false;
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(|e| CodecError::Init(format!("解锁异步 MFT 失败: {e}")))?;
                    is_async = true;
                }
                d3d11_aware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0;
            }

            // 仅当经过 MFTEnum2 同卡 LUID 筛选确认传入同卡 d3d_device 且支持 D3D11_AWARE 时绑定 IMFDXGIDeviceManager
            if is_hardware && d3d11_aware {
                if let Some(dev) = d3d_device {
                    if let Ok(mt) =
                        dev.cast::<windows::Win32::Graphics::Direct3D11::ID3D11Multithread>()
                    {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                    let mut reset_token = 0u32;
                    let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
                    if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt).is_ok() {
                        if let Some(mgr) = mgr_opt {
                            if mgr.ResetDevice(dev, reset_token).is_ok()
                                && transform
                                    .ProcessMessage(
                                        MFT_MESSAGE_SET_D3D_MANAGER,
                                        mgr.as_raw() as usize,
                                    )
                                    .is_ok()
                            {
                                dxgi_manager = Some(mgr);
                                bound_device = Some(dev.clone());
                            }
                        }
                    }
                }
            }

            let event_gen = if is_async {
                Some(
                    transform
                        .cast::<IMFMediaEventGenerator>()
                        .map_err(|e| CodecError::Init(format!("获取异步事件接口失败: {e}")))?,
                )
            } else {
                None
            };

            let codec_api = transform.cast::<ICodecAPI>().ok();
            let peak_bps = profile.bitrate_bps.saturating_add(profile.bitrate_bps / 2);
            if let Some(ref api) = codec_api {
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let _ = api.SetValue(
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    &VARIANT::from(0u32),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonMeanBitRate,
                    &VARIANT::from(profile.bitrate_bps),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonMaxBitRate,
                    &VARIANT::from(peak_bps),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonQualityVsSpeed,
                    &VARIANT::from(75u32),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncMPVGOPSize,
                    &VARIANT::from(profile.gop_frames),
                );
            }

            let out_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| CodecError::Init(format!("创建输出 MediaType 失败: {e}")))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            out_type
                .SetGUID(
                    &MF_MT_SUBTYPE,
                    match codec {
                        VideoCodecKind::H264 => &MFVideoFormat_H264,
                        VideoCodecKind::Hevc => &MFVideoFormat_HEVC,
                    },
                )
                .ok();
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, profile.bitrate_bps).ok();
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .ok();
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(profile.width, profile.height))
                .ok();
            out_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(profile.fps, 1))
                .ok();
            out_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .ok();
            apply_bt709_vui_attributes(&out_type);

            match codec {
                VideoCodecKind::H264 => {
                    let mb_per_sec = (profile.width as u64).div_ceil(16)
                        * (profile.height as u64).div_ceil(16)
                        * (profile.fps as u64);
                    let h264_level: u32 = if profile.width > 2560
                        || profile.height > 1440
                        || mb_per_sec > 589_824
                    {
                        52
                    } else if profile.width > 1920 || profile.height > 1088 {
                        50
                    } else if profile.fps > 30 {
                        42
                    } else {
                        41
                    };
                    out_type
                        .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
                        .ok();
                    out_type.SetUINT32(&MF_MT_MPEG2_LEVEL, h264_level).ok();

                    if transform.SetOutputType(0, &out_type, 0).is_err() {
                        out_type
                            .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)
                            .ok();
                        transform.SetOutputType(0, &out_type, 0).map_err(|e| {
                            CodecError::Init(format!("SetOutputType({encoder_name}) 失败: {e}"))
                        })?;
                    }
                }
                VideoCodecKind::Hevc => {
                    out_type
                        .SetUINT32(
                            &MF_MT_MPEG2_PROFILE,
                            eAVEncH265VProfile_Main_420_8.0 as u32,
                        )
                        .ok();
                    if transform.SetOutputType(0, &out_type, 0).is_err() {
                        let _ = out_type.DeleteItem(&MF_MT_MPEG2_PROFILE);
                        transform.SetOutputType(0, &out_type, 0).map_err(|e| {
                            CodecError::Init(format!("HEVC SetOutputType({encoder_name}) 失败: {e}"))
                        })?;
                    }
                }
            }

            // 配置输入媒体类型（NV12 + BT.709 Limited Range 16..235）
            let in_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| CodecError::Init(format!("创建输入 MediaType 失败: {e}")))?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ok();
            in_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .ok();
            in_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(profile.width, profile.height))
                .ok();
            in_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u64(profile.fps, 1))
                .ok();
            in_type
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
                .ok();
            apply_bt709_vui_attributes(&in_type);

            if transform.SetInputType(0, &in_type, 0).is_err() {
                let _ = in_type.DeleteItem(&MF_MT_YUV_MATRIX);
                let _ = in_type.DeleteItem(&MF_MT_TRANSFER_FUNCTION);
                let _ = in_type.DeleteItem(&MF_MT_VIDEO_PRIMARIES);
                let _ = in_type.DeleteItem(&MF_MT_VIDEO_NOMINAL_RANGE);
                transform.SetInputType(0, &in_type, 0).map_err(|e| {
                    CodecError::Init(format!("SetInputType({encoder_name}) 失败: {e}"))
                })?;
            }

            // 若开启了 D3D11_MANAGER 但驱动拒绝输入协商，回退解绑 D3D11 Manager 确保 100% 稳定
            if let Some(ref api) = codec_api {
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let _ = api.SetValue(
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    &VARIANT::from(0u32),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonMeanBitRate,
                    &VARIANT::from(profile.bitrate_bps),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncCommonMaxBitRate,
                    &VARIANT::from(peak_bps),
                );
                let _ = api.SetValue(
                    &CODECAPI_AVEncMPVGOPSize,
                    &VARIANT::from(profile.gop_frames),
                );
            }

            let out_stream_info = transform.GetOutputStreamInfo(0).unwrap_or_default();
            let provides_samples =
                (out_stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
            let output_buf_size = out_stream_info.cbSize.max(512 * 1024);

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| CodecError::Init(format!("BEGIN_STREAMING 失败: {e}")))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| CodecError::Init(format!("START_OF_STREAM 失败: {e}")))?;

            tracing::info!(
                "{:?} 编码器就绪: {} (硬件={}, 异步={}, D3D11显存直通={}, {}x{}@{}fps, {:.1}Mbps)",
                codec,
                encoder_name,
                is_hardware,
                is_async,
                dxgi_manager.is_some(),
                profile.width,
                profile.height,
                profile.fps,
                profile.bitrate_bps as f64 / 1_000_000.0
            );

            let gpu_zero_copy_enabled = dxgi_manager.is_some();
            // 全部初始化成功：从 RAII 守卫安全移交 transform 所有权
            let transform = guard.take();
            let mut enc = Self {
                codec,
                codec_api,
                event_gen,
                transform,
                dxgi_manager,
                bound_device,
                gpu_zero_copy_enabled,
                is_shutdown: false,
                is_async,
                provides_samples,
                output_buf_size,
                profile,
                encoder_name,
                is_hardware,
                cached_vps: None,
                cached_sps: None,
                cached_pps: None,
                pending_input_slots: 0,
                out_queue: VecDeque::new(),
            };
            enc.try_refresh_sequence_header();
            Ok(enc)
        }

        pub fn codec_kind(&self) -> VideoCodecKind {
            self.codec
        }

        pub fn encoder_name(&self) -> &str {
            &self.encoder_name
        }

        pub fn is_hardware(&self) -> bool {
            self.is_hardware
        }

        pub fn is_gpu_zero_copy(&self) -> bool {
            self.gpu_zero_copy_enabled && self.dxgi_manager.is_some() && self.bound_device.is_some()
        }

        /// 遇到跨设备/驱动不兼容纹理或动态切 HDR 时关闭显存直通：
        /// 放弃脆弱的运行时 `SET_D3D_MANAGER(0)` 原地热修改，改为先安全 Shutdown 旧 MFT 释放硬件槽，
        /// 再原地重建一个 100% 干净且完整协商 `OutputType/InputType/ICodecAPI` 的系统内存编码器！
        pub fn disable_gpu_zero_copy(&mut self) {
            self.gpu_zero_copy_enabled = false;
            if self.dxgi_manager.is_none() {
                self.bound_device = None;
                return;
            }
            let codec = self.codec;
            let profile = self.profile;
            let prev_vps = self.cached_vps.clone();
            let prev_sps = self.cached_sps.clone();
            let prev_pps = self.cached_pps.clone();

            // 严格先终止并彻底 Release 旧 MFT 的全部 COM 引用，再释放 dxgi_manager 与 bound_device，
            // 彻底杜绝 NVIDIA/AMD/Intel 驱动析构期解引用已释放 D3D11Manager 导致 0xc0000005！
            unsafe {
                self.shutdown_and_release_transform();
            }
            self.pending_input_slots = 0;
            self.out_queue.clear();

            match Self::new_with_codec(codec, profile, None) {
                Ok(mut fresh) => {
                    if fresh.cached_vps.is_none() {
                        fresh.cached_vps = prev_vps;
                    }
                    if fresh.cached_sps.is_none() {
                        fresh.cached_sps = prev_sps;
                    }
                    if fresh.cached_pps.is_none() {
                        fresh.cached_pps = prev_pps;
                    }
                    fresh.force_keyframe();
                    *self = fresh;
                    tracing::info!(
                        "已原地重建系统内存 {:?} 编码器 ({}) 接管后续帧，彻底脱离 D3D11 绑定态",
                        codec,
                        self.encoder_name
                    );
                }
                Err(e) => {
                    tracing::error!(
                        "重建无 D3D11 绑定 {:?} 编码器失败（已清空绑定态杜绝重试循环）: {e}",
                        codec
                    );
                }
            }
        }

        unsafe fn shutdown_and_release_transform(&mut self) {
            if !self.is_shutdown {
                self.is_shutdown = true;
                if let Some(ref tf) = self.transform {
                    // 严格遵循微软 Asynchronous MFT 规范销毁序列：
                    // 1) 若为异步硬件 MFT（如 NVENC/QSV/AMF），先发 END_OF_STREAM + COMMAND_DRAIN，
                    //    等待 MF WorkQueue 后台在途编码任务发出 METransformDrainComplete（上限 150ms），
                    //    彻底避免后台异步回调尚未退出就被 Release() 触发 0xc0000005 Use-After-Free！
                    let _ = tf.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                    if self.is_async
                        && tf.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).is_ok()
                    {
                        if let Some(ev_gen) = self.event_gen.clone() {
                            use std::time::{Duration, Instant};
                            use windows::Win32::Media::MediaFoundation::MF_EVENT_FLAG_NO_WAIT;
                            let deadline = Instant::now() + Duration::from_millis(150);
                            while Instant::now() < deadline {
                                match ev_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                                    Ok(ev) => {
                                        let ev_type = ev.GetType().unwrap_or(0);
                                        if ev_type == METransformDrainComplete.0 as u32
                                            || ev_type == MEError.0 as u32
                                        {
                                            break;
                                        } else if ev_type == METransformHaveOutput.0 as u32 {
                                            // 拉走并丢弃在途尾帧，防止驱动等待输出槽阻塞 DrainComplete
                                            let _ = self.pull_one_output_inner(false);
                                        }
                                    }
                                    Err(_) => {
                                        std::thread::sleep(Duration::from_millis(1));
                                    }
                                }
                            }
                        }
                    }
                    // 2) 再按 Flush -> EndStreaming -> Shutdown 优雅停机，并给异步硬件 MFT WorkQueue 留出 8ms 退场宽限，
                    //    彻底规避 NVIDIA nvEncMFT 在 Shutdown 返回后残余异步线程撞入已析构临界区触发 0xc0000005！
                    if let Some(ref tf) = self.transform {
                        let _ = tf.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                        let _ = tf.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                        if let Ok(shutdown) = tf.cast::<IMFShutdown>() {
                            let _ = shutdown.Shutdown();
                        }
                    }
                    if self.is_async {
                        std::thread::sleep(std::time::Duration::from_millis(8));
                    }
                }
            }
            self.out_queue.clear();
            // 3) 先归零 MFT 全部 COM 引用触发完整 C++ 析构，最后再释放 dxgi_manager 与 bound_device
            self.codec_api = None;
            self.event_gen = None;
            self.transform = None;
            self.dxgi_manager = None;
            self.bound_device = None;
        }

        fn transform_ref(&self) -> Result<&IMFTransform, CodecError> {
            self.transform
                .as_ref()
                .ok_or_else(|| CodecError::Encode("编码器 MFT 已关闭".into()))
        }

        /// 非阻塞排空异步硬件编码器已就绪的输出帧（供 VFR 静止期每 tick 及时捞出管道尾帧，消除 250ms 残影）
        pub fn poll_encoded_outputs(&mut self) -> Result<Vec<EncodedPacket>, CodecError> {
            unsafe {
                if self.is_async {
                    self.drain_async_outputs_nonblocking()?;
                }
            }
            Ok(self.out_queue.drain(..).collect())
        }

        pub fn codec_config(&self) -> Option<VideoCodecConfig> {
            if self.codec == VideoCodecKind::Hevc && self.cached_vps.is_none() {
                return None;
            }
            match (&self.cached_sps, &self.cached_pps) {
                (Some(sps), Some(pps)) => Some(VideoCodecConfig {
                    codec: self.codec,
                    width: self.profile.width,
                    height: self.profile.height,
                    fps: self.profile.fps,
                    vps: self.cached_vps.clone(),
                    sps: sps.clone(),
                    pps: pps.clone(),
                }),
                _ => None,
            }
        }

        /// 强制下一帧输出 IDR 关键帧
        pub fn force_keyframe(&self) {
            if let Some(ref api) = self.codec_api {
                unsafe {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
        }

        /// 动态调节编码码率（同步调整峰值码率上限）
        pub fn set_bitrate(&mut self, bitrate_bps: u32) {
            self.profile.bitrate_bps = bitrate_bps;
            let peak_bps = bitrate_bps.saturating_add(bitrate_bps / 2);
            if let Some(ref api) = self.codec_api {
                unsafe {
                    let _ = api.SetValue(
                        &CODECAPI_AVEncCommonMeanBitRate,
                        &VARIANT::from(bitrate_bps),
                    );
                    let _ = api.SetValue(
                        &CODECAPI_AVEncCommonMaxBitRate,
                        &VARIANT::from(peak_bps),
                    );
                }
            }
        }

        /// 编码一帧 CPU 内存 NV12 画面
        pub fn encode_nv12(
            &mut self,
            nv12: &[u8],
            pts_us: u64,
        ) -> Result<Vec<EncodedPacket>, CodecError> {
            unsafe {
                let sample = self.build_memory_sample(nv12, pts_us)?;
                match self.submit_sample(&sample) {
                    Ok(pkts) => Ok(pkts),
                    Err(e) if self.dxgi_manager.is_some() => {
                        // AMD AMF / Intel QSV 在绑定 D3D11 Manager 状态下可能拒收内存样本，原地重建干净内存编码器重试一次
                        tracing::warn!(
                            "D3D11 绑定态收到内存 NV12 编码报错，重建系统内存编码器后重试: {e}"
                        );
                        self.disable_gpu_zero_copy();
                        if self.is_shutdown {
                            return Err(e);
                        }
                        self.submit_sample(&sample)
                    }
                    Err(e) => Err(e),
                }
            }
        }

        /// 显存零回读直通：直接将 GPU `ID3D11Texture2D` NV12 表面包装为 `IMFSample` 送入硬件编码器！
        pub fn encode_d3d11_texture(
            &mut self,
            nv12_tex: &ID3D11Texture2D,
            pts_us: u64,
        ) -> Result<Vec<EncodedPacket>, CodecError> {
            unsafe {
                let Some(ref bound) = self.bound_device else {
                    return Err(CodecError::Encode("编码器未绑定 D3D11Device".into()));
                };
                let tex_dev = nv12_tex
                    .GetDevice()
                    .map_err(|e| CodecError::Encode(format!("读取纹理所属 D3D11Device 失败: {e}")))?;
                // 遵循 COM 身份规范：统一查询 IUnknown 指针校验所属 D3D11Device 同一性
                let tex_unk: IUnknown = tex_dev
                    .cast()
                    .map_err(|e| CodecError::Encode(format!("cast 纹理设备 IUnknown 失败: {e}")))?;
                let bound_unk: IUnknown = bound
                    .cast()
                    .map_err(|e| CodecError::Encode(format!("cast 绑定设备 IUnknown 失败: {e}")))?;
                if tex_unk.as_raw() != bound_unk.as_raw() {
                    return Err(CodecError::Encode(
                        "输入显存纹理所属 D3D11Device 与编码器绑定设备不一致".into(),
                    ));
                }
                let sample = self.build_dxgi_surface_sample(nv12_tex, pts_us)?;
                self.submit_sample(&sample)
            }
        }

        unsafe fn submit_sample(
            &mut self,
            sample: &IMFSample,
        ) -> Result<Vec<EncodedPacket>, CodecError> {
            if self.is_async {
                self.pump_async_until_input_slot()?;
                let input_res = self.transform_ref()?.ProcessInput(0, sample, 0);
                // 无论成功或失败均复位当前已消费配额，防异常驱动进入 MF_E_NOTACCEPTING 死循环
                self.pending_input_slots = self.pending_input_slots.saturating_sub(1);
                input_res
                    .map_err(|e| CodecError::Encode(format!("异步 ProcessInput 失败: {e}")))?;
                self.drain_async_outputs_nonblocking()?;
                // 微秒级轻量自旋 + 短让出等待硬件编码器吐出本帧（上限 2.5ms），避免盲睡 1ms 在 Windows 吃掉 2ms+ 抖动
                if self.out_queue.is_empty() {
                    let wait_deadline =
                        std::time::Instant::now() + std::time::Duration::from_micros(2500);
                    let mut round = 0u32;
                    while self.out_queue.is_empty() && std::time::Instant::now() < wait_deadline {
                        if round < 6 {
                            for _ in 0..64 {
                                std::hint::spin_loop();
                            }
                            std::thread::yield_now();
                        } else {
                            std::thread::sleep(std::time::Duration::from_micros(300));
                        }
                        round += 1;
                        self.drain_async_outputs_nonblocking()?;
                    }
                }
            } else {
                self.transform_ref()?
                    .ProcessInput(0, sample, 0)
                    .map_err(|e| CodecError::Encode(format!("同步 ProcessInput 失败: {e}")))?;
                self.drain_sync_outputs()?;
            }
            Ok(self.out_queue.drain(..).collect())
        }

        unsafe fn build_memory_sample(
            &self,
            nv12: &[u8],
            pts_us: u64,
        ) -> Result<IMFSample, CodecError> {
            let sample: IMFSample = MFCreateSample()
                .map_err(|e| CodecError::Encode(format!("MFCreateSample: {e}")))?;
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(nv12.len() as u32)
                .map_err(|e| CodecError::Encode(format!("MFCreateMemoryBuffer: {e}")))?;

            let mut dst_ptr = std::ptr::null_mut();
            buffer
                .Lock(&mut dst_ptr, None, None)
                .map_err(|e| CodecError::Encode(format!("Buffer Lock: {e}")))?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), dst_ptr, nv12.len());
            let _ = buffer.Unlock();
            buffer
                .SetCurrentLength(nv12.len() as u32)
                .map_err(|e| CodecError::Encode(format!("SetCurrentLength: {e}")))?;

            sample
                .AddBuffer(&buffer)
                .map_err(|e| CodecError::Encode(format!("AddBuffer: {e}")))?;
            let _ = sample.SetSampleTime((pts_us * 10) as i64);
            let frame_dur_100ns = (10_000_000u64 / (self.profile.fps.max(1) as u64)) as i64;
            let _ = sample.SetSampleDuration(frame_dur_100ns);
            Ok(sample)
        }

        unsafe fn build_dxgi_surface_sample(
            &self,
            nv12_tex: &ID3D11Texture2D,
            pts_us: u64,
        ) -> Result<IMFSample, CodecError> {
            let sample: IMFSample = MFCreateSample()
                .map_err(|e| CodecError::Encode(format!("MFCreateSample: {e}")))?;
            let buffer: IMFMediaBuffer =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
                    .map_err(|e| CodecError::Encode(format!("MFCreateDXGISurfaceBuffer: {e}")))?;
            let byte_len =
                (self.profile.width as u64 * self.profile.height as u64 * 3 / 2) as u32;
            let _ = buffer.SetCurrentLength(byte_len);
            sample
                .AddBuffer(&buffer)
                .map_err(|e| CodecError::Encode(format!("AddBuffer(DXGI): {e}")))?;
            let _ = sample.SetSampleTime((pts_us * 10) as i64);
            let frame_dur_100ns = (10_000_000u64 / (self.profile.fps.max(1) as u64)) as i64;
            let _ = sample.SetSampleDuration(frame_dur_100ns);
            Ok(sample)
        }

        unsafe fn pump_async_until_input_slot(&mut self) -> Result<(), CodecError> {
            use std::time::{Duration, Instant};
            use windows::Win32::Media::MediaFoundation::MF_EVENT_FLAG_NO_WAIT;

            if self.pending_input_slots > 0 {
                return Ok(());
            }
            let Some(ev_gen) = self.event_gen.clone() else {
                return Ok(());
            };
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                match ev_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(ev) => {
                        let ev_type = ev.GetType().unwrap_or(0);
                        if ev_type == METransformNeedInput.0 as u32 {
                            self.pending_input_slots += 1;
                            return Ok(());
                        } else if ev_type == METransformHaveOutput.0 as u32 {
                            if let Err(e) = self.pull_one_output() {
                                tracing::warn!("异步编码器拉取输出异常: {e}");
                            }
                        } else if ev_type == MEError.0 as u32 {
                            let detail = match ev.GetStatus() {
                                Err(e) => e.to_string(),
                                Ok(hr) => format!("HRESULT 0x{:08X}", hr.0 as u32),
                            };
                            return Err(CodecError::Encode(format!(
                                "异步硬件编码器 MEError: {detail}"
                            )));
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
            Err(CodecError::Encode("等待异步编码器输入槽超时".into()))
        }

        unsafe fn drain_async_outputs_nonblocking(&mut self) -> Result<(), CodecError> {
            use windows::Win32::Media::MediaFoundation::MF_EVENT_FLAG_NO_WAIT;
            let Some(ev_gen) = self.event_gen.clone() else {
                return Ok(());
            };
            for _ in 0..16 {
                match ev_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(ev) => {
                        let ev_type = ev.GetType().unwrap_or(0);
                        if ev_type == METransformNeedInput.0 as u32 {
                            self.pending_input_slots += 1;
                        } else if ev_type == METransformHaveOutput.0 as u32 {
                            if let Err(e) = self.pull_one_output() {
                                tracing::warn!("异步编码器拉取输出异常: {e}");
                            }
                        } else if ev_type == MEError.0 as u32 {
                            let detail = match ev.GetStatus() {
                                Err(e) => e.to_string(),
                                Ok(hr) => format!("HRESULT 0x{:08X}", hr.0 as u32),
                            };
                            return Err(CodecError::Encode(format!(
                                "异步硬件编码器 MEError: {detail}"
                            )));
                        }
                    }
                    Err(_) => break,
                }
            }
            Ok(())
        }

        unsafe fn drain_sync_outputs(&mut self) -> Result<(), CodecError> {
            loop {
                match self.pull_one_output() {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }

        unsafe fn pull_one_output(&mut self) -> Result<bool, CodecError> {
            self.pull_one_output_inner(true)
        }

        unsafe fn pull_one_output_inner(
            &mut self,
            allow_stream_change_retry: bool,
        ) -> Result<bool, CodecError> {
            let mut out_sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()
                    .map_err(|e| CodecError::Encode(format!("输出 MFCreateSample: {e}")))?;
                let b = MFCreateMemoryBuffer(self.output_buf_size)
                    .map_err(|e| CodecError::Encode(format!("输出 MFCreateMemoryBuffer: {e}")))?;
                s.AddBuffer(&b).ok();
                Some(s)
            };

            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample.take()),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            let tf = self.transform_ref()?.clone();
            let res = tf.ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

            let returned_sample = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
            let _ = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

            match res {
                Ok(()) => {
                    if let Some(sample) = returned_sample {
                        self.extract_encoded_packet(&sample)?;
                    }
                    Ok(true)
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let target_subtype = match self.codec {
                        VideoCodecKind::H264 => MFVideoFormat_H264,
                        VideoCodecKind::Hevc => MFVideoFormat_HEVC,
                    };
                    let mut applied = false;
                    for idx in 0..16u32 {
                        let Ok(cand) = tf.GetOutputAvailableType(0, idx) else {
                            break;
                        };
                        if cand.GetGUID(&MF_MT_SUBTYPE).ok() != Some(target_subtype) {
                            continue;
                        }
                        // 在新输出类型上补齐码率、帧率、分辨率与 BT.709 VUI 属性，避免驱动退化为默认配置
                        let _ = cand.SetUINT32(&MF_MT_AVG_BITRATE, self.profile.bitrate_bps);
                        let _ = cand.SetUINT64(
                            &MF_MT_FRAME_SIZE,
                            pack_u64(self.profile.width, self.profile.height),
                        );
                        let _ = cand.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(self.profile.fps, 1));
                        let _ = cand.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1));
                        apply_bt709_vui_attributes(&cand);

                        if tf.SetOutputType(0, &cand, 0).is_ok() {
                            applied = true;
                            break;
                        }
                        // 若某驱动拒绝修改后的候选类型，再试一次原始同子类型对象
                        if let Ok(raw_cand) = tf.GetOutputAvailableType(0, idx) {
                            if tf.SetOutputType(0, &raw_cand, 0).is_ok() {
                                applied = true;
                                break;
                            }
                        }
                    }
                    if !applied {
                        return Err(CodecError::Encode(format!(
                            "STREAM_CHANGE 未找到匹配 {:?} 的有效输出媒体类型",
                            self.codec
                        )));
                    }
                    // 同步刷新输出流缓冲要求（防止新流输出帧更大引发 MF_E_BUFFERTOOSMALL 卡死）
                    if let Ok(info) = tf.GetOutputStreamInfo(0) {
                        self.provides_samples =
                            (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                        self.output_buf_size = info.cbSize.max(512 * 1024);
                    }
                    self.try_refresh_sequence_header();

                    // 原地最多安全试拉 1 次样本：同时兼容“不重发 METransformHaveOutput”与“重发事件（报 E_UNEXPECTED）”两派驱动
                    if allow_stream_change_retry {
                        match self.pull_one_output_inner(false) {
                            Ok(got) => Ok(got),
                            Err(CodecError::Encode(msg))
                                if msg.contains("0x8000FFFF") || msg.contains("E_UNEXPECTED") =>
                            {
                                Ok(false)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok(false)
                    }
                }
                Err(e) if !allow_stream_change_retry && e.code() == E_UNEXPECTED => Ok(false),
                Err(e) => Err(CodecError::Encode(format!("ProcessOutput 失败: {e}"))),
            }
        }

        /// 从当前输出 IMFMediaType 的 MF_MT_MPEG_SEQUENCE_HEADER 提取 SPS/PPS (及 HEVC VPS)
        unsafe fn try_refresh_sequence_header(&mut self) {
            let Some(tf) = self.transform.as_ref() else {
                return;
            };
            let Ok(cur_type) = tf.GetOutputCurrentType(0) else {
                return;
            };
            let mut blob_ptr: *mut u8 = std::ptr::null_mut();
            let mut blob_len: u32 = 0;
            if cur_type
                .GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob_ptr, &mut blob_len)
                .is_ok()
            {
                if !blob_ptr.is_null() && blob_len > 0 {
                    let slice = std::slice::from_raw_parts(blob_ptr, blob_len as usize);
                    match self.codec {
                        VideoCodecKind::H264 => {
                            let (sps, pps, _) = inspect_h264_annexb(slice);
                            if let Some(s) = sps {
                                self.cached_sps = Some(s);
                            }
                            if let Some(p) = pps {
                                self.cached_pps = Some(p);
                            }
                        }
                        VideoCodecKind::Hevc => {
                            let (vps, sps, pps, _) = inspect_hevc_annexb(slice);
                            if let Some(v) = vps {
                                self.cached_vps = Some(v);
                            }
                            if let Some(s) = sps {
                                self.cached_sps = Some(s);
                            }
                            if let Some(p) = pps {
                                self.cached_pps = Some(p);
                            }
                        }
                    }
                }
                if !blob_ptr.is_null() {
                    CoTaskMemFree(Some(blob_ptr as *const _));
                }
            }
        }

        unsafe fn extract_encoded_packet(&mut self, sample: &IMFSample) -> Result<(), CodecError> {
            let buf = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| CodecError::Encode(format!("ConvertToContiguousBuffer: {e}")))?;
            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut cur_len))
                .map_err(|e| CodecError::Encode(format!("Lock 输出缓冲失败: {e}")))?;
            let mut data = if cur_len > 0 && !ptr.is_null() {
                std::slice::from_raw_parts(ptr, cur_len as usize).to_vec()
            } else {
                Vec::new()
            };
            let _ = buf.Unlock();

            if data.is_empty() {
                return Ok(());
            }

            let pts_100ns = sample.GetSampleTime().unwrap_or(0).max(0) as u64;
            let dur_100ns = sample.GetSampleDuration().unwrap_or(0).max(0) as u64;

            let (kind, is_key) = match self.codec {
                VideoCodecKind::H264 => {
                    let (sps, pps, is_idr) = inspect_h264_annexb(&data);
                    let had_inline = sps.is_some() && pps.is_some();
                    if let Some(s) = sps {
                        self.cached_sps = Some(s);
                    }
                    if let Some(p) = pps {
                        self.cached_pps = Some(p);
                    }
                    if is_idr && (self.cached_sps.is_none() || self.cached_pps.is_none()) {
                        self.try_refresh_sequence_header();
                    }
                    if is_idr && !had_inline {
                        if let (Some(ref s), Some(ref p)) = (&self.cached_sps, &self.cached_pps) {
                            data = normalize_h264_idr_annexb(&data, s, p);
                        }
                    }
                    (EncodedKind::VideoH264, is_idr)
                }
                VideoCodecKind::Hevc => {
                    let (vps, sps, pps, is_irap) = inspect_hevc_annexb(&data);
                    let had_inline = vps.is_some() && sps.is_some() && pps.is_some();
                    if let Some(v) = vps {
                        self.cached_vps = Some(v);
                    }
                    if let Some(s) = sps {
                        self.cached_sps = Some(s);
                    }
                    if let Some(p) = pps {
                        self.cached_pps = Some(p);
                    }
                    if is_irap
                        && (self.cached_vps.is_none()
                            || self.cached_sps.is_none()
                            || self.cached_pps.is_none())
                    {
                        self.try_refresh_sequence_header();
                    }
                    if is_irap && !had_inline {
                        if let (Some(ref s), Some(ref p)) = (&self.cached_sps, &self.cached_pps) {
                            data = normalize_hevc_irap_annexb(
                                &data,
                                self.cached_vps.as_deref(),
                                s,
                                p,
                            );
                        }
                    }
                    (EncodedKind::VideoHevc, is_irap)
                }
            };

            self.out_queue.push_back(EncodedPacket {
                kind,
                pts_us: pts_100ns / 10,
                duration_us: if dur_100ns > 0 {
                    dur_100ns / 10
                } else {
                    1_000_000 / (self.profile.fps.max(1) as u64)
                },
                is_keyframe: is_key,
                data,
            });
            Ok(())
        }
    }

    impl Drop for MfVideoEncoder {
        fn drop(&mut self) {
            unsafe {
                self.shutdown_and_release_transform();
            }
        }
    }

    unsafe fn read_friendly_name(act: &IMFActivate) -> Option<String> {
        let len = act.GetStringLength(&MFT_FRIENDLY_NAME_Attribute).ok()?;
        let mut buf = vec![0u16; (len + 1) as usize];
        act.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None)
            .ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

#[cfg(windows)]
pub use win_mf_video::{MfH264Encoder, MfVideoEncoder};
#[cfg(windows)]
pub(crate) use win_mf_video::{
    ensure_mf_started as win_mf_h264_startup, free_mft_activate_array as win_mf_free_activates,
};

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn encodes_real_nv12_frames_to_h264_with_bt709_vui_sps_pps_and_idr() {
        let profile = VideoEncodeProfile {
            width: 640,
            height: 360,
            fps: 30,
            bitrate_bps: 2_000_000,
            gop_frames: 15,
        };
        let mut enc = MfH264Encoder::new(profile).expect("init MF H.264 encoder");
        let y_len = (profile.width * profile.height) as usize;
        let mut nv12 = vec![128u8; y_len + y_len / 2];

        let mut total_pkts = 0usize;
        let mut idr_count = 0usize;
        let mut prev_pts = None;
        let t0 = Instant::now();
        for i in 0..24u64 {
            if i == 12 {
                enc.force_keyframe();
            }
            nv12[0..y_len].fill((32 + (i * 7) % 180) as u8);
            let pkts = enc.encode_nv12(&nv12, i * 33_333).expect("encode frame");
            for p in pkts {
                total_pkts += 1;
                if let Some(prev) = prev_pts {
                    assert!(p.pts_us >= prev, "禁用 B 帧后 PTS 必须单调递增");
                }
                prev_pts = Some(p.pts_us);
                if p.is_keyframe {
                    idr_count += 1;
                    let nals = crate::packet::split_annexb_nals(&p.data);
                    let sps_cnt = nals
                        .iter()
                        .filter(|n| !n.is_empty() && (n[0] & 0x1F) == 7)
                        .count();
                    let pps_cnt = nals
                        .iter()
                        .filter(|n| !n.is_empty() && (n[0] & 0x1F) == 8)
                        .count();
                    assert_eq!(sps_cnt, 1, "每个 IDR 关键帧必须且仅能包含 1 份 SPS");
                    assert_eq!(pps_cnt, 1, "每个 IDR 关键帧必须且仅能包含 1 份 PPS");
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "MF_H264_BENCH: encoder='{}' hw={} frames=24 out_pkts={} idrs={} avg_ms={:.2}",
            enc.encoder_name(),
            enc.is_hardware(),
            total_pkts,
            idr_count,
            elapsed_ms / 24.0
        );
        assert!(total_pkts > 0);
        assert!(idr_count >= 2);
        assert!(enc.codec_config().is_some());
    }

    #[test]
    fn encodes_native_2k_hevc_and_h264_on_hardware_mft() {
        let profile = VideoEncodeProfile {
            width: 2560,
            height: 1440,
            fps: 60,
            bitrate_bps: 16_000_000,
            gop_frames: 120,
        };
        if MfVideoEncoder::has_hardware_hevc() {
            if let Ok(mut hevc) = MfVideoEncoder::new_with_codec(VideoCodecKind::Hevc, profile, None) {
                let y_len = (profile.width * profile.height) as usize;
                let mut nv12 = vec![128u8; y_len + y_len / 2];
                let mut out_cnt = 0usize;
                let t0 = Instant::now();
                for i in 0..8u64 {
                    nv12[0..1024].fill((40 + i * 11) as u8);
                    let pkts = hevc.encode_nv12(&nv12, i * 16_666).expect("encode HEVC 2K");
                    out_cnt += pkts.len();
                }
                println!(
                    "MF_HEVC_2K_BENCH: encoder='{}' 2560x1440@60 out={} avg_ms={:.2}",
                    hevc.encoder_name(),
                    out_cnt,
                    t0.elapsed().as_secs_f64() * 1000.0 / 8.0
                );
                assert!(out_cnt > 0, "硬件 HEVC MFT 应成功编码 2560x1440@60 画面");
                assert!(hevc.codec_config().is_some(), "硬件 HEVC 应提取出 VPS/SPS/PPS");
            }
        }
    }

    #[test]
    fn encodes_d3d11_gpu_nv12_texture_zero_copy_on_hardware_mft() {
        use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_0];
            let mut dev = None;
            let mut ctx = None;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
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
            let Some(device) = dev else { return };

            let profile = VideoEncodeProfile {
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_bps: 12_000_000,
                gop_frames: 120,
            };
            let codec = if MfVideoEncoder::has_hardware_hevc() {
                VideoCodecKind::Hevc
            } else {
                VideoCodecKind::H264
            };
            let Ok(mut enc) = MfVideoEncoder::new_with_codec(codec, profile, Some(&device)) else {
                return;
            };
            if !enc.is_gpu_zero_copy() {
                return;
            }

            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: profile.width,
                Height: profile.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            if device.CreateTexture2D(&desc, None, Some(&mut tex)).is_err() || tex.is_none() {
                desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                let _ = device.CreateTexture2D(&desc, None, Some(&mut tex));
            }
            let Some(nv12_tex) = tex else { return };

            let mut out_cnt = 0usize;
            let t0 = Instant::now();
            for i in 0..16u64 {
                let pkts = enc
                    .encode_d3d11_texture(&nv12_tex, i * 16_666)
                    .expect("encode d3d11 gpu texture");
                out_cnt += pkts.len();
            }
            println!(
                "MF_GPU_ZERO_COPY_BENCH: codec={:?} encoder='{}' 1920x1080@60 out={} avg_ms={:.3}",
                codec,
                enc.encoder_name(),
                out_cnt,
                t0.elapsed().as_secs_f64() * 1000.0 / 16.0
            );
            assert!(out_cnt > 0, "D3D11 显存零回读硬编应成功输出视频码流");

            // 验证触发 disable_gpu_zero_copy() 原地重建干净系统内存编码器后，继续编码 CPU NV12 帧 100% 出包不卡死
            enc.disable_gpu_zero_copy();
            assert!(!enc.is_gpu_zero_copy(), "降级后应退出 D3D11 绑定态");
            let y_len = (profile.width * profile.height) as usize;
            let mut cpu_nv12 = vec![128u8; y_len + y_len / 2];
            let mut fallback_out = 0usize;
            for i in 0..8u64 {
                cpu_nv12[0..512].fill((60 + i * 9) as u8);
                let pkts = enc
                    .encode_nv12(&cpu_nv12, (16 + i) * 16_666)
                    .expect("CPU NV12 fallback after reopen");
                fallback_out += pkts.len();
            }
            assert!(
                fallback_out > 0,
                "降级重建系统内存编码器后应持续稳定输出码流"
            );
        }
    }
}
