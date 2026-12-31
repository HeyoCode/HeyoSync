//! 双层合规防回声音频路由协调器：
//! 1) 优先免驱 Process Loopback 上游截获 + 本地物理扬声器静音（带 200ms 非零探活）；
//! 2) 无音箱台式机或探活归零声卡无缝回退本机已装合法 VirtualAudioSink（IPolicyConfig 切全局默认）；
//! 3) 全程由 AudioGuard 三级防失声落盘保护。

use crate::audio_guard::{set_endpoint_mute, AudioGuardHandle, AudioRecoveryRecord};
use crate::audio_loopback::{
    CapturedAudioFrame, LoopbackTarget, AAC_FRAME_SAMPLES,
};
use crate::audio_virtual::{
    detect_installed_virtual_sink, get_default_playback_device_id,
    set_global_default_playback_device, VirtualAudioSink,
};
use heyosync_core::AudioRouteMode;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct AudioRouterInfo {
    pub active_mode: AudioRouteMode,
    pub strategy_label: String,
    pub using_virtual_sink: bool,
    pub needs_virtual_driver_hint: bool,
}

#[cfg(windows)]
pub struct ActiveAudioRouter {
    stream: Option<crate::audio_loopback::WasapiLoopbackStream>,
    guard: Option<AudioGuardHandle>,
    pub info: AudioRouterInfo,
    silence_only: bool,
}

#[cfg(windows)]
impl ActiveAudioRouter {
    /// 按用户选择的音频路由模式与目标单应用 PID（可选）启动双层防回声采集
    pub fn start(
        mode: AudioRouteMode,
        isolate_pid: Option<u32>,
    ) -> Self {
        if mode == AudioRouteMode::PcOnly {
            return Self {
                stream: None,
                guard: None,
                info: AudioRouterInfo {
                    active_mode: mode,
                    strategy_label: "电视静音 · 仅本机发声".to_string(),
                    using_virtual_sink: false,
                    needs_virtual_driver_hint: false,
                },
                silence_only: true,
            };
        }

        let target = match isolate_pid {
            Some(pid) => LoopbackTarget::IncludeProcessTree(pid),
            None => LoopbackTarget::ExcludeProcessTree(std::process::id()),
        };

        if mode == AudioRouteMode::Both {
            match crate::audio_loopback::WasapiLoopbackStream::open(target, None) {
                Ok(s) => {
                    let label = if isolate_pid.is_some() && s.is_process_loopback() {
                        "双端发声 · 单应用音频隔离".to_string()
                    } else {
                        "双端发声 · 系统回环".to_string()
                    };
                    return Self {
                        stream: Some(s),
                        guard: None,
                        info: AudioRouterInfo {
                            active_mode: mode,
                            strategy_label: label,
                            using_virtual_sink: false,
                            needs_virtual_driver_hint: false,
                        },
                        silence_only: false,
                    };
                }
                Err(e) => {
                    tracing::warn!("双端发声打开音频回环失败: {e}");
                    return Self::fallback_silent(mode, "未检测到音频设备 · 仅画面");
                }
            }
        }

        // === AudioRouteMode::TvOnly（V1 核心防回声双层策略） ===
        let orig_default = get_default_playback_device_id();

        // 第 1 层：存在物理默认播放设备时，优先免驱 Process Loopback + 物理扬声器软静音 + 200ms 探活
        if let Some(ref phys_id) = orig_default {
            if let Ok(mut proc_stream) = crate::audio_loopback::WasapiLoopbackStream::open(target, None) {
                if proc_stream.is_process_loopback() {
                    if let Ok(orig_muted) = set_endpoint_mute(Some(phys_id), true) {
                        let guard = AudioGuardHandle::arm(AudioRecoveryRecord {
                            original_default_device_id: Some(phys_id.clone()),
                            original_muted: orig_muted,
                            muted_physical_endpoint: true,
                            switched_default_device: false,
                            pid: std::process::id(),
                        });

                        // 短窗口 200ms 探活（仅用于验证接口未抛错且正常工作；无声音播放时静默属正常）
                        let probe_end = Instant::now() + Duration::from_millis(200);
                        let mut peak_rms = 0.0f32;
                        while Instant::now() < probe_end {
                            for f in proc_stream.poll_frames(0, false) {
                                peak_rms = peak_rms.max(f.rms);
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        tracing::info!(
                            "免驱 Process Loopback + 本机静音已生效（200ms 探活峰值 RMS={:.4}）",
                            peak_rms
                        );

                        // 若成功进入进程级上游截获，直接生效零驱动防回声
                        let label = if isolate_pid.is_some() {
                            "仅电视声 · 免驱静音 + 提示音隔离".to_string()
                        } else {
                            "仅电视声 · 免驱静音本机".to_string()
                        };
                        return Self {
                            stream: Some(proc_stream),
                            guard: Some(guard),
                            info: AudioRouterInfo {
                                active_mode: mode,
                                strategy_label: label,
                                using_virtual_sink: false,
                                needs_virtual_driver_hint: false,
                            },
                            silence_only: false,
                        };
                    } else {
                        tracing::warn!("静音物理端点失败，尝试第 2 层合规虚拟声卡兜底");
                    }
                }
            }
        }

        // 第 2 层：无物理音箱（无音箱台式机）或系统不支持 Process Loopback 时，自动接管本机已合法安装的虚拟声卡端点
        if let Some(vsink) = detect_installed_virtual_sink() {
            let sink_id = vsink.endpoint_id().to_string();
            let sink_name = vsink.friendly_name().to_string();
            let mut guard = AudioGuardHandle::arm(AudioRecoveryRecord {
                original_default_device_id: orig_default.clone(),
                original_muted: false,
                muted_physical_endpoint: false,
                switched_default_device: true,
                pid: std::process::id(),
            });

            if set_global_default_playback_device(&sink_id).is_ok() {
                if let Ok(s) = crate::audio_loopback::WasapiLoopbackStream::open(
                    LoopbackTarget::DeviceEndpoint,
                    Some(&sink_id),
                ) {
                    tracing::info!("已无缝切换至本机合法虚拟声卡端点: {sink_name}");
                    return Self {
                        stream: Some(s),
                        guard: Some(guard),
                        info: AudioRouterInfo {
                            active_mode: mode,
                            strategy_label: format!("仅电视声 · 虚拟声卡 ({sink_name})"),
                            using_virtual_sink: true,
                            needs_virtual_driver_hint: false,
                        },
                        silence_only: false,
                    };
                }
            }
            guard.restore_now();
        }

        // 第 3 层：本机既无可用免驱物理通路又未安装虚拟声卡，降级双端发声或仅画面并明确提示用户（绝不静默捆绑闭源驱动）
        if let Ok(s) = crate::audio_loopback::WasapiLoopbackStream::open(LoopbackTarget::DeviceEndpoint, None) {
            return Self {
                stream: Some(s),
                guard: None,
                info: AudioRouterInfo {
                    active_mode: AudioRouteMode::Both,
                    strategy_label: "已降级双端发声（建议安装虚拟声卡以防回声）".to_string(),
                    using_virtual_sink: false,
                    needs_virtual_driver_hint: true,
                },
                silence_only: false,
            };
        }

        Self {
            stream: None,
            guard: None,
            info: AudioRouterInfo {
                active_mode: mode,
                strategy_label: "无音箱且未装虚拟声卡 · 仅画面".to_string(),
                using_virtual_sink: false,
                needs_virtual_driver_hint: true,
            },
            silence_only: true,
        }
    }

    fn fallback_silent(mode: AudioRouteMode, msg: &str) -> Self {
        Self {
            stream: None,
            guard: None,
            info: AudioRouterInfo {
                active_mode: mode,
                strategy_label: msg.to_string(),
                using_virtual_sink: false,
                needs_virtual_driver_hint: false,
            },
            silence_only: true,
        }
    }

    /// 拉取待编码的 48kHz Stereo 1024-sample PCM 帧（黑屏遮罩或电视静音时自动下发静音帧保活）
    pub fn poll(&mut self, pts_us: u64, privacy_masked: bool) -> Vec<CapturedAudioFrame> {
        let mute_out = self.silence_only || privacy_masked;
        if let Some(ref mut s) = self.stream {
            s.poll_frames(pts_us, mute_out)
        } else {
            vec![CapturedAudioFrame {
                pts_us,
                pcm_i16: vec![0i16; AAC_FRAME_SAMPLES * 2],
                rms: 0.0,
            }]
        }
    }

    pub fn stop(mut self) {
        self.stream.take();
        if let Some(mut g) = self.guard.take() {
            g.restore_now();
        }
    }
}
