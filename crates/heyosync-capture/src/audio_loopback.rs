//! WASAPI 系统回环与 Win10 20H1+ 进程级回环采集（统一输出 48kHz Stereo i16 PCM 帧）

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u16 = 2;
/// 每次固定输出 1024 立体声采样帧（与 AAC-LC 每帧 1024 samples 对齐，约 21.33 ms）
pub const AAC_FRAME_SAMPLES: usize = 1024;

#[derive(Debug, Clone)]
pub struct CapturedAudioFrame {
    pub pts_us: u64,
    pub pcm_i16: Vec<i16>, // 长度 = AAC_FRAME_SAMPLES * 2
    pub rms: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackTarget {
    /// 进程级回环：排除指定 PID 树（整屏排除自身防自激）
    ExcludeProcessTree(u32),
    /// 进程级回环：仅采集指定 PID 树（单窗口屏蔽微信/系统提示音）
    IncludeProcessTree(u32),
    /// 标准设备级 WASAPI 回环（用于默认播放设备或指定虚拟声卡端点）
    DeviceEndpoint,
}

/// 计算立体声 i16 PCM 帧均方根能量（0.0 ~ 1.0），用于 200ms 非零信号探活
pub fn compute_pcm_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let f = (s as f64) / 32768.0;
            f * f
        })
        .sum();
    (sum_sq / (samples.len() as f64)).sqrt() as f32
}

/// 将任意声道/采样率 PCM 简单线性重采样为 48kHz 立体声 i16
pub fn convert_to_48k_stereo_i16(
    src_interleaved: &[f32],
    src_rate: u32,
    src_channels: u16,
    out: &mut Vec<i16>,
) {
    let ch = src_channels.max(1) as usize;
    let src_frames = src_interleaved.len() / ch;
    if src_frames == 0 || src_rate == 0 {
        return;
    }

    let ratio = (TARGET_SAMPLE_RATE as f64) / (src_rate as f64);
    let dst_frames = ((src_frames as f64) * ratio).round().max(1.0) as usize;
    out.reserve(dst_frames * 2);

    for i in 0..dst_frames {
        let pos = (i as f64) / ratio;
        let idx0 = (pos.floor() as usize).min(src_frames - 1);
        let idx1 = (idx0 + 1).min(src_frames - 1);
        let frac = (pos - (idx0 as f64)) as f32;

        let l0 = src_interleaved[idx0 * ch];
        let l1 = src_interleaved[idx1 * ch];
        let r0 = if ch >= 2 { src_interleaved[idx0 * ch + 1] } else { l0 };
        let r1 = if ch >= 2 { src_interleaved[idx1 * ch + 1] } else { l1 };

        let l = (l0 + (l1 - l0) * frac).clamp(-1.0, 1.0);
        let r = (r0 + (r1 - r0) * frac).clamp(-1.0, 1.0);
        out.push((l * 32767.0) as i16);
        out.push((r * 32767.0) as i16);
    }
}

#[cfg(windows)]
mod win_loopback {
    use super::*;
    use std::mem::size_of;
    use std::sync::Mutex;
    use windows::core::{implement, IUnknown, Interface, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
        IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
        AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
        AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        WAVEFORMATEX, WAVE_FORMAT_PCM,
    };
    use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
    use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, IAgileObject, IAgileObject_Impl,
        CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    #[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
    struct ActivationHandler {
        event: isize,
        result: Arc<Mutex<Option<Result<IAudioClient, String>>>>,
    }

    impl IAgileObject_Impl for ActivationHandler_Impl {}

    impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
        fn ActivateCompleted(
            &self,
            activateoperation: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
        ) -> windows::core::Result<()> {
            unsafe {
                let outcome = match activateoperation.as_ref() {
                    Some(op) => {
                        let mut hr = windows::core::HRESULT(0);
                        let mut unk: Option<IUnknown> = None;
                        if let Err(e) = op.GetActivateResult(&mut hr, &mut unk) {
                            Err(format!("GetActivateResult 失败: {e}"))
                        } else if hr.is_err() {
                            Err(format!("进程回环激活返回错误: {hr:?}"))
                        } else if let Some(u) = unk {
                            u.cast::<IAudioClient>()
                                .map_err(|e| format!("cast IAudioClient 失败: {e}"))
                        } else {
                            Err("激活结果为空".into())
                        }
                    }
                    None => Err("激活操作句柄为空".into()),
                };
                if let Ok(mut g) = self.result.lock() {
                    *g = Some(outcome);
                }
                let _ = SetEvent(HANDLE(self.event as *mut _));
            }
            Ok(())
        }
    }

    /// 尝试使用 Win10 20H1+ Process Loopback 激活上游截获 IAudioClient（本地静音物理扬声器后仍可截获音频！）
    unsafe fn activate_process_loopback(pid: u32, include: bool) -> Result<(IAudioClient, WAVEFORMATEX), String> {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if include {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        };

        // 构造 VT_BLOB PROPVARIANT 传递 AUDIOCLIENT_ACTIVATION_PARAMS
        let mut pv = PROPVARIANT::default();
        let pv_raw = &mut pv as *mut PROPVARIANT as *mut u8;
        // PROPVARIANT 内存布局（x64）：[0..2]=vt(VT_BLOB=65), [8..12]=cbSize, [16..24]=pBlobData
        *(pv_raw as *mut u16) = 65u16; // VT_BLOB
        *(pv_raw.add(8) as *mut u32) = size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
        *(pv_raw.add(16) as *mut *mut u8) = &mut params as *mut _ as *mut u8;

        let ev = CreateEventW(None, true, false, None)
            .map_err(|e| format!("CreateEventW 失败: {e}"))?;
        let res_slot = Arc::new(Mutex::new(None));
        let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
            event: ev.0 as isize,
            result: res_slot.clone(),
        }
        .into();

        let _op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&pv),
            &handler,
        )
        .map_err(|e| {
            let _ = CloseHandle(ev);
            format!("ActivateAudioInterfaceAsync 失败: {e}")
        })?;

        let _ = WaitForSingleObject(ev, 2500);
        let _ = CloseHandle(ev);
        // 防止 PROPVARIANT Drop 尝试 CoTaskMemFree 我们的栈变量 params
        std::mem::forget(pv);

        let client = res_slot
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or_else(|| Err("进程回环激活超时".into()))?;

        // Process Loopback 必须由调用方指定期望的捕获格式（48kHz Stereo 16-bit PCM）
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: TARGET_CHANNELS,
            nSamplesPerSec: TARGET_SAMPLE_RATE,
            nAvgBytesPerSec: TARGET_SAMPLE_RATE * (TARGET_CHANNELS as u32) * 2,
            nBlockAlign: TARGET_CHANNELS * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                200_000, // 20 ms 缓冲
                0,
                &fmt,
                None,
            )
            .map_err(|e| format!("Process Loopback IAudioClient::Initialize 失败: {e}"))?;

        Ok((client, fmt))
    }

    /// 激活标准设备级 WASAPI Loopback（支持指定设备 ID 或系统默认播放设备）
    unsafe fn activate_device_loopback(device_id: Option<&str>) -> Result<(IAudioClient, WAVEFORMATEX), String> {
        use windows::Win32::Media::Audio::{eConsole, eRender};

        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("创建 MMDeviceEnumerator 失败: {e}"))?;

        let dev = if let Some(id) = device_id {
            let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            enumerator
                .GetDevice(PCWSTR(wide.as_ptr()))
                .map_err(|e| format!("打开指定播放端点失败: {e}"))?
        } else {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("无可用默认音频播放设备: {e}"))?
        };

        let client: IAudioClient = dev
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("激活设备 IAudioClient 失败: {e}"))?;

        let mix_ptr = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat 失败: {e}"))?;
        let fmt = *mix_ptr;
        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            200_000,
            0,
            mix_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_ptr as *const _));
        init_res.map_err(|e| format!("设备 Loopback Initialize 失败: {e}"))?;

        Ok((client, fmt))
    }

    pub struct WasapiLoopbackStream {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        fmt: WAVEFORMATEX,
        pending_i16: Vec<i16>,
        f32_scratch: Vec<f32>,
        is_process_loopback: bool,
    }

    unsafe impl Send for WasapiLoopbackStream {}

    impl WasapiLoopbackStream {
        pub fn open(target: LoopbackTarget, device_id: Option<&str>) -> Result<Self, String> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let (client, fmt, is_proc) = match target {
                    LoopbackTarget::ExcludeProcessTree(pid) => {
                        match activate_process_loopback(pid, false) {
                            Ok((c, f)) => (c, f, true),
                            Err(e) => {
                                tracing::warn!("进程级回环不可用({e})，回退标准设备回环");
                                let (c, f) = activate_device_loopback(device_id)?;
                                (c, f, false)
                            }
                        }
                    }
                    LoopbackTarget::IncludeProcessTree(pid) => {
                        match activate_process_loopback(pid, true) {
                            Ok((c, f)) => (c, f, true),
                            Err(e) => {
                                tracing::warn!("单应用隔离回环不可用({e})，回退标准设备回环");
                                let (c, f) = activate_device_loopback(device_id)?;
                                (c, f, false)
                            }
                        }
                    }
                    LoopbackTarget::DeviceEndpoint => {
                        let (c, f) = activate_device_loopback(device_id)?;
                        (c, f, false)
                    }
                };

                let capture: IAudioCaptureClient = client
                    .GetService()
                    .map_err(|e| format!("获取 IAudioCaptureClient 失败: {e}"))?;
                client
                    .Start()
                    .map_err(|e| format!("启动音频回环 Start 失败: {e}"))?;

                Ok(Self {
                    client,
                    capture,
                    fmt,
                    pending_i16: Vec::with_capacity(AAC_FRAME_SAMPLES * 4),
                    f32_scratch: Vec::with_capacity(4096),
                    is_process_loopback: is_proc,
                })
            }
        }

        pub fn is_process_loopback(&self) -> bool {
            self.is_process_loopback
        }

        /// 拉取积攒的音频数据，满 1024 立体声样本立即吐出标准帧；静默时按节拍生成静音保持 A/V 同步
        pub fn poll_frames(&mut self, pts_us: u64, force_silence: bool) -> Vec<CapturedAudioFrame> {
            unsafe {
                loop {
                    let packet_len = self.capture.GetNextPacketSize().unwrap_or(0);
                    if packet_len == 0 {
                        break;
                    }
                    let mut data_ptr = std::ptr::null_mut();
                    let mut num_frames = 0u32;
                    let mut flags = 0u32;
                    if self
                        .capture
                        .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                        .is_err()
                    {
                        break;
                    }

                    let frames = num_frames as usize;
                    let ch = self.fmt.nChannels.max(1) as usize;
                    let is_silent = force_silence
                        || (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0
                        || data_ptr.is_null();

                    if is_silent {
                        let dst_frames = ((frames as u64) * (TARGET_SAMPLE_RATE as u64)
                            / (self.fmt.nSamplesPerSec.max(1) as u64))
                            .max(1) as usize;
                        self.pending_i16
                            .resize(self.pending_i16.len() + dst_frames * 2, 0);
                    } else {
                        let total_samples = frames * ch;
                        self.f32_scratch.clear();
                        let tag = self.fmt.wFormatTag as u32;
                        let bits = self.fmt.wBitsPerSample;

                        if (tag == WAVE_FORMAT_IEEE_FLOAT || tag == WAVE_FORMAT_EXTENSIBLE) && bits == 32 {
                            let s = std::slice::from_raw_parts(data_ptr as *const f32, total_samples);
                            self.f32_scratch.extend_from_slice(s);
                        } else if bits == 16 {
                            let s = std::slice::from_raw_parts(data_ptr as *const i16, total_samples);
                            self.f32_scratch
                                .extend(s.iter().map(|&v| (v as f32) / 32768.0));
                        } else if bits == 32 {
                            let s = std::slice::from_raw_parts(data_ptr as *const i32, total_samples);
                            self.f32_scratch
                                .extend(s.iter().map(|&v| (v as f32) / 2147483648.0));
                        }

                        if self.fmt.nSamplesPerSec == TARGET_SAMPLE_RATE
                            && self.fmt.nChannels == TARGET_CHANNELS
                            && bits == 16
                            && tag == WAVE_FORMAT_PCM as u32
                        {
                            let s = std::slice::from_raw_parts(data_ptr as *const i16, total_samples);
                            self.pending_i16.extend_from_slice(s);
                        } else {
                            convert_to_48k_stereo_i16(
                                &self.f32_scratch,
                                self.fmt.nSamplesPerSec,
                                self.fmt.nChannels,
                                &mut self.pending_i16,
                            );
                        }
                    }

                    let _ = self.capture.ReleaseBuffer(num_frames);
                }
            }

            let need = AAC_FRAME_SAMPLES * 2;
            let mut frames_out = Vec::new();
            let mut cur_pts = pts_us;
            while self.pending_i16.len() >= need {
                let chunk: Vec<i16> = self.pending_i16.drain(..need).collect();
                let rms = compute_pcm_rms(&chunk);
                frames_out.push(CapturedAudioFrame {
                    pts_us: cur_pts,
                    pcm_i16: chunk,
                    rms,
                });
                cur_pts += 21_333; // 1024 / 48000 s
            }
            frames_out
        }
    }

    impl Drop for WasapiLoopbackStream {
        fn drop(&mut self) {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }
}

#[cfg(windows)]
pub use win_loopback::WasapiLoopbackStream;

/// 检查静默或活跃辅助方法（供外部探活控制）
pub fn should_stop(flag: &Arc<AtomicBool>) -> bool {
    flag.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_mono_to_48k_stereo_with_valid_rms() {
        let mut mono = Vec::with_capacity(441);
        for i in 0..441 {
            mono.push((i as f32 * 0.1).sin() * 0.5);
        }
        let mut out = Vec::new();
        convert_to_48k_stereo_i16(&mono, 44_100, 1, &mut out);
        assert_eq!(out.len(), 480 * 2);
        let rms = compute_pcm_rms(&out);
        assert!(rms > 0.2 && rms < 0.5, "unexpected rms {rms}");
    }
}
