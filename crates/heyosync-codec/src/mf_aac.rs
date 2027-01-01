//! Windows Media Foundation 内置 AAC-LC 音频编码器（48kHz Stereo PCM -> Raw AAC-LC 帧，零外置 DLL 体积）

use crate::packet::{AudioCodecConfig, CodecError, EncodedKind, EncodedPacket};

#[cfg(windows)]
mod win_mf_aac {
    use super::*;
    use crate::mf_h264::{win_mf_free_activates, win_mf_h264_startup};
    use windows::core::Interface;
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, IMFMediaBuffer, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
        MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFTEnumEx, MFAudioFormat_AAC,
        MFAudioFormat_PCM, MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_E_TRANSFORM_NEED_MORE_INPUT,
        MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
        MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
        MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFMediaType_Audio,
    };
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    pub struct MfAacEncoder {
        transform: IMFTransform,
        provides_samples: bool,
        output_buf_size: u32,
        config: AudioCodecConfig,
    }

    unsafe impl Send for MfAacEncoder {}

    impl MfAacEncoder {
        pub fn new_48k_stereo(bitrate_bps: u32) -> Result<Self, CodecError> {
            win_mf_h264_startup();
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let out_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Audio,
                    guidSubtype: MFAudioFormat_AAC,
                };
                let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                MFTEnumEx(
                    MFT_CATEGORY_AUDIO_ENCODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    None,
                    Some(&out_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .map_err(|e| CodecError::Init(format!("MFTEnumEx AAC 失败: {e}")))?;

                if count == 0 || activates_ptr.is_null() {
                    win_mf_free_activates(activates_ptr, count);
                    return Err(CodecError::Init("未找到 Windows 内置 AAC 编码器".into()));
                }

                let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
                let transform_res = match slice[0].as_ref() {
                    Some(act) => act
                        .ActivateObject::<IMFTransform>()
                        .map_err(|e| CodecError::Init(format!("激活 AAC MFT 失败: {e}"))),
                    None => Err(CodecError::Init("AAC IMFActivate 为空".into())),
                };
                win_mf_free_activates(activates_ptr, count);
                let transform = transform_res?;

                // 输入：48kHz 2ch 16-bit PCM
                let in_type: IMFMediaType = MFCreateMediaType()
                    .map_err(|e| CodecError::Init(format!("创建 AAC 输入类型失败: {e}")))?;
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok();
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).ok();
                in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok();
                in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000).ok();
                in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).ok();
                in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).ok();
                in_type
                    .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 48_000 * 4)
                    .ok();

                transform
                    .SetInputType(0, &in_type, 0)
                    .map_err(|e| CodecError::Init(format!("AAC SetInputType 失败: {e}")))?;

                // 输出：48kHz 2ch Raw AAC-LC (payload_type = 0 表示裸 AAC，不含 ADTS 头)
                let out_type: IMFMediaType = MFCreateMediaType()
                    .map_err(|e| CodecError::Init(format!("创建 AAC 输出类型失败: {e}")))?;
                out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok();
                out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).ok();
                out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok();
                out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000).ok();
                out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).ok();
                out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).ok();
                out_type
                    .SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
                    .ok();
                let bytes_per_sec = match bitrate_bps {
                    0..=112_000 => 12_000,      // 96 kbps
                    112_001..=144_000 => 16_000, // 128 kbps
                    144_001..=176_000 => 20_000, // 160 kbps
                    _ => 24_000,                 // 192 kbps
                };
                out_type
                    .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)
                    .ok();

                transform
                    .SetOutputType(0, &out_type, 0)
                    .map_err(|e| CodecError::Init(format!("AAC SetOutputType 失败: {e}")))?;

                let info = transform.GetOutputStreamInfo(0).unwrap_or_default();
                let provides_samples =
                    (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                let output_buf_size = info.cbSize.max(4096);

                let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

                Ok(Self {
                    transform,
                    provides_samples,
                    output_buf_size,
                    config: AudioCodecConfig::aac_lc_48k_stereo(),
                })
            }
        }

        pub fn codec_config(&self) -> &AudioCodecConfig {
            &self.config
        }

        /// 输入 48kHz Stereo i16 PCM 块，返回编出的 0~N 帧 Raw AAC-LC 数据包
        pub fn encode_pcm(
            &mut self,
            pcm_i16: &[i16],
            pts_us: u64,
        ) -> Result<Vec<EncodedPacket>, CodecError> {
            if pcm_i16.is_empty() {
                return Ok(Vec::new());
            }
            unsafe {
                let byte_len = pcm_i16.len() * 2;
                let sample: IMFSample = MFCreateSample()
                    .map_err(|e| CodecError::Encode(format!("AAC MFCreateSample: {e}")))?;
                let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(byte_len as u32)
                    .map_err(|e| CodecError::Encode(format!("AAC MFCreateMemoryBuffer: {e}")))?;

                let mut dst = std::ptr::null_mut();
                buffer
                    .Lock(&mut dst, None, None)
                    .map_err(|e| CodecError::Encode(format!("AAC Buffer Lock: {e}")))?;
                std::ptr::copy_nonoverlapping(pcm_i16.as_ptr() as *const u8, dst, byte_len);
                let _ = buffer.Unlock();
                buffer.SetCurrentLength(byte_len as u32).ok();

                sample.AddBuffer(&buffer).ok();
                sample.SetSampleTime((pts_us * 10) as i64).ok();
                let frames = (pcm_i16.len() / 2) as u64;
                let dur_100ns = (frames * 10_000_000 / 48_000) as i64;
                sample.SetSampleDuration(dur_100ns).ok();

                self.transform
                    .ProcessInput(0, &sample, 0)
                    .map_err(|e| CodecError::Encode(format!("AAC ProcessInput 失败: {e}")))?;

                let mut out = Vec::new();
                loop {
                    let out_sample = if self.provides_samples {
                        None
                    } else {
                        let s = MFCreateSample()
                            .map_err(|e| CodecError::Encode(format!("AAC out sample: {e}")))?;
                        let b = MFCreateMemoryBuffer(self.output_buf_size)
                            .map_err(|e| CodecError::Encode(format!("AAC out buf: {e}")))?;
                        s.AddBuffer(&b).ok();
                        Some(s)
                    };

                    let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                        dwStreamID: 0,
                        pSample: std::mem::ManuallyDrop::new(out_sample),
                        dwStatus: 0,
                        pEvents: std::mem::ManuallyDrop::new(None),
                    };
                    let mut status = 0u32;
                    let res = self.transform.ProcessOutput(
                        0,
                        std::slice::from_mut(&mut out_buf),
                        &mut status,
                    );
                    let ret_sample = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
                    let _ = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);

                    match res {
                        Ok(()) => {
                            if let Some(s) = ret_sample {
                                let b = s.ConvertToContiguousBuffer().map_err(|e| {
                                    CodecError::Encode(format!("AAC ConvertToContiguousBuffer: {e}"))
                                })?;
                                let mut ptr = std::ptr::null_mut();
                                let mut len = 0u32;
                                b.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| {
                                    CodecError::Encode(format!("AAC out lock: {e}"))
                                })?;
                                let data = if len > 0 && !ptr.is_null() {
                                    std::slice::from_raw_parts(ptr, len as usize).to_vec()
                                } else {
                                    Vec::new()
                                };
                                let _ = b.Unlock();
                                if !data.is_empty() {
                                    let t = s.GetSampleTime().unwrap_or(0).max(0) as u64;
                                    out.push(EncodedPacket {
                                        kind: EncodedKind::AudioAac,
                                        pts_us: t / 10,
                                        duration_us: 21_333,
                                        is_keyframe: true,
                                        data,
                                    });
                                }
                            }
                        }
                        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                        Err(e) => return Err(CodecError::Encode(format!("AAC ProcessOutput: {e}"))),
                    }
                }
                Ok(out)
            }
        }
    }

    impl Drop for MfAacEncoder {
        fn drop(&mut self) {
            unsafe {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                    let _ = shutdown.Shutdown();
                }
            }
        }
    }
}

#[cfg(windows)]
pub use win_mf_aac::MfAacEncoder;

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn encodes_48k_stereo_pcm_sine_to_raw_aac_packets() {
        let mut enc = MfAacEncoder::new_48k_stereo(160_000).expect("init MF AAC encoder");
        let mut pcm = vec![0i16; 1024 * 2];
        for i in 0..1024 {
            let v = ((i as f32) * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 12_000.0;
            pcm[i * 2] = v as i16;
            pcm[i * 2 + 1] = v as i16;
        }
        let mut total = 0usize;
        for step in 0..8u64 {
            let pkts = enc.encode_pcm(&pcm, step * 21_333).expect("encode aac");
            total += pkts.len();
        }
        assert!(total > 0, "AAC 编码器应产出有效音频帧");
    }
}
