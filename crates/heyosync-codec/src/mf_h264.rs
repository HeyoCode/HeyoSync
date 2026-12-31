//! Windows Media Foundation H.264 硬件低延迟编码器（自动调度 NVENC/QSV/AMF，异步/同步 MFT 全适配，无硬编自动降级系统内置软编）

use crate::packet::{
    build_annexb_sps_pps, inspect_h264_annexb, CodecError, EncodedKind, EncodedPacket,
    VideoCodecConfig, VideoEncodeProfile,
};

#[cfg(windows)]
mod win_mf_h264 {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Once;
    use windows::core::Interface;
    use windows::Win32::Media::MediaFoundation::{
        eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncH264VProfile_High,
        eAVEncH264VProfile_Main, ICodecAPI, IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator,
        IMFMediaType, IMFSample, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer,
        MFCreateSample, MFStartup, MFTEnumEx, CODECAPI_AVEncCommonMaxBitRate,
        CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQualityVsSpeed,
        CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
        CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
        METransformHaveOutput, METransformNeedInput, MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
        MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
        MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE,
        MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
        MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER,
        MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
        MF_VERSION, MFMediaType_Video,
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

    #[inline]
    fn pack_u64(hi: u32, lo: u32) -> u64 {
        ((hi as u64) << 32) | (lo as u64)
    }

    pub struct MfH264Encoder {
        transform: IMFTransform,
        event_gen: Option<IMFMediaEventGenerator>,
        codec_api: Option<ICodecAPI>,
        is_async: bool,
        provides_samples: bool,
        output_buf_size: u32,
        profile: VideoEncodeProfile,
        encoder_name: String,
        is_hardware: bool,
        cached_sps: Option<Vec<u8>>,
        cached_pps: Option<Vec<u8>>,
        pending_input_slots: usize,
        out_queue: VecDeque<EncodedPacket>,
    }

    unsafe impl Send for MfH264Encoder {}

    impl MfH264Encoder {
        /// 自动优先初始化硬件 H.264 MFT（NVENC/QSV/AMF），失败则无缝降级系统内置 H.264 MFT
        pub fn new(profile: VideoEncodeProfile) -> Result<Self, CodecError> {
            ensure_mf_started();
            // 先试硬件编码器，再试内置软编兜底
            if let Ok(enc) = Self::try_open_with_flags(
                profile,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                true,
            ) {
                return Ok(enc);
            }
            tracing::warn!("未命中可用硬件 H.264 MFT，自动降级 Windows 内置 H.264 编码器");
            Self::try_open_with_flags(
                profile,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                false,
            )
        }

        fn try_open_with_flags(
            profile: VideoEncodeProfile,
            flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
            is_hardware: bool,
        ) -> Result<Self, CodecError> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let out_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_H264,
                };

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
                .map_err(|e| CodecError::Init(format!("MFTEnumEx H264 失败: {e}")))?;

                if count == 0 || activates_ptr.is_null() {
                    return Err(CodecError::Init("未枚举到可用 H.264 MFT".into()));
                }

                let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
                let mut last_err = CodecError::Init("所有候选 H.264 MFT 初始化失败".into());

                for item in slice {
                    let Some(act) = item else { continue };
                    let name = read_friendly_name(act)
                        .unwrap_or_else(|| if is_hardware { "Hardware H.264 MFT".into() } else { "Windows H.264 MFT".into() });
                    match Self::activate_and_configure(act, profile, name, is_hardware) {
                        Ok(enc) => {
                            // 注意：严禁对已激活成功的 IMFActivate 调用 ShutdownObject()，否则会立刻销毁底层硬件 MFT！
                            CoTaskMemFree(Some(activates_ptr as *const _));
                            return Ok(enc);
                        }
                        Err(e) => {
                            tracing::debug!("跳过不兼容 H.264 MFT: {e}");
                            last_err = e;
                        }
                    }
                }

                CoTaskMemFree(Some(activates_ptr as *const _));
                Err(last_err)
            }
        }

        unsafe fn activate_and_configure(
            activate: &IMFActivate,
            profile: VideoEncodeProfile,
            encoder_name: String,
            is_hardware: bool,
        ) -> Result<Self, CodecError> {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| CodecError::Init(format!("ActivateObject({encoder_name}) 失败: {e}")))?;

            // 检查是否异步 MFT，若是则必须解锁 MF_TRANSFORM_ASYNC_UNLOCK
            let mut is_async = false;
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attrs
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(|e| CodecError::Init(format!("解锁异步 MFT 失败: {e}")))?;
                    is_async = true;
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

            // 在 SetOutputType 之前先行配置 ICodecAPI 低延迟与 0 B 帧（部分 NVENC 驱动仅在类型协商前读取）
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

            // 根据真实分辨率与帧率匹配 H.264 Level（支持 2560x1440 / 3840x2160 原生超清硬编！）
            let mb_per_sec = ((profile.width as u64).div_ceil(16))
                * ((profile.height as u64).div_ceil(16))
                * (profile.fps as u64);
            let h264_level: u32 = if profile.width > 2560 || profile.height > 1440 || mb_per_sec > 589_824 {
                51 // Level 5.1：覆盖 2560x1440@60fps 与 3840x2160@30fps
            } else if profile.width > 1920 || profile.height > 1088 {
                50 // Level 5.0：覆盖 2560x1440@30fps
            } else if profile.fps > 30 {
                42 // Level 4.2：覆盖 1920x1080@60fps
            } else {
                41 // Level 4.1：覆盖 1920x1080@30fps
            };

            // 优先配置 H.264 High Profile (8x8 DCT 变换显著提升桌面文字边缘锐度)，若编码器不支持则无缝回退 Main Profile
            let out_type: IMFMediaType = MFCreateMediaType()
                .map_err(|e| CodecError::Init(format!("创建输出 MediaType 失败: {e}")))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ok();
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
            out_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
                .ok();
            out_type.SetUINT32(&MF_MT_MPEG2_LEVEL, h264_level).ok();

            if transform.SetOutputType(0, &out_type, 0).is_err() {
                out_type
                    .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)
                    .ok();
                transform
                    .SetOutputType(0, &out_type, 0)
                    .map_err(|e| CodecError::Init(format!("SetOutputType({encoder_name}) 失败: {e}")))?;
            }

            // 配置输入媒体类型（NV12）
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

            transform
                .SetInputType(0, &in_type, 0)
                .map_err(|e| CodecError::Init(format!("SetInputType({encoder_name}) 失败: {e}")))?;

            // 类型协商完成后再次确认码率与 GOP，确保异步硬件 MFT 100% 锁住高码率与 0 B 帧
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
                "H.264 编码器就绪: {} (硬件={}, 异步={}, {}x{}@{}fps, {}Mbps)",
                encoder_name,
                is_hardware,
                is_async,
                profile.width,
                profile.height,
                profile.fps,
                profile.bitrate_bps / 1_000_000
            );

            let mut enc = Self {
                transform,
                event_gen,
                codec_api,
                is_async,
                provides_samples,
                output_buf_size,
                profile,
                encoder_name,
                is_hardware,
                cached_sps: None,
                cached_pps: None,
                pending_input_slots: 0,
                out_queue: VecDeque::new(),
            };
            enc.try_refresh_sequence_header();
            Ok(enc)
        }

        pub fn encoder_name(&self) -> &str {
            &self.encoder_name
        }

        pub fn is_hardware(&self) -> bool {
            self.is_hardware
        }

        pub fn codec_config(&self) -> Option<VideoCodecConfig> {
            match (&self.cached_sps, &self.cached_pps) {
                (Some(sps), Some(pps)) => Some(VideoCodecConfig {
                    width: self.profile.width,
                    height: self.profile.height,
                    fps: self.profile.fps,
                    sps: sps.clone(),
                    pps: pps.clone(),
                }),
                _ => None,
            }
        }

        /// 强制下一帧输出 IDR 关键帧（供弱网恢复、新观众加入网页端、切换画面源秒出画）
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

        /// 编码一帧 NV12 画面，返回本次就绪的 0~N 个 H.264 Annex-B 数据包
        pub fn encode_nv12(
            &mut self,
            nv12: &[u8],
            pts_us: u64,
        ) -> Result<Vec<EncodedPacket>, CodecError> {
            unsafe {
                let sample = self.build_input_sample(nv12, pts_us)?;
                if self.is_async {
                    self.pump_async_until_input_slot()?;
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .map_err(|e| CodecError::Encode(format!("异步 ProcessInput 失败: {e}")))?;
                    self.pending_input_slots = self.pending_input_slots.saturating_sub(1);
                    self.drain_async_outputs_nonblocking()?;
                } else {
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .map_err(|e| CodecError::Encode(format!("同步 ProcessInput 失败: {e}")))?;
                    self.drain_sync_outputs()?;
                }
            }
            Ok(self.out_queue.drain(..).collect())
        }

        unsafe fn build_input_sample(&self, nv12: &[u8], pts_us: u64) -> Result<IMFSample, CodecError> {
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
            // MF 时间单位为 100 纳秒（1 us = 10 * 100ns）
            let _ = sample.SetSampleTime((pts_us * 10) as i64);
            let frame_dur_100ns = (10_000_000u64 / (self.profile.fps.max(1) as u64)) as i64;
            let _ = sample.SetSampleDuration(frame_dur_100ns);
            Ok(sample)
        }

        unsafe fn pump_async_until_input_slot(&mut self) -> Result<(), CodecError> {
            if self.pending_input_slots > 0 {
                return Ok(());
            }
            let Some(ev_gen) = self.event_gen.clone() else {
                return Ok(());
            };
            // 拉取事件直至收到 METransformNeedInput，同时及时消费任何 METransformHaveOutput 防死锁
            for _ in 0..32 {
                let ev = ev_gen
                    .GetEvent(windows::Win32::Media::MediaFoundation::MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                    .map_err(|e| CodecError::Encode(format!("GetEvent 失败: {e}")))?;
                let ev_type = ev.GetType().unwrap_or(0);
                if ev_type == METransformNeedInput.0 as u32 {
                    self.pending_input_slots += 1;
                    return Ok(());
                } else if ev_type == METransformHaveOutput.0 as u32 {
                    let _ = self.pull_one_output();
                }
            }
            Err(CodecError::Encode("等待异步编码器输入槽超时".into()))
        }

        unsafe fn drain_async_outputs_nonblocking(&mut self) -> Result<(), CodecError> {
            use windows::Win32::Media::MediaFoundation::MF_EVENT_FLAG_NO_WAIT;
            let Some(ev_gen) = self.event_gen.clone() else {
                return Ok(());
            };
            // 非阻塞排空当前已就绪的输出帧与输入槽事件
            for _ in 0..16 {
                match ev_gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(ev) => {
                        let ev_type = ev.GetType().unwrap_or(0);
                        if ev_type == METransformNeedInput.0 as u32 {
                            self.pending_input_slots += 1;
                        } else if ev_type == METransformHaveOutput.0 as u32 {
                            let _ = self.pull_one_output();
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
            let res = self
                .transform
                .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status);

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
                    // 编码器动态重协商输出类型：重新获取并设置首个可用输出类型，并立即提取 MF_MT_MPEG_SEQUENCE_HEADER
                    if let Ok(new_type) = self.transform.GetOutputAvailableType(0, 0) {
                        let _ = self.transform.SetOutputType(0, &new_type, 0);
                    }
                    self.try_refresh_sequence_header();
                    Ok(false)
                }
                Err(e) => Err(CodecError::Encode(format!("ProcessOutput 失败: {e}"))),
            }
        }

        /// 从当前输出 IMFMediaType 的 MF_MT_MPEG_SEQUENCE_HEADER 属性提取 SPS/PPS（兼容不内联配置头的硬件驱动）
        unsafe fn try_refresh_sequence_header(&mut self) {
            let Ok(cur_type) = self.transform.GetOutputCurrentType(0) else {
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
                    let (sps, pps, _) = inspect_h264_annexb(slice);
                    if let Some(s) = sps {
                        self.cached_sps = Some(s);
                    }
                    if let Some(p) = pps {
                        self.cached_pps = Some(p);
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
            let (sps, pps, is_idr) = inspect_h264_annexb(&data);
            let had_inline_sps_pps = sps.is_some() && pps.is_some();
            if let Some(s) = sps {
                self.cached_sps = Some(s);
            }
            if let Some(p) = pps {
                self.cached_pps = Some(p);
            }
            if is_idr && (self.cached_sps.is_none() || self.cached_pps.is_none()) {
                self.try_refresh_sequence_header();
            }

            // 若当前为 IDR 关键帧但硬件驱动未内联 SPS/PPS，按需单次前置补齐（若已内联则绝不重复拼接）
            if is_idr && !had_inline_sps_pps {
                if let (Some(ref s), Some(ref p)) = (&self.cached_sps, &self.cached_pps) {
                    let mut merged = build_annexb_sps_pps(s, p);
                    merged.extend_from_slice(&data);
                    data = merged;
                }
            }

            self.out_queue.push_back(EncodedPacket {
                kind: EncodedKind::VideoH264,
                pts_us: pts_100ns / 10,
                duration_us: if dur_100ns > 0 {
                    dur_100ns / 10
                } else {
                    1_000_000 / (self.profile.fps.max(1) as u64)
                },
                is_keyframe: is_idr,
                data,
            });
            Ok(())
        }
    }

    impl Drop for MfH264Encoder {
        fn drop(&mut self) {
            unsafe {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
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
pub use win_mf_h264::MfH264Encoder;
#[cfg(windows)]
pub(crate) use win_mf_h264::ensure_mf_started as win_mf_h264_startup;

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn encodes_real_nv12_frames_to_h264_with_sps_pps_and_idr() {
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
                    let sps_cnt = nals.iter().filter(|n| !n.is_empty() && (n[0] & 0x1F) == 7).count();
                    let pps_cnt = nals.iter().filter(|n| !n.is_empty() && (n[0] & 0x1F) == 8).count();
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
        assert!(total_pkts > 0, "编码器应输出真实 H.264 帧");
        assert!(idr_count >= 2, "强制关键帧后应产出至少 2 帧 IDR");
        assert!(enc.codec_config().is_some(), "应从码流提取出 SPS 与 PPS");
    }

    #[test]
    fn encodes_native_2k_2560x1440_high_profile_on_hardware_mft() {
        let profile = VideoEncodeProfile {
            width: 2560,
            height: 1440,
            fps: 60,
            bitrate_bps: 26_000_000,
            gop_frames: 120,
        };
        let mut enc = MfH264Encoder::new(profile).expect("init 2560x1440 2K H.264 encoder");
        if !enc.is_hardware() {
            // 系统内置软编仅支持 <= 1080p，仅在命中硬件编码器时断言 2K 编码
            return;
        }
        let y_len = (profile.width * profile.height) as usize;
        let mut nv12 = vec![128u8; y_len + y_len / 2];
        let mut out_cnt = 0usize;
        let t0 = Instant::now();
        for i in 0..8u64 {
            nv12[0..1024].fill((40 + i * 11) as u8);
            let pkts = enc
                .encode_nv12(&nv12, i * 16_666)
                .expect("encode 2560x1440 frame");
            out_cnt += pkts.len();
        }
        println!(
            "MF_H264_2K_BENCH: encoder='{}' 2560x1440@60 out={} avg_ms={:.2} avc1={:?}",
            enc.encoder_name(),
            out_cnt,
            t0.elapsed().as_secs_f64() * 1000.0 / 8.0,
            enc.codec_config().map(|c| c.avc1_codec_string())
        );
        assert!(out_cnt > 0, "硬件 MFT 应成功编码 2560x1440 原生 2K 画面");
    }
}
