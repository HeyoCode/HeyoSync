//! 实时画面投屏会话总编排（全链路旗舰升级版）：
//! - 全 GPU 显存零回读直通：DXGI/WGC -> `ID3D11VideoProcessor` (BT.709 NV12) -> `IMFDXGIDeviceManager` 硬编；
//! - 智能双栈编码协商：HeyoSync TV 优先硬件 HEVC (H.265，解锁最高 4K@60fps 并省流 ~40%)，老电视/网页/DLNA 自动平滑回退 H.264；
//! - DWM 脏帧感知 VFR：静态桌面自动收敛至 4fps 心跳保活（省流 95%+），画面一动下一帧 0ms 满血恢复 60fps；
//! - 48kHz 16-bit 无损 LPCM 10ms 极速音频直通（配合多相 Sinc 抗混叠重采样 + TPDF 抖动）+ 网页端按需 192kbps AAC 双轨协同。

use base64::Engine;
use heyosync_capture::{
    open_capture_source, ActiveAudioRouter, CaptureError, CaptureSourceInfo, CaptureSourceKind,
    AAC_FRAME_SAMPLES, LPCM_10MS_SAMPLES,
};
use heyosync_codec::{
    negotiate_encode_profile, negotiate_encode_profile_for_codec, wrap_aac_adts, EncodedKind,
    EncodedPacket, MfAacEncoder, MfVideoEncoder, VideoCodecKind,
};
use heyosync_core::{
    append_log_line, pick_available_tcp_port, AudioRouteMode, QualityPreset,
    DLNA_LIVE_TS_PORT_RANGE, WEB_RECEIVER_PORT_RANGE,
};
use heyosync_dlna::{DlnaClient, LiveTsMuxer, LiveTsServer};
use heyosync_stream::{
    render_qr_svg, CongestionAction, CongestionController, TvStreamClient, WebReceiverServer,
};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::broadcast;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartLiveCastReq {
    pub source_id: String,
    pub transport: String, // "heyosync-tv" | "web" | "dlna-ts"
    pub device_id: Option<String>,
    pub pseudo_content_length: Option<bool>,
    pub pin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSessionDto {
    pub source_id: String,
    pub source_title: String,
    pub source_kind: CaptureSourceKind,
    pub is_hdr: bool,
    pub encoder_name: String,
    pub is_hardware: bool,
    pub audio_strategy: String,
    pub needs_virtual_driver_hint: bool,
    pub web_url: String,
    pub qr_svg: String,
    pub dlna_live_url: Option<String>,
    pub tv_connected_name: Option<String>,
    pub tv_version_code: Option<u32>,
    pub encode_width: u32,
    pub encode_height: u32,
    pub encode_fps: u32,
}

pub struct LiveStats {
    pub fps: AtomicU32,
    pub bitrate_kbps: AtomicU32,
    pub audio_strategy: StdMutex<String>,
    pub needs_virtual_hint: AtomicBool,
}

/// Windows 高精度 1ms 系统时钟守卫（RAII）：
/// 开播时提升定时器精度防止最小化进后台触发 EcoQoS 15.625ms 定时器合并导致 60fps 腰斩，停投 Drop 时自动释放归还节电态
struct WinTimerPeriodGuard {
    #[cfg(windows)]
    active: bool,
}

impl WinTimerPeriodGuard {
    fn acquire() -> Self {
        #[cfg(windows)]
        {
            #[link(name = "winmm")]
            extern "system" {
                fn timeBeginPeriod(uPeriod: u32) -> u32;
            }
            let ok = unsafe { timeBeginPeriod(1) == 0 };
            Self { active: ok }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

impl Drop for WinTimerPeriodGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(uPeriod: u32) -> u32;
            }
            unsafe {
                let _ = timeEndPeriod(1);
            }
            self.active = false;
        }
    }
}

pub struct ActiveLiveSession {
    pub dto: LiveSessionDto,
    pub stats: Arc<LiveStats>,
    pub web_server: WebReceiverServer,
    tv_client: Option<Arc<TvStreamClient>>,
    dlna_live_server: Option<LiveTsServer>,
    dlna_av_transport: Option<String>,
    stop_flag: Arc<AtomicBool>,
    privacy_masked: Arc<AtomicBool>,
    force_idr_flag: Arc<AtomicBool>,
    audio_stop_flag: Arc<AtomicBool>,
    audio_thread: Option<JoinHandle<()>>,
    video_thread: Option<JoinHandle<()>>,
    packet_tx: broadcast::Sender<Arc<EncodedPacket>>,
    ts_tx: Option<broadcast::Sender<Arc<Vec<u8>>>>,
    ts_muxer: Option<Arc<StdMutex<LiveTsMuxer>>>,
    start_instant: Instant,
    audio_mode: AudioRouteMode,
    source_pid: Option<u32>,
    isolate_pid: Option<u32>,
    use_lpcm_tv: bool,
    web_audio_viewers_fn: Arc<dyn Fn() -> u32 + Send + Sync>,
    app_lang: String,
    _timer_guard: WinTimerPeriodGuard,
}

fn append_lang_query(url: &str, lang: &str) -> String {
    let base = url.split('?').next().unwrap_or(url);
    format!("{base}?lang={lang}")
}

/// 尝试创建视频编码器：优先绑定捕获源同显卡 `ID3D11Device` 开启显存零回读直通，跨显卡笔记本自动回退系统内存桥接
fn open_video_encoder_smart(
    codec: VideoCodecKind,
    profile: heyosync_codec::VideoEncodeProfile,
    capturer: &dyn heyosync_capture::VideoCaptureSource,
) -> Result<MfVideoEncoder, heyosync_codec::CodecError> {
    #[cfg(windows)]
    if let Some(dev) = capturer.d3d11_device() {
        if let Ok(enc) = MfVideoEncoder::new_with_codec(codec, profile, Some(dev)) {
            return Ok(enc);
        }
    }
    MfVideoEncoder::new_with_codec(codec, profile, None)
}

impl ActiveLiveSession {
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        app: AppHandle,
        source: CaptureSourceInfo,
        lan_ip: Ipv4Addr,
        quality: QualityPreset,
        audio_mode: AudioRouteMode,
        isolate_app_audio: bool,
        tv_client: Option<Arc<TvStreamClient>>,
        dlna_target: Option<(String, bool)>,
        dlna_client: DlnaClient,
        app_lang: String,
    ) -> Result<Self, String> {
        // 开启会话级 1ms 高精度定时器守卫（停投 Drop 自动释放）
        let timer_guard = WinTimerPeriodGuard::acquire();

        // 1. 打开捕获源获取真实物理宽高（例如 3840x2160 4K / 2560x1440 2K 显示器或实际窗口尺寸）
        let mut capturer =
            open_capture_source(&source).map_err(|e| format!("打开捕获源失败: {e}"))?;
        let (src_w, src_h) = capturer.source_size();

        // 2. 智能双栈协商：当直连支持硬解 HEVC 的 HeyoSync TV 且本机具备硬件 HEVC 编码器时，优选 HEVC（省流 ~40% 并解锁 4K@60fps）
        let can_try_hevc = tv_client
            .as_ref()
            .is_some_and(|c| c.hello_ack.supports_hevc)
            && dlna_target.is_none()
            && MfVideoEncoder::has_hardware_hevc();

        let mut chosen_profile = None;
        let mut chosen_encoder = None;

        if can_try_hevc {
            if let Some(ref client) = tv_client {
                let ack = &client.hello_ack;
                let hevc_w = ack.hevc_max_width.or(ack.max_width).or(Some(3840));
                let hevc_h = ack.hevc_max_height.or(ack.max_height).or(Some(2160));
                let hevc_blocks = ack
                    .hevc_max_blocks_per_sec
                    .or(ack.max_blocks_per_sec)
                    .or(Some(1_944_000));
                let prof = negotiate_encode_profile_for_codec(
                    quality,
                    src_w,
                    src_h,
                    VideoCodecKind::Hevc,
                    hevc_w,
                    hevc_h,
                    hevc_blocks,
                );
                if let Ok(enc) = open_video_encoder_smart(VideoCodecKind::Hevc, prof, &*capturer) {
                    chosen_profile = Some(prof);
                    chosen_encoder = Some(enc);
                }
            }
        }

        // 若未启用或不支持硬件 HEVC，无缝回退全设备 100% 兼容的 H.264 High Profile
        let (profile, mut video_encoder) = if let (Some(p), Some(e)) = (chosen_profile, chosen_encoder)
        {
            (p, e)
        } else {
            let (tv_max_w, tv_max_h, tv_max_blocks) = if let Some(ref client) = tv_client {
                let ack = &client.hello_ack;
                if let (Some(mw), Some(mh)) = (ack.max_width, ack.max_height) {
                    (Some(mw), Some(mh), ack.max_blocks_per_sec)
                } else if ack.sdk_int > 0 && ack.sdk_int <= 23 {
                    (Some(1920), Some(1080), Some(244_800))
                } else {
                    (Some(1920), Some(1080), Some(489_600))
                }
            } else {
                (Some(2560), Some(1440), Some(864_000))
            };

            let mut prof =
                negotiate_encode_profile(quality, src_w, src_h, tv_max_w, tv_max_h, tv_max_blocks);
            let enc = match open_video_encoder_smart(VideoCodecKind::H264, prof, &*capturer) {
                Ok(e) => e,
                Err(_) if prof.width > 1920 || prof.height > 1080 => {
                    prof = negotiate_encode_profile(
                        quality,
                        src_w,
                        src_h,
                        Some(1920),
                        Some(1080),
                        Some(489_600),
                    );
                    open_video_encoder_smart(VideoCodecKind::H264, prof, &*capturer)
                        .map_err(|e| format!("初始化视频编码器失败: {e}"))?
                }
                Err(e) => return Err(format!("初始化视频编码器失败: {e}")),
            };
            (prof, enc)
        };

        let is_hardware = video_encoder.is_hardware();
        let is_hdr = source.is_hdr || capturer.is_hdr();

        // 当直连支持 LPCM 的 HeyoSync TV 且非弱网省流档时，启用 48kHz 16-bit 无损 LPCM 10ms 极速直通
        let use_lpcm_tv = tv_client
            .as_ref()
            .is_some_and(|c| c.hello_ack.supports_lpcm)
            && dlna_target.is_none()
            && quality != QualityPreset::LowBandwidth;

        // 3. 在发送 STREAM_START 前预热编码 1~4 帧，提取真实的 VPS/SPS/PPS 与首帧 IDR/IRAP
        // 将 start_instant 置于预热之前并记录 max_warm_pts，确保正式视频帧 PTS 严格单调大于预热帧
        let start_instant = Instant::now();
        let mut initial_idr: Option<Arc<EncodedPacket>> = None;
        let mut max_warm_pts: u64 = 0;
        for step in 0..4u64 {
            if video_encoder.codec_config().is_some() && initial_idr.is_some() {
                break;
            }
            let warm_pts = step * 16_666;
            max_warm_pts = max_warm_pts.max(warm_pts);
            let pkts_opt = {
                #[cfg(windows)]
                {
                    if video_encoder.is_gpu_zero_copy() {
                        if let Some(Ok((gpu_tex, _, _))) = capturer.next_gpu_nv12_frame(
                            profile.width,
                            profile.height,
                            false,
                            false,
                        ) {
                            match video_encoder.encode_d3d11_texture(gpu_tex, warm_pts) {
                                Ok(p) => Some(p),
                                Err(err) => {
                                    tracing::warn!(
                                        "预热期 D3D11 显存零回读硬编受限，自动切回内存 NV12 管线: {err}"
                                    );
                                    video_encoder.disable_gpu_zero_copy();
                                    None
                                }
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                #[cfg(not(windows))]
                {
                    None
                }
            };

            let pkts = match pkts_opt {
                Some(p) => Some(p),
                None => capturer
                    .next_nv12_frame(profile.width, profile.height, warm_pts, false, false)
                    .ok()
                    .and_then(|(warm_frame, _)| {
                        video_encoder.encode_nv12(warm_frame.nv12, warm_pts).ok()
                    }),
            };

            if let Some(pkts) = pkts {
                for mut p in pkts {
                    if p.is_keyframe && initial_idr.is_none() {
                        p.pts_us = 0;
                        initial_idr = Some(Arc::new(p));
                    }
                }
            }
        }
        let initial_vcfg = video_encoder.codec_config();

        // 在预热完成后再生成真实编码器名称徽章，如实反映是否保持全 GPU 显存零回读直通
        let gpu_zero_copy = video_encoder.is_gpu_zero_copy();
        let codec_badge = match video_encoder.codec_kind() {
            VideoCodecKind::Hevc => "HEVC",
            VideoCodecKind::H264 => "H.264",
        };
        let encoder_name = if gpu_zero_copy {
            format!("{} ({codec_badge} · GPU直通)", video_encoder.encoder_name())
        } else {
            format!("{} ({codec_badge})", video_encoder.encoder_name())
        };

        append_log_line(
            "INFO",
            "codec",
            &format!(
                "实时投屏启动: 源={}x{} -> 输出={}x{}@{}fps ({:.1} Mbps, 编码器={}, LPCM={})",
                src_w,
                src_h,
                profile.width,
                profile.height,
                profile.fps,
                profile.bitrate_bps as f64 / 1_000_000.0,
                encoder_name,
                use_lpcm_tv
            ),
        );

        let (packet_tx, _) = broadcast::channel::<Arc<EncodedPacket>>(256);
        let force_idr_flag = Arc::new(AtomicBool::new(true));
        let idr_cb_flag = force_idr_flag.clone();

        // 4. 若已握手 HeyoSync TV 原生接收端，携带真实 VPS/SPS/PPS + 首帧关键帧建立 TCP 19841 超低延迟通道
        let (tv_connected_name, tv_version_code) = if let Some(ref client) = tv_client {
            client.set_tv_audio_enabled(audio_mode != AudioRouteMode::PcOnly);
            client
                .start_live_stream(
                    profile.width,
                    profile.height,
                    profile.fps,
                    initial_vcfg.as_ref(),
                    use_lpcm_tv,
                    initial_idr.clone(),
                    packet_tx.subscribe(),
                )
                .await
                .map_err(|e| format!("启动 HeyoSync TV 私有低延迟通道失败: {e}"))?;
            (
                Some(client.hello_ack.device_name.clone()),
                Some(client.hello_ack.version_code),
            )
        } else {
            (None, None)
        };

        // 5. 智能预分配空闲端口启动网页极速端（优先 19870..19889，遇占用毫秒级自动避让）
        let (web_port, web_avoided) = pick_available_tcp_port(lan_ip, WEB_RECEIVER_PORT_RANGE);
        if web_avoided {
            append_log_line(
                "WARN",
                "ports",
                &format!("网页接收端首选端口被占用，已自动避让至端口 {web_port}"),
            );
        }
        let web_server = WebReceiverServer::start(lan_ip, web_port, packet_tx.clone(), move || {
            idr_cb_flag.store(true, Ordering::Relaxed);
        })
        .await
        .map_err(|e| format!("启动网页极速端失败: {e}"))?;

        web_server
            .set_audio_enabled(audio_mode != AudioRouteMode::PcOnly)
            .await;
        if let Some(ref vcfg) = initial_vcfg {
            web_server.update_video_config(vcfg.clone()).await;
        }
        let raw_web_url = web_server.receiver_url().await;
        let web_url = append_lang_query(&raw_web_url, &app_lang);
        let qr_svg = render_qr_svg(&web_url);

        // 6. 若选择了 DLNA 实时 MPEG-TS 兜底通道，自动避让占用端口拉起 TS HTTP 流
        let (ts_tx, ts_muxer, dlna_live_server, dlna_av_transport, dlna_live_url) =
            if let Some((av_url, pseudo_len)) = dlna_target {
                let (ts_port, ts_avoided) =
                    pick_available_tcp_port(lan_ip, DLNA_LIVE_TS_PORT_RANGE);
                if ts_avoided {
                    append_log_line(
                        "WARN",
                        "ports",
                        &format!("DLNA 实时流首选端口被占用，已自动避让至端口 {ts_port}"),
                    );
                }
                let (tx, _) = broadcast::channel::<Arc<Vec<u8>>>(128);
                let srv = LiveTsServer::start(lan_ip, ts_port, tx.clone(), pseudo_len)
                    .await
                    .map_err(|e| format!("启动 DLNA 实时流服务失败: {e}"))?;
                let live_url = srv.stream_url().to_string();
                let mux = Arc::new(StdMutex::new(LiveTsMuxer::new()));
                (
                    Some(tx),
                    Some(mux),
                    Some(srv),
                    Some(av_url),
                    Some(live_url),
                )
            } else {
                (None, None, None, None, None)
            };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let privacy_masked = Arc::new(AtomicBool::new(false));

        let source_pid = if source.kind == CaptureSourceKind::Window {
            source.pid
        } else {
            None
        };
        let isolate_pid = if isolate_app_audio { source_pid } else { None };

        let stats = Arc::new(LiveStats {
            fps: AtomicU32::new(0),
            bitrate_kbps: AtomicU32::new(0),
            audio_strategy: StdMutex::new("初始化音频中…".to_string()),
            needs_virtual_hint: AtomicBool::new(false),
        });

        let web_audio_viewers_fn = web_server.audio_viewer_counter();
        let web_lagged_fn = web_server.lagged_checker();

        let audio_stop_flag = Arc::new(AtomicBool::new(false));
        let (audio_thread, audio_strategy, needs_virtual_hint) = spawn_audio_worker(
            audio_mode,
            isolate_pid,
            use_lpcm_tv,
            web_audio_viewers_fn.clone(),
            start_instant,
            stop_flag.clone(),
            audio_stop_flag.clone(),
            privacy_masked.clone(),
            packet_tx.clone(),
            ts_tx.clone(),
            ts_muxer.clone(),
            stats.clone(),
        );

        let v_stop = stop_flag.clone();
        let v_mask = privacy_masked.clone();
        let v_idr = force_idr_flag.clone();
        let v_pkt_tx = packet_tx.clone();
        let v_ts_tx = ts_tx.clone();
        let v_ts_mux = ts_muxer.clone();
        let v_stats = stats.clone();
        let v_app = app.clone();
        let v_tv_ref = tv_client.clone();
        let (cfg_tx, cfg_rx) = tokio::sync::oneshot::channel();
        let mut cfg_tx = Some(cfg_tx);

        // 独立低优预览缩略图编码通道：将 BMP/Base64/IPC 序列化移出 60fps 视频采集硬编热路径
        let (preview_tx, preview_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
        let preview_app = app.clone();
        std::thread::Builder::new()
            .name("heyosync-live-preview".to_string())
            .spawn(move || {
                while let Ok(rgba) = preview_rx.recv() {
                    let bmp = encode_rgba_to_bmp_24(&rgba, 320, 180);
                    let b64 = base64::engine::general_purpose::STANDARD.encode(bmp);
                    let _ = preview_app.emit(
                        "heyosync://live-preview",
                        format!("data:image/bmp;base64,{b64}"),
                    );
                }
            })
            .ok();

        let video_thread = std::thread::Builder::new()
            .name("heyosync-video-cast".to_string())
            .spawn(move || {
                let frame_interval = Duration::from_micros(1_000_000 / profile.fps.max(1) as u64);
                let vfr_heartbeat_interval = Duration::from_millis(250); // 静态画面 4fps 低功耗保活
                let mut next_tick = Instant::now();
                let mut last_preview = Instant::now() - Duration::from_secs(1);
                let mut last_encoded_at = Instant::now() - Duration::from_secs(1);
                let mut idle_streak: u32 = 0;
                let mut sec_window_start = Instant::now();
                let mut cc_tick = Instant::now();
                let mut sec_frames: u32 = 0;
                let mut sec_bytes: u64 = 0;
                let mut prev_masked = false;
                let mut pending_force_idr = false;
                let mut last_video_pts_us: u64 = max_warm_pts;
                let mut last_encode_err_log = Instant::now() - Duration::from_secs(10);
                let mut last_target_gone_log = Instant::now() - Duration::from_secs(10);
                let mut congestion = CongestionController::new(profile.bitrate_bps);

                let flush_sec_stats = |sec_window_start: &mut Instant,
                                       sec_frames: &mut u32,
                                       sec_bytes: &mut u64| {
                    if sec_window_start.elapsed() >= Duration::from_secs(1) {
                        let secs = sec_window_start.elapsed().as_secs_f64().max(0.2);
                        let fps_val = ((*sec_frames as f64) / secs).round() as u32;
                        let kbps = ((*sec_bytes as f64) * 8.0 / 1000.0 / secs).round() as u32;
                        v_stats.fps.store(fps_val, Ordering::Relaxed);
                        v_stats.bitrate_kbps.store(kbps, Ordering::Relaxed);
                        *sec_window_start = Instant::now();
                        *sec_frames = 0;
                        *sec_bytes = 0;
                    }
                };

                while !v_stop.load(Ordering::Relaxed) {
                    let now = Instant::now();
                    if now < next_tick {
                        std::thread::sleep((next_tick - now).min(Duration::from_millis(8)));
                        continue;
                    }
                    next_tick += frame_interval;
                    if next_tick + frame_interval * 2 < now {
                        next_tick = now + frame_interval;
                    }

                    // 严格保证正式视频帧 PTS 单调递增且大于预热尾帧
                    let raw_pts_us = (start_instant.elapsed().as_micros() as u64).max(1);
                    let pts_us = raw_pts_us.max(last_video_pts_us.saturating_add(1));

                    let masked = v_mask.load(Ordering::Relaxed);
                    let mask_changed = masked != prev_masked;
                    if mask_changed {
                        prev_masked = masked;
                    }
                    // 任何触发 IDR 的事件先锁存在 pending_force_idr 中，仅在真正进入编码提交分支后才清零，
                    // 杜绝因当帧命中 AccessLost/TargetGone 早退 continue 而吞掉关键帧请求或遮罩切换
                    if mask_changed
                        || v_idr.swap(false, Ordering::Relaxed)
                        || v_tv_ref.as_ref().is_some_and(|c| c.take_stream_ready())
                    {
                        pending_force_idr = true;
                    }
                    let force_idr = pending_force_idr;

                    let mut want_preview = !masked
                        && last_preview.elapsed() >= Duration::from_millis(500)
                        && v_app.get_webview_window("main").is_some();

                    // 优先走 D3D11 全 GPU 显存零回读管线（0 PCIe 回读）；跨设备/驱动异常自动关闭并当帧回退 CPU 切片路径
                    let mut used_gpu = false;
                    let mut encode_res = None;

                    #[cfg(windows)]
                    if video_encoder.is_gpu_zero_copy() {
                        if let Some(gpu_out) = capturer.next_gpu_nv12_frame(
                            profile.width,
                            profile.height,
                            masked,
                            want_preview,
                        ) {
                            match gpu_out {
                                Ok((gpu_nv12_tex, content_updated, preview_rgba)) => {
                                    let tex_cloned = gpu_nv12_tex.clone();
                                    if let Some(rgba) = preview_rgba {
                                        last_preview = Instant::now();
                                        want_preview = false;
                                        let _ = preview_tx.try_send(rgba);
                                    }

                                    let should_encode = if content_updated || force_idr {
                                        idle_streak = 0;
                                        true
                                    } else {
                                        idle_streak = idle_streak.saturating_add(1);
                                        idle_streak <= 3
                                            || last_encoded_at.elapsed() >= vfr_heartbeat_interval
                                    };

                                    if should_encode {
                                        if force_idr {
                                            video_encoder.force_keyframe();
                                        }
                                        match video_encoder
                                            .encode_d3d11_texture(&tex_cloned, pts_us)
                                        {
                                            Ok(pkts) => {
                                                used_gpu = true;
                                                pending_force_idr = false;
                                                last_video_pts_us = pts_us;
                                                last_encoded_at = Instant::now();
                                                encode_res = Some(Ok(pkts));
                                            }
                                            Err(err) => {
                                                append_log_line(
                                                    "WARN",
                                                    "codec",
                                                    &format!(
                                                        "D3D11 显存硬编异常，立即无缝切换至内存 NV12 通道: {err}"
                                                    ),
                                                );
                                                video_encoder.disable_gpu_zero_copy();
                                                // used_gpu 保持 false，本帧立即落入下方 CPU 分支补编，0 冻帧
                                            }
                                        }
                                    } else {
                                        // VFR 休眠 tick 仍无阻塞排空异步 MFT 输出管道，彻底根治尾帧 250ms 残影
                                        used_gpu = true;
                                        encode_res = Some(video_encoder.poll_encoded_outputs());
                                    }
                                }
                                Err(CaptureError::AccessLost) => {
                                    if want_preview {
                                        last_preview = Instant::now() - Duration::from_millis(250);
                                    }
                                    flush_sec_stats(
                                        &mut sec_window_start,
                                        &mut sec_frames,
                                        &mut sec_bytes,
                                    );
                                    std::thread::sleep(Duration::from_millis(20));
                                    continue;
                                }
                                Err(CaptureError::TargetGone) => {
                                    if want_preview {
                                        last_preview = Instant::now() - Duration::from_millis(250);
                                    }
                                    if last_target_gone_log.elapsed() >= Duration::from_secs(5) {
                                        last_target_gone_log = Instant::now();
                                        append_log_line(
                                            "WARN",
                                            "capture",
                                            "当前投屏的目标窗口或显示器已关闭，等待恢复或停止会话",
                                        );
                                    }
                                    flush_sec_stats(
                                        &mut sec_window_start,
                                        &mut sec_frames,
                                        &mut sec_bytes,
                                    );
                                    std::thread::sleep(Duration::from_millis(80));
                                    continue;
                                }
                                Err(err) => {
                                    // GPU VideoProcessor 驱动异常（Platform/Unsupported）时立即降级并当帧落入 CPU 路径，严禁 continue 死循环黑屏！
                                    append_log_line(
                                        "WARN",
                                        "capture",
                                        &format!(
                                            "GPU 显存视频处理器返回异常，自动切回 CPU NV12 采集路径: {err}"
                                        ),
                                    );
                                    video_encoder.disable_gpu_zero_copy();
                                }
                            }
                        }
                    }

                    if !used_gpu {
                        let (frame, preview_rgba) = match capturer.next_nv12_frame(
                            profile.width,
                            profile.height,
                            pts_us,
                            masked,
                            want_preview,
                        ) {
                            Ok(pair) => pair,
                            Err(CaptureError::TargetGone) => {
                                if want_preview {
                                    last_preview = Instant::now() - Duration::from_millis(250);
                                }
                                if last_target_gone_log.elapsed() >= Duration::from_secs(5) {
                                    last_target_gone_log = Instant::now();
                                    append_log_line(
                                        "WARN",
                                        "capture",
                                        "当前投屏的目标窗口或显示器已关闭，等待恢复或停止会话",
                                    );
                                }
                                flush_sec_stats(
                                    &mut sec_window_start,
                                    &mut sec_frames,
                                    &mut sec_bytes,
                                );
                                std::thread::sleep(Duration::from_millis(80));
                                continue;
                            }
                            Err(_) => {
                                if want_preview {
                                    last_preview = Instant::now() - Duration::from_millis(250);
                                }
                                flush_sec_stats(
                                    &mut sec_window_start,
                                    &mut sec_frames,
                                    &mut sec_bytes,
                                );
                                std::thread::sleep(Duration::from_millis(25));
                                continue;
                            }
                        };
                        let content_updated = frame.content_updated;
                        let should_encode = if content_updated || force_idr {
                            idle_streak = 0;
                            true
                        } else {
                            idle_streak = idle_streak.saturating_add(1);
                            idle_streak <= 3 || last_encoded_at.elapsed() >= vfr_heartbeat_interval
                        };

                        let pkts = if should_encode {
                            if force_idr {
                                video_encoder.force_keyframe();
                            }
                            pending_force_idr = false;
                            last_video_pts_us = pts_us;
                            last_encoded_at = Instant::now();
                            Some(video_encoder.encode_nv12(frame.nv12, pts_us))
                        } else {
                            Some(video_encoder.poll_encoded_outputs())
                        };

                        if let Some(rgba) = preview_rgba {
                            last_preview = Instant::now();
                            let _ = preview_tx.try_send(rgba);
                        }
                        encode_res = pkts;
                    }

                    match encode_res {
                        Some(Ok(pkts)) => {
                            if cfg_tx.is_some() {
                                if let Some(cfg) = video_encoder.codec_config() {
                                    if let Some(tx) = cfg_tx.take() {
                                        let _ = tx.send(cfg);
                                    }
                                }
                            }
                            for pkt in pkts {
                                sec_frames += 1;
                                sec_bytes += pkt.data.len() as u64;
                                if pkt.kind == EncodedKind::VideoH264 {
                                    if let (Some(ref tx), Some(ref mux)) = (&v_ts_tx, &v_ts_mux) {
                                        if let Ok(mut m) = mux.lock() {
                                            let ts = m.mux_video_h264(
                                                &pkt.data,
                                                pkt.pts_us,
                                                pkt.is_keyframe,
                                            );
                                            let _ = tx.send(Arc::new(ts));
                                        }
                                    }
                                }
                                let _ = v_pkt_tx.send(Arc::new(pkt));
                            }
                        }
                        Some(Err(err))
                            if last_encode_err_log.elapsed() >= Duration::from_secs(5) =>
                        {
                            last_encode_err_log = Instant::now();
                            append_log_line(
                                "WARN",
                                "codec",
                                &format!("视频编码单帧异常（已限频记录）: {err}"),
                            );
                        }
                        _ => {}
                    }

                    // 250ms 高频双环自适应流控：融合 TV + 网页端丢帧反馈；静态 VFR 低流量期禁止盲目涨码率
                    if cc_tick.elapsed() >= Duration::from_millis(250) {
                        cc_tick = Instant::now();
                        let rtt_now = v_tv_ref.as_ref().map(|c| c.rtt_ms()).unwrap_or(0);
                        let stall_ms = v_tv_ref
                            .as_ref()
                            .map(|c| c.take_max_send_stall_ms())
                            .unwrap_or(0);
                        let pkt_lost = v_tv_ref.as_ref().is_some_and(|c| c.take_packet_lost())
                            || web_lagged_fn();
                        let allow_step_up =
                            idle_streak <= 3 && (v_tv_ref.is_none() || rtt_now > 0);
                        match congestion.evaluate_with_options(
                            rtt_now,
                            stall_ms,
                            pkt_lost,
                            allow_step_up,
                            Instant::now(),
                        ) {
                            CongestionAction::StepDown {
                                new_bitrate_bps,
                                force_idr: need_idr,
                            } => {
                                video_encoder.set_bitrate(new_bitrate_bps);
                                if need_idr {
                                    video_encoder.force_keyframe();
                                }
                                append_log_line(
                                    "WARN",
                                    "congestion",
                                    &format!(
                                        "自适应拥塞流控：码率调整至 {:.1} Mbps（RTT={}ms, stall={}ms, lost={}, idr={}）",
                                        new_bitrate_bps as f64 / 1_000_000.0,
                                        rtt_now,
                                        stall_ms,
                                        pkt_lost,
                                        need_idr
                                    ),
                                );
                            }
                            CongestionAction::StepUp { new_bitrate_bps } => {
                                video_encoder.set_bitrate(new_bitrate_bps);
                                append_log_line(
                                    "INFO",
                                    "congestion",
                                    &format!(
                                        "网络恢复平稳，码率快速回升至 {:.1} Mbps",
                                        new_bitrate_bps as f64 / 1_000_000.0
                                    ),
                                );
                            }
                            CongestionAction::Keep => {}
                        }
                    }

                    flush_sec_stats(&mut sec_window_start, &mut sec_frames, &mut sec_bytes);
                }
            })
            .map_err(|e| format!("启动视频推流线程失败: {e}"))?;

        if initial_vcfg.is_none() {
            if let Ok(Ok(vcfg)) = tokio::time::timeout(Duration::from_millis(2500), cfg_rx).await {
                web_server.update_video_config(vcfg).await;
            }
        }

        if let (Some(ref av_url), Some(ref live_url)) = (&dlna_av_transport, &dlna_live_url) {
            if let Err(err) = dlna_client
                .play_media(
                    av_url,
                    live_url,
                    &format!("HeyoSync · {}", source.title),
                    "video/mp2t",
                    8_589_934_592,
                    None,
                )
                .await
            {
                tracing::warn!("DLNA 实时 TS 推送失败（网页极速端仍保持可用）: {err}");
            }
        }

        let dto = LiveSessionDto {
            source_id: source.id,
            source_title: source.title,
            source_kind: source.kind,
            is_hdr,
            encoder_name,
            is_hardware,
            audio_strategy,
            needs_virtual_driver_hint: needs_virtual_hint,
            web_url,
            qr_svg,
            dlna_live_url,
            tv_connected_name,
            tv_version_code,
            encode_width: profile.width,
            encode_height: profile.height,
            encode_fps: profile.fps,
        };

        Ok(Self {
            dto,
            stats,
            web_server,
            tv_client,
            dlna_live_server,
            dlna_av_transport,
            stop_flag,
            privacy_masked,
            force_idr_flag,
            audio_stop_flag,
            audio_thread: Some(audio_thread),
            video_thread: Some(video_thread),
            packet_tx,
            ts_tx,
            ts_muxer,
            start_instant,
            audio_mode,
            source_pid,
            isolate_pid,
            use_lpcm_tv,
            web_audio_viewers_fn,
            app_lang,
            _timer_guard: timer_guard,
        })
    }

    /// 检测直连的 HeyoSync TV 是否已断连（且当前无网页端观众在看）
    pub fn is_tv_disconnected(&self) -> bool {
        self.tv_client.as_ref().is_some_and(|c| c.is_closed())
            && self.web_server.viewer_count() == 0
    }

    /// 检测电视端是否按下遥控器返回键主动发回 `CLIENT_STOP`（且无网页端观众在看）
    pub fn take_tv_remote_stopped(&self) -> bool {
        self.web_server.viewer_count() == 0
            && self
                .tv_client
                .as_ref()
                .is_some_and(|c| c.take_remote_stopped())
    }

    pub async fn set_privacy_masked(&self, masked: bool) {
        self.privacy_masked.store(masked, Ordering::Relaxed);
        self.force_idr_flag.store(true, Ordering::Relaxed);
        if let Some(ref tv) = self.tv_client {
            let _ = tv.set_privacy_mask(masked).await;
        }
    }

    pub async fn set_language(&mut self, lang: &str) {
        self.app_lang = lang.to_string();
        let next_url = append_lang_query(&self.dto.web_url, lang);
        self.dto.web_url = next_url.clone();
        self.dto.qr_svg = render_qr_svg(&next_url);
        if let Some(ref tv) = self.tv_client {
            let _ = tv.set_language(lang).await;
        }
    }

    pub async fn update_audio_preferences(
        &mut self,
        new_mode: AudioRouteMode,
        isolate_app_audio: bool,
    ) -> (String, bool) {
        self.audio_mode = new_mode;
        self.isolate_pid = if isolate_app_audio {
            self.source_pid
        } else {
            None
        };
        self.audio_stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
        self.audio_stop_flag = Arc::new(AtomicBool::new(false));
        self.web_server
            .set_audio_enabled(new_mode != AudioRouteMode::PcOnly)
            .await;
        if let Some(ref tv) = self.tv_client {
            tv.set_tv_audio_enabled(new_mode != AudioRouteMode::PcOnly);
        }

        let (thread, strategy, hint) = spawn_audio_worker(
            new_mode,
            self.isolate_pid,
            self.use_lpcm_tv,
            self.web_audio_viewers_fn.clone(),
            self.start_instant,
            self.stop_flag.clone(),
            self.audio_stop_flag.clone(),
            self.privacy_masked.clone(),
            self.packet_tx.clone(),
            self.ts_tx.clone(),
            self.ts_muxer.clone(),
            self.stats.clone(),
        );
        self.audio_thread = Some(thread);
        self.dto.audio_strategy = strategy.clone();
        self.dto.needs_virtual_driver_hint = hint;
        (strategy, hint)
    }

    pub fn current_audio_mode(&self) -> AudioRouteMode {
        self.audio_mode
    }

    pub async fn rotate_web_token(&mut self) -> LiveSessionDto {
        let new_raw = self.web_server.rotate_token().await;
        let new_url = append_lang_query(&new_raw, &self.app_lang);
        self.dto.web_url = new_url.clone();
        self.dto.qr_svg = render_qr_svg(&new_url);
        self.dto.clone()
    }

    pub fn current_metrics(&self) -> (u32, f32, u32, Option<u32>) {
        let fps = self.stats.fps.load(Ordering::Relaxed);
        let kbps = self.stats.bitrate_kbps.load(Ordering::Relaxed);
        let viewers = self.web_server.viewer_count();
        let tv_rtt = self
            .tv_client
            .as_ref()
            .map(|c| c.rtt_ms())
            .filter(|&v| v > 0);
        (fps, (kbps as f32) / 1000.0, viewers, tv_rtt)
    }

    pub async fn stop(mut self, dlna_client: &DlnaClient) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.audio_stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.video_thread.take() {
            let _ = h.join();
        }
        if let Some(tv) = self.tv_client.take() {
            tv.stop().await;
        }
        self.web_server.stop();
        if let Some(mut srv) = self.dlna_live_server.take() {
            srv.stop();
        }
        if let Some(ref av_url) = self.dlna_av_transport {
            let _ = dlna_client.stop(av_url).await;
        }
    }
}

/// 按 48kHz / 1024 采样精确分数帧长（21_333 + 1/3 us）推进独立 AAC 时间轴，长时零漂移且严格单调递增
#[inline]
fn advance_aac_pts(aac_pts: &mut u64, rem_thirds: &mut u8) {
    *rem_thirds += 1;
    if *rem_thirds >= 3 {
        *rem_thirds = 0;
        *aac_pts = aac_pts.saturating_add(21_334);
    } else {
        *aac_pts = aac_pts.saturating_add(21_333);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_audio_worker(
    audio_mode: AudioRouteMode,
    isolate_pid: Option<u32>,
    use_lpcm_tv: bool,
    web_audio_viewers_fn: Arc<dyn Fn() -> u32 + Send + Sync>,
    start_instant: Instant,
    global_stop: Arc<AtomicBool>,
    local_stop: Arc<AtomicBool>,
    privacy_masked: Arc<AtomicBool>,
    packet_tx: broadcast::Sender<Arc<EncodedPacket>>,
    ts_tx: Option<broadcast::Sender<Arc<Vec<u8>>>>,
    ts_muxer: Option<Arc<StdMutex<LiveTsMuxer>>>,
    stats: Arc<LiveStats>,
) -> (JoinHandle<()>, String, bool) {
    let (init_tx, init_rx) = std::sync::mpsc::channel::<(String, bool)>();

    let handle = std::thread::Builder::new()
        .name("heyosync-audio-cast".to_string())
        .spawn(move || {
            let mut router = ActiveAudioRouter::start(audio_mode, isolate_pid);
            let mut strategy = router.info.strategy_label.clone();
            if use_lpcm_tv && audio_mode != AudioRouteMode::PcOnly {
                strategy.push_str(" · 48kHz 无损 LPCM");
            }
            let needs_hint = router.info.needs_virtual_driver_hint;
            if let Ok(mut g) = stats.audio_strategy.lock() {
                *g = strategy.clone();
            }
            stats.needs_virtual_hint.store(needs_hint, Ordering::Relaxed);
            let _ = init_tx.send((strategy, needs_hint));

            // 高保真 192 kbps AAC 编码器（在纯 LPCM 电视直连且无双轨网页观众时按需懒激活，0 闲置 CPU 开销）
            let initial_need_aac =
                (!use_lpcm_tv && audio_mode != AudioRouteMode::PcOnly) || ts_tx.is_some();
            let mut aac_enc: Option<MfAacEncoder> = if initial_need_aac {
                MfAacEncoder::new_48k_stereo(192_000).ok()
            } else {
                None
            };
            let mut aac_accum: Vec<i16> = Vec::with_capacity(AAC_FRAME_SAMPLES * 4);
            let init_now_pts = start_instant.elapsed().as_micros() as u64;
            // 彻底解耦的两条独立时间轴：TV LPCM (10ms) 与 AAC (21.333ms) 互不污染、数学保证严格单调递增
            let mut lpcm_pts: u64 = init_now_pts;
            let mut aac_pts: u64 = init_now_pts;
            let mut aac_rem_thirds: u8 = 0;
            let mut prev_need_aac = initial_need_aac;
            // 初始允许无声桌面一开播即可立刻给双轨网页观众补静音帧；一旦收到真实音频即受 80ms 静默宽限保护
            let mut last_real_audio_at = Instant::now() - Duration::from_millis(100);

            let poll_chunk_samples = if use_lpcm_tv {
                LPCM_10MS_SAMPLES
            } else {
                AAC_FRAME_SAMPLES
            };
            let sleep_interval = if use_lpcm_tv {
                Duration::from_millis(4)
            } else {
                Duration::from_millis(8)
            };

            let silence_aac_block = vec![0i16; AAC_FRAME_SAMPLES * 2];

            let emit_aac_block =
                |enc_opt: &mut Option<MfAacEncoder>, block: &[i16], pts: u64| {
                    if let Some(ref mut enc) = enc_opt {
                        if let Ok(pkts) = enc.encode_pcm(block, pts) {
                            for pkt in pkts {
                                if let (Some(ref tx), Some(ref mux)) = (&ts_tx, &ts_muxer) {
                                    let adts = wrap_aac_adts(&pkt.data, 48_000, 2);
                                    if let Ok(mut m) = mux.lock() {
                                        let ts = m.mux_audio_adts(&adts, pkt.pts_us);
                                        let _ = tx.send(Arc::new(ts));
                                    }
                                }
                                let _ = packet_tx.send(Arc::new(pkt));
                            }
                        }
                    }
                };

            while !global_stop.load(Ordering::Relaxed) && !local_stop.load(Ordering::Relaxed) {
                let masked = privacy_masked.load(Ordering::Relaxed);
                let now_pts = start_instant.elapsed().as_micros() as u64;
                let need_aac = (!use_lpcm_tv && audio_mode != AudioRouteMode::PcOnly)
                    || ts_tx.is_some()
                    || web_audio_viewers_fn() > 0;

                if need_aac && !prev_need_aac {
                    // 双轨网页观众中途接入激活 AAC 副轨：仅重置独立 AAC 管线，绝不干扰正在播放的 TV LPCM 时间轴！
                    aac_accum.clear();
                    aac_pts = now_pts;
                    aac_rem_thirds = 0;
                    aac_enc = MfAacEncoder::new_48k_stereo(192_000).ok();
                }
                prev_need_aac = need_aac;
                if need_aac && aac_enc.is_none() {
                    aac_enc = MfAacEncoder::new_48k_stereo(192_000).ok();
                }

                let frames = router.poll_sized(now_pts, masked, poll_chunk_samples);
                if frames.is_empty() {
                    // W3C MSE 双轨交集保障（80ms 真实静默宽限期）：
                    // 仅当确认桌面真正进入静默（而非 WASAPI 正常 10~30ms 凑包/微抖动）才补发静音 AAC 零帧，彻底杜绝正常播放期误插静音！
                    if need_aac && last_real_audio_at.elapsed() >= Duration::from_millis(80) {
                        // 首次进入静默前，若 aac_accum 仍有未满 1024 样本的尾部真实音频，补零凑满 1 帧编出并彻底清空，杜绝 1 秒后爆音
                        if !aac_accum.is_empty() {
                            aac_accum.resize(AAC_FRAME_SAMPLES * 2, 0);
                            emit_aac_block(&mut aac_enc, &aac_accum, aac_pts);
                            advance_aac_pts(&mut aac_pts, &mut aac_rem_thirds);
                            aac_accum.clear();
                        }
                        if now_pts >= aac_pts.saturating_add(21_333) {
                            if now_pts > aac_pts.saturating_add(160_000) {
                                aac_pts = now_pts.saturating_sub(21_333);
                                aac_rem_thirds = 0;
                                aac_enc = MfAacEncoder::new_48k_stereo(192_000).ok();
                            }
                            emit_aac_block(&mut aac_enc, &silence_aac_block, aac_pts);
                            advance_aac_pts(&mut aac_pts, &mut aac_rem_thirds);
                        }
                    }
                    std::thread::sleep(sleep_interval);
                    continue;
                }

                last_real_audio_at = Instant::now();

                // TV LPCM 独立时间轴重对齐（仅在长静默断层后对齐，与 AAC/网页完全隔离）
                if use_lpcm_tv
                    && (now_pts > lpcm_pts.saturating_add(90_000)
                        || lpcm_pts > now_pts.saturating_add(180_000))
                {
                    lpcm_pts = now_pts;
                }

                // AAC 独立时间轴重对齐：时间断层时重建干净 MfAacEncoder 清除 Windows AAC MFT 固定 2 帧 (42.6ms) 旧时间戳残包
                if need_aac
                    && (now_pts > aac_pts.saturating_add(120_000)
                        || aac_pts > now_pts.saturating_add(180_000))
                {
                    aac_pts = now_pts;
                    aac_rem_thirds = 0;
                    aac_accum.clear();
                    aac_enc = MfAacEncoder::new_48k_stereo(192_000).ok();
                }

                for f in frames {
                    if use_lpcm_tv {
                        let pts = lpcm_pts;
                        lpcm_pts = lpcm_pts.saturating_add(10_000);
                        let mut pcm_bytes = Vec::with_capacity(f.pcm_i16.len() * 2);
                        for &sample in &f.pcm_i16 {
                            pcm_bytes.extend_from_slice(&sample.to_le_bytes());
                        }
                        let _ = packet_tx.send(Arc::new(EncodedPacket {
                            kind: EncodedKind::AudioPcmS16Le,
                            pts_us: pts,
                            duration_us: 10_000,
                            is_keyframe: true,
                            data: pcm_bytes,
                        }));
                    }

                    if need_aac {
                        aac_accum.extend_from_slice(&f.pcm_i16);
                        while aac_accum.len() >= AAC_FRAME_SAMPLES * 2 {
                            let block: Vec<i16> =
                                aac_accum.drain(..AAC_FRAME_SAMPLES * 2).collect();
                            emit_aac_block(&mut aac_enc, &block, aac_pts);
                            advance_aac_pts(&mut aac_pts, &mut aac_rem_thirds);
                        }
                    }
                }
                std::thread::sleep(sleep_interval);
            }

            router.stop();
        })
        .expect("spawn audio worker thread");

    let (strategy, needs_hint) = init_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| ("音频路由启动中".to_string(), false));
    (handle, strategy, needs_hint)
}

fn encode_rgba_to_bmp_24(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let row_stride = (w * 3 + 3) & !3;
    let img_size = row_stride * h;
    let file_size = 54 + img_size;
    let mut out = vec![0u8; file_size];

    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(-(height as i32)).to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&24u16.to_le_bytes());
    out[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());

    for y in 0..h {
        let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
        let dst_row = &mut out[54 + y * row_stride..54 + (y + 1) * row_stride];
        for x in 0..w {
            dst_row[x * 3] = src_row[x * 4 + 2];
            dst_row[x * 3 + 1] = src_row[x * 4 + 1];
            dst_row[x * 3 + 2] = src_row[x * 4];
        }
    }
    out
}
