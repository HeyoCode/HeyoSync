//! Phase 2/3 实时画面投屏会话总编排：
//! DXGI/WGC 捕获 + HDR校准 + 黑屏遮罩 + Media Foundation H.264/AAC 硬编
//! + 双层防回声热切 + HeyoSync TV 私有超低延迟(50~150ms) + WebSocket-fMP4 网页极速端 + DLNA 实时 TS

use base64::Engine;
use heyosync_capture::{
    open_capture_source, ActiveAudioRouter, CaptureSourceInfo, CaptureSourceKind,
};
use heyosync_codec::{
    negotiate_encode_profile, wrap_aac_adts, EncodedPacket, MfAacEncoder, MfH264Encoder,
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
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
    isolate_pid: Option<u32>,
    app_lang: String,
}

fn append_lang_query(url: &str, lang: &str) -> String {
    let base = url.split('?').next().unwrap_or(url);
    format!("{base}?lang={lang}")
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
        // 1. 先打开捕获源获取真实物理宽高（例如 2560x1440 2K 显示器或实际应用窗口大小）
        let mut capturer =
            open_capture_source(&source).map_err(|e| format!("打开捕获源失败: {e}"))?;
        let (src_w, src_h) = capturer.source_size();

        // 2. 结合目标电视上报的真实硬件 H.264 解码上限，协商 1:1 原生点对点超清分辨率与充沛码率
        let (tv_max_w, tv_max_h, tv_max_blocks) = if let Some(ref client) = tv_client {
            let ack = &client.hello_ack;
            if let (Some(mw), Some(mh)) = (ack.max_width, ack.max_height) {
                (Some(mw), Some(mh), ack.max_blocks_per_sec)
            } else if ack.sdk_int > 0 && ack.sdk_int <= 23 {
                // 未升级至 v0.1.4 的旧版老电视端：保守走 1080p30 防超限，界面同时提醒一键升级解锁 2K/4K
                (Some(1920), Some(1080), Some(244_800))
            } else {
                (Some(1920), Some(1080), Some(489_600))
            }
        } else {
            // 网页极速接收端：允许最高 2560x1440 原生 2K 超清
            (Some(2560), Some(1440), Some(864_000))
        };

        let mut profile =
            negotiate_encode_profile(quality, src_w, src_h, tv_max_w, tv_max_h, tv_max_blocks);

        // 3. 初始化硬件 H.264 High Profile 编码器；若老电脑无独显退回内置软编不支持 >1080p，自动无缝降级 1080p 重试
        let mut video_encoder = match MfH264Encoder::new(profile) {
            Ok(enc) => enc,
            Err(_) if profile.width > 1920 || profile.height > 1080 => {
                profile = negotiate_encode_profile(
                    quality,
                    src_w,
                    src_h,
                    Some(1920),
                    Some(1080),
                    Some(489_600),
                );
                MfH264Encoder::new(profile).map_err(|e| format!("初始化视频编码器失败: {e}"))?
            }
            Err(e) => return Err(format!("初始化视频编码器失败: {e}")),
        };

        append_log_line(
            "INFO",
            "codec",
            &format!(
                "实时投屏启动: 源={}x{} -> 输出={}x{}@{}fps ({:.1} Mbps, 编码器={})",
                src_w,
                src_h,
                profile.width,
                profile.height,
                profile.fps,
                profile.bitrate_bps as f64 / 1_000_000.0,
                video_encoder.encoder_name()
            ),
        );

        let encoder_name = video_encoder.encoder_name().to_string();
        let is_hardware = video_encoder.is_hardware();
        let is_hdr = source.is_hdr || capturer.is_hdr();

        // 在发送 STREAM_START 前预热编码 1~4 帧，提取出真实的 SPS/PPS 与首帧 IDR（根治 STREAM_START 空 SPS/PPS 鸡生蛋竞态）
        let mut initial_idr: Option<Arc<EncodedPacket>> = None;
        for step in 0..4u64 {
            if video_encoder.codec_config().is_some() && initial_idr.is_some() {
                break;
            }
            if let Ok((warm_frame, _)) =
                capturer.next_nv12_frame(profile.width, profile.height, step * 16_666, false, false)
            {
                if let Ok(pkts) = video_encoder.encode_nv12(&warm_frame.nv12, step * 16_666) {
                    for p in pkts {
                        if p.is_keyframe && initial_idr.is_none() {
                            initial_idr = Some(Arc::new(p));
                        }
                    }
                }
            }
        }
        let initial_vcfg = video_encoder.codec_config();

        let (packet_tx, _) = broadcast::channel::<Arc<EncodedPacket>>(128);
        let force_idr_flag = Arc::new(AtomicBool::new(true));
        let idr_cb_flag = force_idr_flag.clone();

        // 若已握手 HeyoSync TV 原生接收端，携带真实 SPS/PPS + 首帧 IDR 建立 TCP 19841 超低延迟直连通道
        let (tv_connected_name, tv_version_code) = if let Some(ref client) = tv_client {
            client
                .start_live_stream(
                    profile.width,
                    profile.height,
                    profile.fps,
                    initial_vcfg.as_ref(),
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

        // 智能预分配空闲端口（优先 19870..19889，遇占用毫秒级自动避让）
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

        // 若选择了 DLNA 实时 MPEG-TS 兜底通道，自动避让占用端口拉起 TS HTTP 流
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
        let start_instant = Instant::now();

        let isolate_pid = if isolate_app_audio && source.kind == CaptureSourceKind::Window {
            source.pid
        } else {
            None
        };

        let stats = Arc::new(LiveStats {
            fps: AtomicU32::new(0),
            bitrate_kbps: AtomicU32::new(0),
            audio_strategy: StdMutex::new("初始化音频中…".to_string()),
            needs_virtual_hint: AtomicBool::new(false),
        });

        let audio_stop_flag = Arc::new(AtomicBool::new(false));
        let (audio_thread, audio_strategy, needs_virtual_hint) = spawn_audio_worker(
            audio_mode,
            isolate_pid,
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

        let video_thread = std::thread::Builder::new()
            .name("heyosync-video-cast".to_string())
            .spawn(move || {
                let frame_interval = Duration::from_micros(1_000_000 / profile.fps.max(1) as u64);
                let mut next_tick = Instant::now();
                let mut last_preview = Instant::now() - Duration::from_secs(1);
                let mut sec_window_start = Instant::now();
                let mut sec_frames: u32 = 0;
                let mut sec_bytes: u64 = 0;
                let mut prev_masked = false;
                let mut congestion = CongestionController::new(profile.bitrate_bps);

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

                    let pts_us = start_instant.elapsed().as_micros() as u64;
                    let masked = v_mask.load(Ordering::Relaxed);
                    if masked != prev_masked {
                        video_encoder.force_keyframe();
                        prev_masked = masked;
                    }
                    if v_idr.swap(false, Ordering::Relaxed)
                        || v_tv_ref.as_ref().is_some_and(|c| c.take_stream_ready())
                    {
                        video_encoder.force_keyframe();
                    }

                    let want_preview = !masked
                        && last_preview.elapsed() >= Duration::from_millis(500)
                        && v_app.get_webview_window("main").is_some();

                    let frame_res = capturer.next_nv12_frame(
                        profile.width,
                        profile.height,
                        pts_us,
                        masked,
                        want_preview,
                    );

                    let Ok((frame, preview_rgba)) = frame_res else {
                        std::thread::sleep(Duration::from_millis(30));
                        continue;
                    };

                    if let Some(rgba) = preview_rgba {
                        last_preview = Instant::now();
                        let bmp = encode_rgba_to_bmp_24(&rgba, 320, 180);
                        let b64 = base64::engine::general_purpose::STANDARD.encode(bmp);
                        let _ = v_app.emit(
                            "heyosync://live-preview",
                            format!("data:image/bmp;base64,{b64}"),
                        );
                    }

                    if let Ok(pkts) = video_encoder.encode_nv12(&frame.nv12, pts_us) {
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
                            if let (Some(ref tx), Some(ref mux)) = (&v_ts_tx, &v_ts_mux) {
                                if let Ok(mut m) = mux.lock() {
                                    let ts =
                                        m.mux_video_h264(&pkt.data, pkt.pts_us, pkt.is_keyframe);
                                    let _ = tx.send(Arc::new(ts));
                                }
                            }
                            let _ = v_pkt_tx.send(Arc::new(pkt));
                        }
                    }

                    if sec_window_start.elapsed() >= Duration::from_secs(1) {
                        let secs = sec_window_start.elapsed().as_secs_f64().max(0.2);
                        let fps_val = ((sec_frames as f64) / secs).round() as u32;
                        let kbps = ((sec_bytes as f64) * 8.0 / 1000.0 / secs).round() as u32;
                        v_stats.fps.store(fps_val, Ordering::Relaxed);
                        v_stats.bitrate_kbps.store(kbps, Ordering::Relaxed);

                        // 弱网自适应流控：仅基于真实网络 RTT (>300ms) 或 TCP 19841 媒体通道真实发送阻塞/广播落后，彻底与本机采集帧率解耦！
                        let rtt_now = v_tv_ref.as_ref().map(|c| c.rtt_ms()).unwrap_or(0);
                        let net_congested = v_tv_ref
                            .as_ref()
                            .is_some_and(|c| c.take_send_congested());
                        match congestion.on_sample(rtt_now, net_congested, Instant::now()) {
                            CongestionAction::StepDown {
                                new_bitrate_bps,
                                force_idr,
                            } => {
                                video_encoder.set_bitrate(new_bitrate_bps);
                                if force_idr {
                                    video_encoder.force_keyframe();
                                }
                                append_log_line(
                                    "WARN",
                                    "congestion",
                                    &format!(
                                        "弱网拥塞流控触发：码率下调至 {:.1} Mbps（RTT={}ms, fps={}）",
                                        new_bitrate_bps as f64 / 1_000_000.0,
                                        rtt_now,
                                        fps_val
                                    ),
                                );
                            }
                            CongestionAction::StepUp { new_bitrate_bps } => {
                                video_encoder.set_bitrate(new_bitrate_bps);
                                append_log_line(
                                    "INFO",
                                    "congestion",
                                    &format!(
                                        "网络平稳 10s，码率平滑回升至 {:.1} Mbps",
                                        new_bitrate_bps as f64 / 1_000_000.0
                                    ),
                                );
                            }
                            CongestionAction::Keep => {}
                        }

                        sec_window_start = Instant::now();
                        sec_frames = 0;
                        sec_bytes = 0;
                    }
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
            isolate_pid,
            app_lang,
        })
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

    pub async fn switch_audio_mode(&mut self, new_mode: AudioRouteMode) -> (String, bool) {
        self.audio_stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
        self.audio_stop_flag = Arc::new(AtomicBool::new(false));
        self.web_server
            .set_audio_enabled(new_mode != AudioRouteMode::PcOnly)
            .await;

        let (thread, strategy, hint) = spawn_audio_worker(
            new_mode,
            self.isolate_pid,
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

#[allow(clippy::too_many_arguments)]
fn spawn_audio_worker(
    audio_mode: AudioRouteMode,
    isolate_pid: Option<u32>,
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
            let strategy = router.info.strategy_label.clone();
            let needs_hint = router.info.needs_virtual_driver_hint;
            if let Ok(mut g) = stats.audio_strategy.lock() {
                *g = strategy.clone();
            }
            stats.needs_virtual_hint.store(needs_hint, Ordering::Relaxed);
            let _ = init_tx.send((strategy, needs_hint));

            let mut aac_enc = MfAacEncoder::new_48k_stereo(160_000).ok();
            let pts_counter = AtomicU64::new(start_instant.elapsed().as_micros() as u64);

            while !global_stop.load(Ordering::Relaxed) && !local_stop.load(Ordering::Relaxed) {
                let masked = privacy_masked.load(Ordering::Relaxed);
                let now_pts = start_instant.elapsed().as_micros() as u64;
                let frames = router.poll(now_pts, masked);
                if frames.is_empty() {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                if let Some(ref mut enc) = aac_enc {
                    for f in frames {
                        let pts = pts_counter.fetch_add(21_333, Ordering::Relaxed);
                        if let Ok(pkts) = enc.encode_pcm(&f.pcm_i16, pts) {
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
                }
                std::thread::sleep(Duration::from_millis(8));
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
