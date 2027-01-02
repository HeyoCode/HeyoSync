mod diagnostics;
mod firewall;
mod live_cast;
mod resume;
mod tray;
mod updater;

use diagnostics::DiagnosticReport;
use firewall::FirewallStatus;
use heyosync_adb::{AdbIdentity, AdbTarget, DeployResult};
use heyosync_capture::CaptureSourceInfo;
use heyosync_core::{
    append_log_line, classify_cast_failure, pick_available_tcp_port, prepare_service_ports,
    AppStateSnapshot, AudioRouteMode, CastMode, PortPrepareReport, QualityPreset,
    TroubleshootHint, TvDevice, DLNA_MEDIA_PORT_RANGE,
};
use heyosync_discovery::{
    execute_lan_scan, list_lan_interfaces, pick_lan_ip_for_target, probe_manual_ip,
    validate_manual_tv_ip, DeviceRegistry, LocalInterface, UdpBeaconCache,
};
use heyosync_dlna::{
    decide_playback_plan, detect_ffmpeg_capabilities, probe_keyframe_ms_before, probe_media_file,
    DlnaClient, FfmpegCapabilities, HostedMediaHandle, MediaHttpServer, MediaProbeInfo,
    MediaTranscodeMode, PlaybackPlan, PlaybackTier, ProbedAudioTrack, StreamProtocol, TvMediaCaps,
};
use heyosync_stream::{
    PendingPinSession, RemotePinPoll, TvClientError, TvConnectOutcome, TvStreamClient,
};
use live_cast::{ActiveLiveSession, LiveSessionDto, StartLiveCastReq};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tokio::sync::Mutex;

const EMBEDDED_TV_VERSION_CODE: u32 = 10;

/// 本地影片直推后端（透明支持免装 DLNA 与 HeyoSync TV Media3 增强端）
enum MediaTransport {
    Dlna {
        av_transport_url: String,
        rendering_control_url: Option<String>,
    },
    HeyoSyncTv {
        client: Arc<TvStreamClient>,
    },
}

struct ActiveMediaSession {
    video_path: String,
    subtitle_path: Option<String>,
    handle: HostedMediaHandle,
    transport: MediaTransport,
    server: MediaHttpServer,
    requested_mode: MediaTranscodeMode,
    mode: MediaTranscodeMode,
    plan: PlaybackPlan,
    play_url: String,
    encoder_label: String,
    probe: MediaProbeInfo,
    audio_index: usize,
    base_offset_sec: u64,
    stream_rev: u32,
    resume_sec: Option<u64>,
    last_known_pos_sec: u64,
    seek_hold_until: Option<Instant>,
    seek_hold_target_sec: u64,
    last_resume_save_ts: Instant,
    last_bytes_sent: u64,
    last_speed_ts: Instant,
    last_speed_mbs: f32,
    target_ip: Ipv4Addr,
    pushed_at: Instant,
    firewall_allowed_at_push: bool,
    last_logged_player_err: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaSubtitleOption {
    /// 对应电视端 ExoPlayer 文本轨序号（0 起）；-1 表示关闭字幕
    pub index: i32,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TvTrackInfo {
    pub index: i32,
    pub label: String,
    pub selected: bool,
}

impl ActiveMediaSession {
    fn build_subtitle_options(&self) -> Vec<MediaSubtitleOption> {
        let mut list = Vec::new();
        let mut idx = 0i32;
        match self.plan.protocol {
            StreamProtocol::HttpRange => {
                // 反编译 Media3 1.4.1 MergingMediaSource 实证：主源内嵌字幕排 0..N-1，外挂字幕排末尾 N
                for st in &self.probe.subtitle_tracks {
                    list.push(MediaSubtitleOption {
                        index: idx,
                        label: st.label.clone(),
                    });
                    idx += 1;
                }
                if self.handle.subtitle_url.is_some() {
                    list.push(MediaSubtitleOption {
                        index: idx,
                        label: "外挂字幕".to_string(),
                    });
                }
            }
            StreamProtocol::VodHls => {
                // 与 master.m3u8 声明顺序 100% 一致：外挂字幕在前，MKV 内嵌文本字幕在后
                if self.handle.subtitle_url.is_some() {
                    list.push(MediaSubtitleOption {
                        index: idx,
                        label: "外挂字幕".to_string(),
                    });
                    idx += 1;
                }
                for st in &self.probe.subtitle_tracks {
                    if !st.is_text {
                        continue;
                    }
                    list.push(MediaSubtitleOption {
                        index: idx,
                        label: st.label.clone(),
                    });
                    idx += 1;
                }
            }
            StreamProtocol::LegacyTs => {
                // Tier 1 DirectStream 支持带 ?offset= 精准平移的 UTF-8 WebVTT 外挂字幕
                if self.plan.tier == PlaybackTier::DirectStream
                    && self.handle.subtitle_token.is_some()
                {
                    list.push(MediaSubtitleOption {
                        index: 0,
                        label: "外挂字幕".to_string(),
                    });
                }
            }
        }
        list
    }

    fn build_dto(&self) -> MediaSessionDto {
        let caps = detect_ffmpeg_capabilities();
        let mut parts = Vec::new();
        if let Some(ref vc) = self.probe.video_codec {
            parts.push(vc.to_uppercase());
        }
        if let Some((w, h)) = self.probe.effective_display_dims() {
            parts.push(format!("{w}×{h}"));
        }
        if self.probe.is_10bit_or_hdr {
            parts.push("10-bit/HDR".to_string());
        }
        if let Some(mbps) = self.probe.bitrate_mbps {
            if mbps > 0.5 {
                parts.push(format!("{mbps:.1} Mbps"));
            }
        }
        let subtitle_tracks = self.build_subtitle_options();
        let mime = match self.plan.protocol {
            StreamProtocol::HttpRange => self.handle.mime.to_string(),
            StreamProtocol::VodHls => "application/vnd.apple.mpegurl".to_string(),
            StreamProtocol::LegacyTs => "video/mp2t".to_string(),
        };
        MediaSessionDto {
            title: self.handle.title.clone(),
            video_path: self.video_path.clone(),
            subtitle_path: self.subtitle_path.clone(),
            video_url: self.play_url.clone(),
            subtitle_detected: !subtitle_tracks.is_empty(),
            size_bytes: self.handle.size_bytes,
            mime,
            via_tv_app: matches!(self.transport, MediaTransport::HeyoSyncTv { .. }),
            tv_version_code: match &self.transport {
                MediaTransport::HeyoSyncTv { client } => Some(client.hello_ack.version_code),
                MediaTransport::Dlna { .. } => None,
            },
            requested_mode: self.requested_mode,
            transcode_mode: self.mode,
            effective_tier: self.plan.tier,
            stream_protocol: self.plan.protocol,
            decision_reason: self.plan.reason.clone(),
            encoder_label: self
                .server
                .active_encoder_label()
                .unwrap_or_else(|| self.encoder_label.clone()),
            ffmpeg_available: caps.available,
            duration_sec: self.probe.duration_sec,
            video_summary: parts.join(" · "),
            recommend_compat: self.probe.recommend_compat,
            recommend_mode: self.probe.recommend_mode,
            recommend_reason: self.probe.recommend_reason.clone(),
            audio_tracks: self.probe.audio_tracks.clone(),
            selected_audio_index: self.audio_index,
            subtitle_tracks,
            resume_sec: self.resume_sec,
            firewall_allowed: self.firewall_allowed_at_push,
            server_port: self.server.port(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaSessionDto {
    pub title: String,
    pub video_path: String,
    pub subtitle_path: Option<String>,
    pub video_url: String,
    pub subtitle_detected: bool,
    pub size_bytes: u64,
    pub mime: String,
    pub via_tv_app: bool,
    pub tv_version_code: Option<u32>,
    pub requested_mode: MediaTranscodeMode,
    pub transcode_mode: MediaTranscodeMode,
    pub effective_tier: PlaybackTier,
    pub stream_protocol: StreamProtocol,
    pub decision_reason: String,
    pub encoder_label: String,
    pub ffmpeg_available: bool,
    pub duration_sec: u64,
    pub video_summary: String,
    pub recommend_compat: bool,
    pub recommend_mode: Option<MediaTranscodeMode>,
    pub recommend_reason: Option<String>,
    pub audio_tracks: Vec<ProbedAudioTrack>,
    pub selected_audio_index: usize,
    pub subtitle_tracks: Vec<MediaSubtitleOption>,
    pub resume_sec: Option<u64>,
    pub firewall_allowed: bool,
    pub server_port: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPositionDto {
    pub rel_time_sec: u64,
    pub duration_sec: u64,
    pub transport_state: String,
    pub volume: Option<u8>,
    pub buffered_pct: u8,
    pub player_error: Option<String>,
    #[serde(default)]
    pub player_error_code: Option<String>,
    #[serde(default)]
    pub encoder_label: Option<String>,
    #[serde(default)]
    pub request_count: u64,
    #[serde(default)]
    pub firewall_allowed: bool,
    pub speed_mbs: f32,
    pub total_sent_bytes: u64,
    pub active_streams: usize,
    pub transcode_mode: MediaTranscodeMode,
    pub selected_audio_index: usize,
    #[serde(default)]
    pub tv_sub_tracks: Vec<TvTrackInfo>,
    #[serde(default)]
    pub tv_audio_tracks: Vec<TvTrackInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaControlReq {
    pub action: String,
    pub value: Option<u64>,
    pub text_value: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedApkInfo {
    pub available: bool,
    pub path: String,
    pub size_bytes: u64,
    pub version_name: String,
    pub version_code: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdbDeployReq {
    pub mode: String, // "5555" | "tls"
    pub ip: String,
    pub port: u16,
    pub pair_port: Option<u16>,
    pub pair_code: Option<String>,
}

struct PendingPinGuard {
    session: Option<PendingPinSession>,
    watcher_abort: Option<tokio::task::AbortHandle>,
}

impl PendingPinGuard {
    fn take_session(mut self) -> Option<PendingPinSession> {
        if let Some(h) = self.watcher_abort.take() {
            h.abort();
        }
        self.session.take()
    }
}

impl Drop for PendingPinGuard {
    fn drop(&mut self) {
        if let Some(h) = self.watcher_abort.take() {
            h.abort();
        }
    }
}

type ApprovedTvSlot = Arc<Mutex<Option<(Ipv4Addr, Arc<TvStreamClient>)>>>;

struct BackendState {
    registry: Mutex<DeviceRegistry>,
    scan_gate: Mutex<()>,
    beacon_cache: Arc<UdpBeaconCache>,
    snapshot: Mutex<AppStateSnapshot>,
    preferred_lan_ip: Mutex<Option<Ipv4Addr>>,
    dlna_client: DlnaClient,
    active_media: Mutex<Option<ActiveMediaSession>>,
    active_live: Mutex<Option<ActiveLiveSession>>,
    pending_pin: Arc<Mutex<Option<PendingPinGuard>>>,
    pending_approved: ApprovedTvSlot,
    last_failure: Mutex<Option<TroubleshootHint>>,
    app_lang: Mutex<String>,
    last_update_check: Mutex<Option<updater::UpdateCheckResult>>,
    client_id: String,
    client_name: String,
    pubkey_fp: String,
}

impl BackendState {
    fn new() -> Self {
        let recovered = heyosync_capture::recover_if_dirty();
        if recovered {
            tracing::info!("启动自检已自动还原上次异常退出遗留的系统音频状态");
        }

        let registry = DeviceRegistry::new_default_storage();
        let devices = registry.list();
        let selected_device_id = devices.first().map(|d| d.id.clone());
        let target_ip = devices.first().map(|d| d.ip);
        let host_lan_ip = pick_lan_ip_for_target(target_ip, None).map(|ip| ip.to_string());

        // 客户端持久指纹（与 ADB RSA 密钥同源，用于 HeyoSync TV 首次 4 位 PIN 信任白名单）
        let pubkey_fp = AdbIdentity::load_or_create_default()
            .map(|id| id.pubkey_fingerprint_hex)
            .unwrap_or_else(|_| uuid::Uuid::new_v4().simple().to_string());
        let client_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".to_string());
        let client_id = format!("pc-{}", &pubkey_fp[..pubkey_fp.len().min(16)]);

        // 防火墙检查移至 setup 后台异步探测后回填，消除冷启动首屏同步阻塞且避免首屏误闪红条
        let snapshot = AppStateSnapshot {
            host_lan_ip,
            firewall_allowed: true,
            devices,
            selected_device_id,
            ..AppStateSnapshot::default()
        };

        Self {
            registry: Mutex::new(registry),
            scan_gate: Mutex::new(()),
            beacon_cache: UdpBeaconCache::new(),
            snapshot: Mutex::new(snapshot),
            preferred_lan_ip: Mutex::new(None),
            dlna_client: DlnaClient::new(),
            active_media: Mutex::new(None),
            active_live: Mutex::new(None),
            pending_pin: Arc::new(Mutex::new(None)),
            pending_approved: Arc::new(Mutex::new(None)),
            last_failure: Mutex::new(None),
            app_lang: Mutex::new(
                updater::get_saved_language().unwrap_or_else(|| "zh-CN".to_string()),
            ),
            last_update_check: Mutex::new(None),
            client_id,
            client_name,
            pubkey_fp,
        }
    }

    async fn record_failure(&self, category: &str, raw_err: &str) {
        append_log_line("ERROR", category, raw_err);
        let hint = classify_cast_failure(raw_err);
        *self.last_failure.lock().await = Some(hint);
    }

    async fn clear_failure(&self) {
        *self.last_failure.lock().await = None;
    }

    async fn emit_snapshot(&self, app: &AppHandle) {
        let snap = self.snapshot.lock().await.clone();
        let _ = app.emit("heyosync://state-patch", snap);
    }

    /// 串行防重入且不持 registry 锁执行全量局域网扫描（不阻塞投屏、播控与手动探活）
    async fn run_lan_scan_unlocked(&self) -> Vec<TvDevice> {
        let _scan_guard = self.scan_gate.lock().await;
        let started = Instant::now();
        let targets = { self.registry.lock().await.snapshot_scan_targets() };
        let pref = *self.preferred_lan_ip.lock().await;
        let outcome = execute_lan_scan(targets, pref, Some(self.beacon_cache.clone())).await;
        let devices = { self.registry.lock().await.apply_scan_outcome(outcome) };
        let online_cnt = devices.iter().filter(|d| d.online).count();
        append_log_line(
            "INFO",
            "discovery",
            &format!(
                "局域网扫描完成: 在线 {online_cnt} 台 / 列表共 {} 台 (耗时 {} ms)",
                devices.len(),
                started.elapsed().as_millis()
            ),
        );
        devices
    }

    async fn stop_all_sessions(&self) {
        let old_media_opt = { self.active_media.lock().await.take() };
        if let Some(old_media) = old_media_opt {
            // 释放 active_media 锁后在阻塞线程池保序 .await 写断点（<2ms），防止停播清断点与 15s 轮询乱序覆写
            if old_media.last_known_pos_sec > 0 {
                let vp = old_media.video_path.clone();
                let sz = old_media.handle.size_bytes;
                let pos = old_media.last_known_pos_sec;
                let dur = old_media.probe.duration_sec;
                let _ = tokio::task::spawn_blocking(move || {
                    resume::save_resume_position(&vp, sz, pos, dur);
                })
                .await;
            }
            match old_media.transport {
                MediaTransport::Dlna { av_transport_url, .. } => {
                    let _ = self.dlna_client.stop(&av_transport_url).await;
                }
                MediaTransport::HeyoSyncTv { client } => {
                    client.stop().await;
                }
            }
            old_media.server.revoke(&old_media.handle).await;
        }
        let old_live_opt = { self.active_live.lock().await.take() };
        if let Some(old_live) = old_live_opt {
            old_live.stop(&self.dlna_client).await;
        }
        let mut snap = self.snapshot.lock().await;
        snap.cast_mode = CastMode::Idle;
        snap.privacy_masked = false;
        snap.latency_ms = None;
        snap.fps = None;
        snap.bitrate_mbps = None;
        snap.active_source_title = None;
        snap.encoder_name = None;
        snap.audio_route_detail = None;
        snap.web_receiver_url = None;
        snap.web_viewers = 0;
    }

    /// 保存待验证会话并绑定唯一后台轮询协程（替换或取消时自动中止旧协程防并发竞争）
    async fn install_pending_pin(
        &self,
        app: AppHandle,
        target_ip: Ipv4Addr,
        session: PendingPinSession,
    ) {
        let pending_pin = self.pending_pin.clone();
        let pending_approved = self.pending_approved.clone();
        let join = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(160)).await;
                let mut guard = pending_pin.lock().await;
                let Some(entry) = guard.as_mut() else {
                    break;
                };
                let Some(sess) = entry.session.as_mut() else {
                    break;
                };
                if sess.tv_ip != target_ip {
                    break;
                }
                if sess.is_expired() {
                    entry.watcher_abort = None;
                    *guard = None;
                    let _ = app.emit(
                        "heyosync://pin-approved",
                        serde_json::json!({ "approved": false, "message": "电视配对码已过期，请重新点击投屏" }),
                    );
                    break;
                }
                match sess.poll_remote_approval().await {
                    RemotePinPoll::Waiting => {}
                    RemotePinPoll::Approved(ack) => {
                        if let Some(mut owned) = guard.take() {
                            owned.watcher_abort = None;
                            if let Some(owned_sess) = owned.session.take() {
                                let client = Arc::new(owned_sess.into_client(&ack));
                                *pending_approved.lock().await = Some((target_ip, client));
                                let _ = app.emit(
                                    "heyosync://pin-approved",
                                    serde_json::json!({ "approved": true }),
                                );
                            }
                        }
                        break;
                    }
                    RemotePinPoll::Denied => {
                        entry.watcher_abort = None;
                        *guard = None;
                        let _ = app.emit(
                            "heyosync://pin-approved",
                            serde_json::json!({ "approved": false, "message": "电视端已拒绝本次配对请求" }),
                        );
                        break;
                    }
                }
            }
        });
        *self.pending_pin.lock().await = Some(PendingPinGuard {
            session: Some(session),
            watcher_abort: Some(join.abort_handle()),
        });
    }

    /// 尝试连接 HeyoSync TV；若需 4 位 PIN 验证则保持 TCP 19840 长连接不断开，确保电视屏幕稳定显示配对码
    async fn connect_or_wake_tv(
        &self,
        app: &AppHandle,
        dev: &TvDevice,
        pin: Option<&str>,
    ) -> Result<Arc<TvStreamClient>, String> {
        // 0. 若用户刚刚在电视遥控器直接点了「允许并永久信任」，直接取出已认证连接零耗时续投
        {
            let mut approved_guard = self.pending_approved.lock().await;
            if let Some((ip, _)) = approved_guard.as_ref() {
                if *ip == dev.ip {
                    if let Some((_, client)) = approved_guard.take() {
                        return Ok(client);
                    }
                }
            }
        }

        // 1. 若用户提交了 4 位 PIN，优先复用已建立的待验证 TCP 长连接提交（绝不重连换码）
        if let Some(code) = pin {
            let trimmed = code.trim();
            if trimmed != "__REMOTE_APPROVED__" && !trimmed.is_empty() {
                let existing = {
                    let mut guard = self.pending_pin.lock().await;
                    if guard.as_ref().is_some_and(|g| {
                        g.session
                            .as_ref()
                            .is_some_and(|s| s.tv_ip == dev.ip && !s.is_expired())
                    }) {
                        guard.take().and_then(PendingPinGuard::take_session)
                    } else {
                        *guard = None;
                        None
                    }
                };
                if let Some(pending) = existing {
                    match pending.submit_pin(trimmed).await {
                        Ok(client) => return Ok(Arc::new(client)),
                        Err((Some(kept), TvClientError::PinWrong(msg))) => {
                            self.install_pending_pin(app.clone(), dev.ip, kept).await;
                            return Err(format!("PIN_WRONG:{msg}"));
                        }
                        Err((_, TvClientError::AuthDenied)) => {
                            return Err("电视端拒绝了本次连接请求".to_string());
                        }
                        Err((_, e)) => return Err(e.to_string()),
                    }
                }
            }
        } else {
            // 新发起连接前，关闭可能残留的旧未完成配对连接及轮询协程
            *self.pending_pin.lock().await = None;
        }

        let lang = self.app_lang.lock().await.clone();
        let try_begin = || {
            let lang_ref = lang.clone();
            async move {
                TvStreamClient::begin_connect(
                    dev.ip,
                    &self.client_id,
                    &self.client_name,
                    &self.pubkey_fp,
                    &lang_ref,
                )
                .await
            }
        };

        let handle_outcome = async |outcome: Result<TvConnectOutcome, TvClientError>| -> Option<Result<Arc<TvStreamClient>, String>> {
            match outcome {
                Ok(TvConnectOutcome::Connected(c)) => Some(Ok(Arc::new(c))),
                Ok(TvConnectOutcome::PinPending(pending)) => {
                    if let Some(code) = pin
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "__REMOTE_APPROVED__")
                    {
                        match pending.submit_pin(code).await {
                            Ok(client) => Some(Ok(Arc::new(client))),
                            Err((Some(kept), TvClientError::PinWrong(msg))) => {
                                self.install_pending_pin(app.clone(), dev.ip, kept).await;
                                Some(Err(format!("PIN_WRONG:{msg}")))
                            }
                            Err((_, TvClientError::AuthDenied)) => {
                                Some(Err("电视端拒绝了本次连接请求".to_string()))
                            }
                            Err((_, e)) => Some(Err(e.to_string())),
                        }
                    } else {
                        // 关键：保留活跃 TCP 19840 连接不释放，让电视屏幕稳稳展示 4 位配对码！
                        self.install_pending_pin(app.clone(), dev.ip, pending).await;
                        Some(Err("PIN_REQUIRED".to_string()))
                    }
                }
                Err(TvClientError::AuthDenied) => {
                    Some(Err("电视端拒绝了本次连接请求".to_string()))
                }
                Err(_) => None,
            }
        };

        if let Some(res) = handle_outcome(try_begin().await).await {
            return res;
        }

        // 尝试通过 ADB 静默远程拉起已装 TV 端（自动唤醒闭环）
        let adb_target = if let Some(p) = dev.adb_legacy_port {
            Some(AdbTarget::Legacy { ip: dev.ip, port: p })
        } else {
            dev.adb_tls_conn.map(|p| AdbTarget::WirelessTls {
                ip: dev.ip,
                connect_port: p,
                pair_port: None,
                pair_code: None,
            })
        };

        if let Some(target) = adb_target {
            tracing::info!("尝试通过 ADB 自动拉起 {} 上的 HeyoSync TV...", dev.name);
            if heyosync_adb::launch_tv_app(target).await.is_ok() {
                for _ in 0..7 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if let Some(res) = handle_outcome(try_begin().await).await {
                        return res;
                    }
                }
            }
        }

        Err(format!(
            "无法连接到「{}」上的 HeyoSync TV（请先在电视打开 HeyoSync TV，或点右上角闪电图标远程装端）",
            dev.name
        ))
    }
}

/// 定位内嵌或工程构建产出的 HeyoSync TV Release APK
fn locate_embedded_apk(app: &AppHandle) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(res_dir) = app.path().resource_dir() {
        candidates.push(res_dir.join("resources").join("heyosync-tv.apk"));
        candidates.push(res_dir.join("heyosync-tv.apk"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("resources").join("heyosync-tv.apk"));
            candidates.push(dir.join("heyosync-tv.apk"));
        }
    }
    // 开发期工作区兜底路径
    candidates.push(PathBuf::from("apps/desktop/src-tauri/resources/heyosync-tv.apk"));
    candidates.push(PathBuf::from(
        "apps/tv-android/app/build/outputs/apk/release/app-release.apk",
    ));
    candidates.into_iter().find(|p| p.exists())
}

#[tauri::command]
async fn get_embedded_apk_info(app: AppHandle) -> Result<EmbeddedApkInfo, String> {
    if let Some(p) = locate_embedded_apk(&app) {
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        Ok(EmbeddedApkInfo {
            available: true,
            path: p.to_string_lossy().into_owned(),
            size_bytes: size,
            version_name: updater::EMBEDDED_TV_VERSION.to_string(),
            version_code: EMBEDDED_TV_VERSION_CODE,
        })
    } else {
        Ok(EmbeddedApkInfo {
            available: false,
            path: String::new(),
            size_bytes: 0,
            version_name: updater::EMBEDDED_TV_VERSION.to_string(),
            version_code: EMBEDDED_TV_VERSION_CODE,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdbProbeResult {
    pub ip: String,
    pub port: u16,
    pub reachable: bool,
    pub latency_ms: Option<u32>,
    /// "refused" | "timeout" | "unreachable" | "other"
    pub error_kind: Option<String>,
}

/// 纯 TCP 握手无侵入探测电视 ADB 端口（不发送任何 ADB 协议字节，绝不误触发电视授权弹窗）
/// 注：Windows Winsock 收到远端 RST 后会进行约 ~2.0s 的内部重试才上抛 ConnectionRefused，
/// 因此默认使用 3000ms 超时窗口（留足 ~1s 安全余量）以精准区分「端口未开放 (refused)」与「设备离线/IP 错误 (timeout)」；
/// 已开启端口在局域网内通常 2~20ms 即刻返回。
async fn probe_tcp_adb_port(ip: Ipv4Addr, port: u16) -> AdbProbeResult {
    probe_tcp_adb_port_with_timeout(ip, port, Duration::from_millis(3000)).await
}

async fn probe_tcp_adb_port_with_timeout(
    ip: Ipv4Addr,
    port: u16,
    timeout: Duration,
) -> AdbProbeResult {
    let addr = std::net::SocketAddr::from((ip, port));
    let started = Instant::now();
    match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => {
            drop(stream);
            AdbProbeResult {
                ip: ip.to_string(),
                port,
                reachable: true,
                latency_ms: Some(started.elapsed().as_millis().min(u32::MAX as u128) as u32),
                error_kind: None,
            }
        }
        Ok(Err(err)) => {
            let kind = match err.kind() {
                std::io::ErrorKind::ConnectionRefused => "refused",
                std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::NetworkUnreachable => {
                    "unreachable"
                }
                std::io::ErrorKind::TimedOut => "timeout",
                _ => "other",
            };
            AdbProbeResult {
                ip: ip.to_string(),
                port,
                reachable: false,
                latency_ms: None,
                error_kind: Some(kind.to_string()),
            }
        }
        Err(_) => AdbProbeResult {
            ip: ip.to_string(),
            port,
            reachable: false,
            latency_ms: None,
            error_kind: Some("timeout".to_string()),
        },
    }
}

fn parse_adb_probe_args(ip: &str, port: Option<u16>) -> Result<(Ipv4Addr, u16), String> {
    let parsed_ip: Ipv4Addr = ip
        .trim()
        .parse()
        .map_err(|_| "请输入有效的电视 IPv4 地址".to_string())?;
    let target_port = port.unwrap_or(5555);
    if target_port == 0 {
        return Err("请输入 1~65535 范围内的有效端口号".to_string());
    }
    Ok((parsed_ip, target_port))
}

#[tauri::command]
async fn probe_adb_port(
    app: AppHandle,
    state: State<'_, BackendState>,
    ip: String,
    port: Option<u16>,
) -> Result<AdbProbeResult, String> {
    let (parsed_ip, target_port) = parse_adb_probe_args(&ip, port)?;

    let result = probe_tcp_adb_port(parsed_ip, target_port).await;
    if target_port == 5555 {
        let desired = if result.reachable {
            Some(Some(target_port))
        } else if result.error_kind.as_deref() == Some("refused") {
            // 收到明确的 TCP RST 拒绝：同步清除 registry 与 snapshot 中陈旧的 5555 开放标记
            Some(None)
        } else {
            None
        };

        if let Some(next_port) = desired {
            let reg_changed = state
                .registry
                .lock()
                .await
                .set_adb_legacy_port(parsed_ip, next_port);
            let mut snap_changed = false;
            {
                let mut snap = state.snapshot.lock().await;
                for dev in &mut snap.devices {
                    if dev.ip == parsed_ip {
                        if dev.adb_legacy_port != next_port {
                            dev.adb_legacy_port = next_port;
                            snap_changed = true;
                        }
                        if next_port.is_some() && !dev.online {
                            dev.online = true;
                            snap_changed = true;
                        }
                    }
                }
            }
            if reg_changed || snap_changed {
                state.emit_snapshot(&app).await;
            }
        }
    }
    Ok(result)
}

#[tauri::command]
async fn adb_deploy_tv(
    app: AppHandle,
    state: State<'_, BackendState>,
    req: AdbDeployReq,
) -> Result<DeployResult, String> {
    let apk_path = locate_embedded_apk(&app)
        .ok_or_else(|| "未找到内嵌的 heyosync-tv.apk，请先运行 scripts/build-embed-apk.ps1".to_string())?;
    let ip: Ipv4Addr = req
        .ip
        .trim()
        .parse()
        .map_err(|_| "请输入有效的电视 IPv4 地址".to_string())?;
    if req.port == 0 {
        return Err("请输入 1~65535 范围内的有效连接端口".to_string());
    }

    let is_tls = req.mode == "tls";
    let target = if is_tls {
        if req.pair_port == Some(0) {
            return Err("请输入 1~65535 范围内的有效无线配对端口".to_string());
        }
        let has_pair_port = req.pair_port.is_some();
        let has_pair_code = req
            .pair_code
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_pair_port != has_pair_code {
            return Err(
                "使用无线配对时，请同时填写配对端口与 6 位配对码；若已配对过请将两者同时留空"
                    .to_string(),
            );
        }
        AdbTarget::WirelessTls {
            ip,
            connect_port: req.port,
            pair_port: req.pair_port,
            pair_code: req.pair_code,
        }
    } else {
        AdbTarget::Legacy { ip, port: req.port }
    };

    let app_for_cb = app.clone();
    let result = heyosync_adb::deploy_tv_apk(target, &apk_path, EMBEDDED_TV_VERSION_CODE, move |p| {
        let _ = app_for_cb.emit("heyosync://adb-progress", p);
    })
    .await;
    let result = match result {
        Ok(r) => {
            state.clear_failure().await;
            r
        }
        Err(e) => {
            let msg = e.to_string();
            state.record_failure("adb", &msg).await;
            return Err(msg);
        }
    };

    // 部署并拉起后：先持久化已授权标记，再无锁刷新全量局域网信息；若电视 App 尚在冷启动则保留刚激活的就绪态
    {
        let mut reg = state.registry.lock().await;
        reg.mark_adb_authorized(
            ip,
            (!is_tls).then_some(req.port),
            is_tls.then_some(req.port),
        );
    }
    let scanned = state.run_lan_scan_unlocked().await;
    let devices = {
        let already_app_online = scanned.iter().any(|d| d.ip == ip && d.app_online);
        if already_app_online {
            scanned
        } else {
            let mut reg = state.registry.lock().await;
            reg.mark_adb_authorized(
                ip,
                (!is_tls).then_some(req.port),
                is_tls.then_some(req.port),
            );
            reg.list()
        }
    };
    let pref = *state.preferred_lan_ip.lock().await;
    {
        let mut snap = state.snapshot.lock().await;
        let should_select = snap.selected_device_id.is_none()
            || snap.selected_device_id.as_ref().is_some_and(|id| {
                !devices.iter().any(|d| &d.id == id && d.online)
            });
        if should_select {
            if let Some(found) = devices.iter().find(|d| d.ip == ip) {
                snap.selected_device_id = Some(found.id.clone());
                snap.host_lan_ip = pick_lan_ip_for_target(Some(ip), pref).map(|i| i.to_string());
            }
        }
        snap.devices = devices;
    }
    state.emit_snapshot(&app).await;
    Ok(result)
}

#[tauri::command]
async fn get_state_snapshot(state: State<'_, BackendState>) -> Result<AppStateSnapshot, String> {
    Ok(state.snapshot.lock().await.clone())
}

#[tauri::command]
async fn list_lan_nics() -> Result<Vec<LocalInterface>, String> {
    Ok(list_lan_interfaces())
}

#[tauri::command]
async fn list_capture_sources() -> Result<Vec<CaptureSourceInfo>, String> {
    tokio::task::spawn_blocking(heyosync_capture::list_capture_sources)
        .await
        .map_err(|e| format!("枚举桌面源失败: {e}"))
}

#[tauri::command]
async fn set_preferred_lan_ip(
    app: AppHandle,
    state: State<'_, BackendState>,
    ip: Option<String>,
) -> Result<Option<String>, String> {
    let parsed = match ip {
        Some(s) if !s.trim().is_empty() => Some(
            s.trim()
                .parse::<Ipv4Addr>()
                .map_err(|_| "无效的 IPv4 地址".to_string())?,
        ),
        _ => None,
    };
    *state.preferred_lan_ip.lock().await = parsed;
    let selected_ip = {
        let snap = state.snapshot.lock().await;
        snap.selected_device_id
            .as_ref()
            .and_then(|id| snap.devices.iter().find(|d| &d.id == id))
            .map(|d| d.ip)
    };
    let chosen = pick_lan_ip_for_target(selected_ip, parsed).map(|i| i.to_string());
    {
        let mut snap = state.snapshot.lock().await;
        snap.host_lan_ip = chosen.clone();
    }
    state.emit_snapshot(&app).await;
    Ok(chosen)
}

#[tauri::command]
async fn scan_devices(
    app: AppHandle,
    state: State<'_, BackendState>,
) -> Result<Vec<TvDevice>, String> {
    let devices = state.run_lan_scan_unlocked().await;
    let pref = *state.preferred_lan_ip.lock().await;
    {
        let mut snap = state.snapshot.lock().await;
        snap.devices = devices.clone();
        let current_selected = snap
            .selected_device_id
            .as_ref()
            .and_then(|id| devices.iter().find(|d| &d.id == id));
        let has_any_online = devices.iter().any(|d| d.online);
        // 待机时若未选中、已失效，或当前仅选中了离线缓存但扫描到了在线电视，则自动优选在线电视
        let should_reselect = match current_selected {
            None => true,
            Some(cur) => !cur.online && has_any_online && snap.cast_mode == CastMode::Idle,
        };
        if should_reselect {
            snap.selected_device_id = devices
                .iter()
                .find(|d| d.online)
                .or_else(|| devices.first())
                .map(|d| d.id.clone());
        }
        let target_ip = snap
            .selected_device_id
            .as_ref()
            .and_then(|id| devices.iter().find(|d| &d.id == id))
            .map(|d| d.ip);
        snap.host_lan_ip = pick_lan_ip_for_target(target_ip, pref).map(|ip| ip.to_string());
    }
    state.emit_snapshot(&app).await;
    Ok(devices)
}

#[tauri::command]
async fn add_manual_ip(
    app: AppHandle,
    state: State<'_, BackendState>,
    ip: String,
) -> Result<TvDevice, String> {
    let parsed = validate_manual_tv_ip(&ip)?;
    let cached_loc = { state.registry.lock().await.cached_dlna_location(parsed) };
    let outcome = probe_manual_ip(parsed, cached_loc).await;
    let (added, devices) = {
        let mut reg = state.registry.lock().await;
        let dev = reg.apply_manual_probe(outcome);
        (dev, reg.list())
    };
    let pref = *state.preferred_lan_ip.lock().await;
    {
        let mut snap = state.snapshot.lock().await;
        snap.devices = devices;
        snap.selected_device_id = Some(added.id.clone());
        snap.host_lan_ip = pick_lan_ip_for_target(Some(added.ip), pref).map(|i| i.to_string());
    }
    state.emit_snapshot(&app).await;
    Ok(added)
}

#[tauri::command]
async fn remove_device(
    app: AppHandle,
    state: State<'_, BackendState>,
    device_id: String,
) -> Result<Vec<TvDevice>, String> {
    {
        let snap = state.snapshot.lock().await;
        if snap.cast_mode != CastMode::Idle
            && snap.selected_device_id.as_deref() == Some(device_id.as_str())
        {
            return Err("该电视正在投屏中，请先停止投屏后再移除".to_string());
        }
    }
    let (removed, devices) = {
        let mut reg = state.registry.lock().await;
        let ok = reg.remove_device(&device_id);
        (ok, reg.list())
    };
    if !removed {
        return Err("未找到指定的电视设备".to_string());
    }
    let pref = *state.preferred_lan_ip.lock().await;
    {
        let mut snap = state.snapshot.lock().await;
        snap.devices = devices.clone();
        if snap.selected_device_id.as_deref() == Some(device_id.as_str()) {
            snap.selected_device_id = devices
                .iter()
                .find(|d| d.online)
                .or_else(|| devices.first())
                .map(|d| d.id.clone());
        }
        let target_ip = snap
            .selected_device_id
            .as_ref()
            .and_then(|id| devices.iter().find(|d| &d.id == id))
            .map(|d| d.ip);
        snap.host_lan_ip = pick_lan_ip_for_target(target_ip, pref).map(|i| i.to_string());
    }
    state.emit_snapshot(&app).await;
    Ok(devices)
}

#[tauri::command]
async fn select_device(
    app: AppHandle,
    state: State<'_, BackendState>,
    device_id: String,
) -> Result<(), String> {
    let pref = *state.preferred_lan_ip.lock().await;
    {
        let mut snap = state.snapshot.lock().await;
        if let Some(dev) = snap.devices.iter().find(|d| d.id == device_id).cloned() {
            snap.selected_device_id = Some(dev.id);
            snap.host_lan_ip = pick_lan_ip_for_target(Some(dev.ip), pref).map(|i| i.to_string());
        } else {
            return Err("未找到指定的电视设备".to_string());
        }
    }
    state.emit_snapshot(&app).await;
    Ok(())
}

#[tauri::command]
async fn set_preferences(
    app: AppHandle,
    state: State<'_, BackendState>,
    audio_mode: Option<AudioRouteMode>,
    isolate_app_audio: Option<bool>,
    quality: Option<QualityPreset>,
) -> Result<(), String> {
    let mut new_audio_strategy = None;
    let cur_iso = {
        let snap = state.snapshot.lock().await;
        isolate_app_audio.unwrap_or(snap.isolate_app_audio)
    };
    if audio_mode.is_some() || isolate_app_audio.is_some() {
        let mut live_guard = state.active_live.lock().await;
        if let Some(live) = live_guard.as_mut() {
            let target_mode = audio_mode.unwrap_or_else(|| live.current_audio_mode());
            let (strategy, _hint) = live.update_audio_preferences(target_mode, cur_iso).await;
            new_audio_strategy = Some(strategy);
        }
    }

    {
        let mut snap = state.snapshot.lock().await;
        if let Some(a) = audio_mode {
            snap.audio_mode = a;
        }
        if let Some(iso) = isolate_app_audio {
            snap.isolate_app_audio = iso;
        }
        if let Some(q) = quality {
            snap.quality = q;
        }
        if let Some(strat) = new_audio_strategy {
            snap.audio_route_detail = Some(strat);
        }
    }
    state.emit_snapshot(&app).await;
    Ok(())
}

#[tauri::command]
async fn start_live_cast(
    app: AppHandle,
    state: State<'_, BackendState>,
    req: StartLiveCastReq,
) -> Result<LiveSessionDto, String> {
    let sources = tokio::task::spawn_blocking(heyosync_capture::list_capture_sources)
        .await
        .map_err(|e| format!("读取捕获源失败: {e}"))?;

    let source = sources
        .iter()
        .find(|s| s.id == req.source_id)
        .cloned()
        .or_else(|| {
            if req.source_id == "primary" {
                sources.into_iter().next()
            } else {
                None
            }
        })
        .ok_or_else(|| "所选显示器或窗口已不存在，请刷新窗口列表".to_string())?;

    state.stop_all_sessions().await;

    let (quality, audio_mode, isolate_app_audio, selected_id) = {
        let snap = state.snapshot.lock().await;
        (
            snap.quality,
            snap.audio_mode,
            snap.isolate_app_audio,
            req.device_id
                .clone()
                .or_else(|| snap.selected_device_id.clone()),
        )
    };

    let target_dev = if let Some(ref id) = selected_id {
        state.registry.lock().await.get_by_id(id).cloned()
    } else {
        None
    };

    let pref = *state.preferred_lan_ip.lock().await;
    let lan_ip = pick_lan_ip_for_target(target_dev.as_ref().map(|d| d.ip), pref)
        .ok_or_else(|| "未检测到可用的物理局域网网卡 IP".to_string())?;

    // 根据传输模式建立私有低延迟 TV 连接（含自动拉起 + 4 位 PIN）或 DLNA 实时 TS
    let tv_client = if req.transport == "heyosync-tv" {
        let dev = target_dev
            .as_ref()
            .ok_or_else(|| "请先在顶部胶囊选择一台已安装 HeyoSync TV 的电视".to_string())?;
        Some(state.connect_or_wake_tv(&app, dev, req.pin.as_deref()).await?)
    } else {
        None
    };

    let dlna_target = if req.transport == "dlna-ts" {
        let dev = target_dev
            .ok_or_else(|| "请先在顶部胶囊选择一台局域网电视".to_string())?;
        let av_url = dev.dlna_av_transport.ok_or_else(|| {
            format!(
                "「{}」未提供 DLNA 播放接口，建议改用「网页极速」通道",
                dev.name
            )
        })?;
        Some((av_url, req.pseudo_content_length.unwrap_or(true)))
    } else {
        None
    };

    let cur_lang = state.app_lang.lock().await.clone();
    let live = match ActiveLiveSession::start(
        app.clone(),
        source,
        lan_ip,
        quality,
        audio_mode,
        isolate_app_audio,
        tv_client,
        dlna_target,
        state.dlna_client.clone(),
        cur_lang,
    )
    .await
    {
        Ok(s) => {
            state.clear_failure().await;
            s
        }
        Err(e) => {
            state.record_failure("live-cast", &e).await;
            return Err(e);
        }
    };

    let dto = live.dto.clone();
    let mode = if req.transport == "web" {
        CastMode::WebReceiver
    } else {
        CastMode::ScreenLive
    };

    *state.active_live.lock().await = Some(live);

    {
        let mut snap = state.snapshot.lock().await;
        snap.host_lan_ip = Some(lan_ip.to_string());
        snap.cast_mode = mode;
        snap.privacy_masked = false;
        snap.active_source_title = Some(dto.source_title.clone());
        snap.encoder_name = Some(dto.encoder_name.clone());
        snap.audio_route_detail = Some(dto.audio_strategy.clone());
        snap.web_receiver_url = Some(dto.web_url.clone());
        snap.web_viewers = 0;
    }
    state.emit_snapshot(&app).await;
    Ok(dto)
}

#[tauri::command]
async fn get_active_live(
    state: State<'_, BackendState>,
) -> Result<Option<LiveSessionDto>, String> {
    let guard = state.active_live.lock().await;
    Ok(guard.as_ref().map(|s| s.dto.clone()))
}

#[tauri::command]
async fn toggle_privacy_mask(
    app: AppHandle,
    state: State<'_, BackendState>,
    masked: bool,
) -> Result<bool, String> {
    {
        let guard = state.active_live.lock().await;
        if let Some(live) = guard.as_ref() {
            live.set_privacy_masked(masked).await;
        } else {
            return Err("当前没有进行中的实时投屏会话".to_string());
        }
    }
    {
        let mut snap = state.snapshot.lock().await;
        snap.privacy_masked = masked;
    }
    state.emit_snapshot(&app).await;
    Ok(masked)
}

#[tauri::command]
async fn rotate_web_token(
    app: AppHandle,
    state: State<'_, BackendState>,
) -> Result<LiveSessionDto, String> {
    // 遵循统一锁序 (active_live -> snapshot) 原子更新 web_receiver_url，彻底消除并发切语言/刷短码导致的 URL 分叉
    let dto = {
        let mut guard = state.active_live.lock().await;
        let live = guard
            .as_mut()
            .ok_or_else(|| "当前没有活跃的网页极速端会话".to_string())?;
        let next_dto = live.rotate_web_token().await;
        let mut snap = state.snapshot.lock().await;
        snap.web_receiver_url = Some(next_dto.web_url.clone());
        next_dto
    };
    state.emit_snapshot(&app).await;
    Ok(dto)
}

/// 统一钳制兼容转码 Seek / 切音轨起播秒数（至少距片尾留出 3 秒余量防 FFmpeg 立即 EOF 报 503）
fn clamp_transcode_seek_sec(target_sec: u64, duration_sec: u64) -> u64 {
    if duration_sec == 0 {
        return target_sec;
    }
    let max_seek = if duration_sec > 3 {
        duration_sec - 3
    } else {
        duration_sec.saturating_sub(1)
    };
    target_sec.min(max_seek)
}

#[tauri::command]
async fn get_ffmpeg_capabilities() -> Result<FfmpegCapabilities, String> {
    tokio::task::spawn_blocking(detect_ffmpeg_capabilities)
        .await
        .map_err(|e| format!("检测转码能力中断: {e}"))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn push_local_media(
    app: AppHandle,
    state: State<'_, BackendState>,
    device_id: String,
    video_path: String,
    subtitle_path: Option<String>,
    pin: Option<String>,
    transcode_mode: Option<MediaTranscodeMode>,
    start_sec: Option<u64>,
    audio_index: Option<usize>,
) -> Result<MediaSessionDto, String> {
    let dev = {
        let reg = state.registry.lock().await;
        reg.get_by_id(&device_id).cloned()
    }
    .ok_or_else(|| "请先选择一台局域网电视".to_string())?;

    let requested_mode = transcode_mode.unwrap_or(MediaTranscodeMode::Auto);

    // 1. 前置校验本地文件与物理网卡，避免在无效路径/无网卡/PIN 弹窗时误杀当前正在播放的旧会话
    let file_meta = tokio::fs::metadata(&video_path)
        .await
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| "所选本地视频文件不存在或无法读取".to_string())?;
    let file_size = file_meta.len();

    let pref = *state.preferred_lan_ip.lock().await;
    let lan_ip = pick_lan_ip_for_target(Some(dev.ip), pref)
        .ok_or_else(|| "未检测到可用的物理局域网网卡 IP".to_string())?;

    // 2. 高性能并发起播流水线：
    //    将「本机 FFmpeg 能力读取」、「当前目录防火墙规则实时核验」、「ffprobe 影片元数据探测」与「TV 连接/复用握手」并行执行
    let caps_fut = tokio::task::spawn_blocking(detect_ffmpeg_capabilities);
    let fw_fut = tokio::task::spawn_blocking(firewall::check_firewall_status);
    let vp_for_probe = video_path.clone();
    let probe_fut = async move { probe_media_file(Path::new(&vp_for_probe), file_size).await };

    let mut reused_tv_conn = false;
    let mut connected_tv: Option<Arc<TvStreamClient>> = None;
    let (caps_res, fw_res, probe) = if dev.app_online || dev.has_tv_app {
        let existing_same_tv = {
            let guard = state.active_media.lock().await;
            guard.as_ref().and_then(|m| match &m.transport {
                MediaTransport::HeyoSyncTv { client }
                    if client.tv_ip() == dev.ip && !client.is_closed() =>
                {
                    Some(client.clone())
                }
                _ => None,
            })
        };
        if let Some(reused) = existing_same_tv {
            reused_tv_conn = true;
            connected_tv = Some(reused);
            tokio::join!(caps_fut, fw_fut, probe_fut)
        } else {
            // 若当前正在实时画面投屏（可能连着同一台电视），先优雅停掉实时投屏释放音频与旧连接，杜绝建新连踢旧连误报断连
            let has_live = { state.active_live.lock().await.is_some() };
            if has_live {
                state.stop_all_sessions().await;
                state.emit_snapshot(&app).await;
            }
            let (tv_res, c_res, f_res, prb) = tokio::join!(
                state.connect_or_wake_tv(&app, &dev, pin.as_deref()),
                caps_fut,
                fw_fut,
                probe_fut
            );
            match tv_res {
                Ok(client) => connected_tv = Some(client),
                Err(e) if e == "PIN_REQUIRED" || e.starts_with("PIN_WRONG:") => return Err(e),
                Err(_) if dev.dlna_av_transport.is_some() => {}
                Err(e) => return Err(e),
            }
            (c_res, f_res, prb)
        }
    } else {
        tokio::join!(caps_fut, fw_fut, probe_fut)
    };

    let caps = caps_res.unwrap_or_default();
    if !matches!(
        requested_mode,
        MediaTranscodeMode::Auto | MediaTranscodeMode::Direct
    ) && !caps.available
    {
        return Err("本机未检测到 ffmpeg，无法开启兼容转码（请安装 ffmpeg 或使用原画直推）".to_string());
    }

    let fw_allowed = match fw_res {
        Ok(fw) => {
            let mut snap = state.snapshot.lock().await;
            snap.firewall_allowed = fw.allowed;
            fw.allowed
        }
        Err(_) => state.snapshot.lock().await.firewall_allowed,
    };

    // 3. 若非同设备原地复用，此时正式停掉旧会话；同设备复用则保留旧影片继续播直至新服全部就绪后无缝切换！
    if !reused_tv_conn {
        state.stop_all_sessions().await;
    }

    let (media_port, avoided) = pick_available_tcp_port(lan_ip, DLNA_MEDIA_PORT_RANGE);
    if avoided {
        append_log_line(
            "WARN",
            "ports",
            &format!("DLNA 本地媒体首选端口被占用，已自动避让至端口 {media_port}"),
        );
    }
    let server = match MediaHttpServer::start(lan_ip, media_port).await {
        Ok(s) => s,
        Err(e) => {
            if !reused_tv_conn {
                if let Some(c) = connected_tv.take() {
                    c.stop().await;
                }
                state.emit_snapshot(&app).await;
            }
            let msg = format!("启动局域网媒体服务失败: {e}");
            state.record_failure("dlna-server", &msg).await;
            return Err(msg);
        }
    };

    let handle = match server
        .register_video(
            Path::new(&video_path),
            subtitle_path.as_deref().map(Path::new),
        )
        .await
    {
        Ok(h) => h,
        Err(e) => {
            if !reused_tv_conn {
                if let Some(c) = connected_tv.take() {
                    c.stop().await;
                }
                state.emit_snapshot(&app).await;
            }
            return Err(format!("读取本地视频文件失败: {e}"));
        }
    };

    server
        .set_video_probe_meta(&handle.video_token, &probe)
        .await;
    let base_offset = start_sec.unwrap_or(0);
    let chosen_audio = audio_index.unwrap_or(0);
    let stream_rev = 1u32;

    // 4. 基于电视真实点播硬件画像（优先消费 TV v0.1.9+ 未阉割的 vod_* 4K 能力）+ 影片 FFprobe 元数据 + 本机 GPU 能力执行智能 4 级决策
    let tv_caps = connected_tv.as_ref().map(|c| {
        let ack = &c.hello_ack;
        TvMediaCaps {
            supports_hls: ack.supports_hls,
            supports_hevc: ack.supports_hevc,
            hevc_main10: ack.vod_hevc_main10.unwrap_or(ack.hevc_main10),
            supports_hdr10: ack.supports_hdr10,
            supports_dolby_vision: ack.supports_dolby_vision,
            max_avc_width: ack.vod_max_width.or(ack.max_width).unwrap_or(1920),
            max_avc_height: ack.vod_max_height.or(ack.max_height).unwrap_or(1080),
            max_hevc_width: ack.vod_hevc_max_width.or(ack.hevc_max_width).unwrap_or(0),
            max_hevc_height: ack.vod_hevc_max_height.or(ack.hevc_max_height).unwrap_or(0),
            total_ram_mb: ack.total_ram_mb,
            audio_codecs: ack.audio_ext.clone(),
        }
    });
    let plan = decide_playback_plan(&probe, tv_caps.as_ref(), requested_mode, chosen_audio, &caps);
    let effective_mode = plan.effective_mode;
    let encoder_label = plan.label.clone();

    // 5. 按决策协议组装推送地址与标准化 UTF-8 WebVTT 字幕（VodHls 创建即触发后台首片预热，与电视初始化并行！）
    let (target_url, target_mime, target_size) = match plan.protocol {
        StreamProtocol::HttpRange => (handle.video_url.clone(), handle.mime, handle.size_bytes),
        StreamProtocol::VodHls => {
            match server
                .create_hls_session(&handle.video_token, plan.clone(), chosen_audio, base_offset)
                .await
            {
                Ok((master_url, hls_sess)) => {
                    hls_sess.spawn_warmup();
                    (master_url, "application/vnd.apple.mpegurl", 0)
                }
                Err(err) => {
                    if !reused_tv_conn {
                        if let Some(c) = connected_tv.take() {
                            c.stop().await;
                        }
                        state.emit_snapshot(&app).await;
                    }
                    server.revoke(&handle).await;
                    return Err(err);
                }
            }
        }
        StreamProtocol::LegacyTs => (
            server.transcode_url(
                &handle.video_token,
                effective_mode,
                base_offset,
                chosen_audio,
                stream_rev,
            ),
            "video/mp2t",
            0,
        ),
    };

    // HeyoSync TV 原画直推挂载标准化 UTF-8 WebVTT；DirectStream 挂载按真实前向关键帧毫秒平移的 WebVTT；VodHls 由 master.m3u8 声明全量字幕
    let tv_sub_url_owned: Option<String> = if plan.protocol == StreamProtocol::HttpRange {
        handle
            .subtitle_vtt_url
            .clone()
            .or_else(|| handle.subtitle_url.clone())
    } else if plan.protocol == StreamProtocol::LegacyTs && plan.tier == PlaybackTier::DirectStream {
        if let Some(st) = handle.subtitle_token.as_deref() {
            let kf_ms = if base_offset > 0 {
                probe_keyframe_ms_before(Path::new(&video_path), base_offset)
                    .await
                    .unwrap_or_else(|| base_offset.saturating_mul(1000))
            } else {
                0
            };
            Some(server.subtitle_vtt_url_with_offset_ms(st, kf_ms))
        } else {
            None
        }
    } else {
        None
    };
    let tv_sub_url = tv_sub_url_owned.as_deref();
    let dlna_sub_pair = if plan.protocol == StreamProtocol::HttpRange {
        match (&handle.subtitle_url, &handle.subtitle_ext) {
            (Some(u), Some(ext)) => Some((u.as_str(), ext.as_str())),
            _ => None,
        }
    } else {
        None
    };

    // 6. 推送给 HeyoSync TV 增强端或回退免装 DLNA
    let transport = if let Some(client) = connected_tv.take() {
        let start_ms = if plan.protocol == StreamProtocol::LegacyTs {
            0
        } else {
            base_offset.saturating_mul(1000)
        };
        if let Err(err) = client
            .push_direct_media_at(&target_url, tv_sub_url, &handle.title, start_ms)
            .await
        {
            if !reused_tv_conn {
                client.stop().await;
                state.emit_snapshot(&app).await;
            }
            server.revoke(&handle).await;
            return Err(format!("推送至 HeyoSync TV 失败: {err}"));
        }
        // 旧版 TV v0.1.7 (version_code < 9) 忽略 MEDIA_PUSH.start_ms：HttpRange 非 0 续播时延迟补发 seek 兼容
        if client.hello_ack.version_code < 9
            && plan.protocol == StreamProtocol::HttpRange
            && base_offset > 0
        {
            let legacy_client = client.clone();
            let seek_sec = base_offset;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(900)).await;
                let _ = legacy_client
                    .send_media_cmd("seek", Some(seek_sec.to_string()))
                    .await;
            });
        }
        MediaTransport::HeyoSyncTv { client }
    } else {
        let Some(av_url) = dev.dlna_av_transport.clone() else {
            server.revoke(&handle).await;
            state.emit_snapshot(&app).await;
            return Err(format!(
                "「{}」未发现 DLNA 或 HeyoSync TV 服务，请重新扫描或使用 ADB 远程装端",
                dev.name
            ));
        };
        if let Err(err) = state
            .dlna_client
            .play_media(
                &av_url,
                &target_url,
                &handle.title,
                target_mime,
                target_size,
                dlna_sub_pair,
            )
            .await
        {
            server.revoke(&handle).await;
            state.emit_snapshot(&app).await;
            return Err(format!("推送至电视失败: {err}"));
        }
        // 免装 DLNA 模式从兼容转码切回原画且带续播点时，延迟 1s 补发 Seek 对齐原位置
        if plan.protocol == StreamProtocol::HttpRange && base_offset > 0 {
            let dlna = state.dlna_client.clone();
            let av_for_seek = av_url.clone();
            let seek_sec = base_offset;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                let _ = dlna.seek_seconds(&av_for_seek, seek_sec).await;
            });
        }
        MediaTransport::Dlna {
            av_transport_url: av_url,
            rendering_control_url: dev.dlna_rendering_ctrl,
        }
    };

    // 若为同设备长连接无缝复用：新片已在电视端切流成功，此时再优雅落盘旧断点并释放旧本地媒体服（不关复用连接！）
    let prev_reused_media = if reused_tv_conn {
        state.active_media.lock().await.take()
    } else {
        None
    };
    if let Some(old_media) = prev_reused_media {
        if old_media.last_known_pos_sec > 0 {
            let vp = old_media.video_path.clone();
            let sz = old_media.handle.size_bytes;
            let pos = old_media.last_known_pos_sec;
            let dur = old_media.probe.duration_sec;
            let _ = tokio::task::spawn_blocking(move || {
                resume::save_resume_position(&vp, sz, pos, dur);
            })
            .await;
        }
        old_media.server.revoke(&old_media.handle).await;
    }

    let resume_sec = if base_offset == 0 {
        let vp = video_path.clone();
        let sz = handle.size_bytes;
        tokio::task::spawn_blocking(move || resume::load_resume_position(&vp, sz))
            .await
            .unwrap_or(None)
    } else {
        None
    };

    let session = ActiveMediaSession {
        video_path,
        subtitle_path,
        handle,
        transport,
        server,
        requested_mode,
        mode: effective_mode,
        plan,
        play_url: target_url,
        encoder_label,
        probe,
        audio_index: chosen_audio,
        base_offset_sec: base_offset,
        stream_rev,
        resume_sec,
        last_known_pos_sec: base_offset,
        seek_hold_until: if base_offset > 0 {
            Some(Instant::now() + Duration::from_millis(1600))
        } else {
            None
        },
        seek_hold_target_sec: base_offset,
        last_resume_save_ts: Instant::now(),
        last_bytes_sent: 0,
        last_speed_ts: Instant::now(),
        last_speed_mbs: 0.0,
        target_ip: dev.ip,
        pushed_at: Instant::now(),
        firewall_allowed_at_push: fw_allowed,
        last_logged_player_err: None,
    };
    let dto = session.build_dto();
    *state.active_media.lock().await = Some(session);

    {
        let mut snap = state.snapshot.lock().await;
        snap.cast_mode = CastMode::MediaDirect;
    }
    state.emit_snapshot(&app).await;
    Ok(dto)
}

#[tauri::command]
async fn get_active_media(
    state: State<'_, BackendState>,
) -> Result<Option<MediaSessionDto>, String> {
    let guard = state.active_media.lock().await;
    Ok(guard.as_ref().map(ActiveMediaSession::build_dto))
}

#[tauri::command]
async fn control_media(
    app: AppHandle,
    state: State<'_, BackendState>,
    req: MediaControlReq,
) -> Result<(), String> {
    if req.action == "stop" {
        return stop_session(app, state).await;
    }
    let mut guard = state.active_media.lock().await;
    let session = guard
        .as_mut()
        .ok_or_else(|| "当前没有正在播放的直推影片".to_string())?;

    // A. 点播 fMP4 HLS 模式：seek / speed / sub_track 均由电视 ExoPlayer 原生秒跳，仅切音轨需重建单音轨 HLS 会话并无感续播
    if session.plan.protocol == StreamProtocol::VodHls && req.action == "audio_track" {
        let idx = req.value.unwrap_or(0) as usize;
        let mut cur_sec = session.last_known_pos_sec;
        if let MediaTransport::HeyoSyncTv { ref client } = session.transport {
            if let Some(tel) = client.latest_telemetry().await {
                let pb = tel
                    .get("playback_state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let pos_s = tel.get("position_ms").and_then(|v| v.as_u64()).unwrap_or(0) / 1000;
                // 仅当电视处于稳定播放/暂停态且进度 > 0 时更新，防止连按切音轨读到 BUFFERING 的 0 归零
                if matches!(pb, "PLAYING" | "PAUSED") && pos_s > 0 {
                    cur_sec = pos_s;
                }
            }
            let clamped = clamp_transcode_seek_sec(cur_sec, session.probe.duration_sec);
            let (next_master, hls_sess) = session
                .server
                .create_hls_session(
                    &session.handle.video_token,
                    session.plan.clone(),
                    idx,
                    clamped,
                )
                .await?;
            hls_sess.spawn_warmup();
            session.audio_index = idx;
            session.play_url = next_master.clone();
            session.last_known_pos_sec = clamped;
            session.seek_hold_until = Some(Instant::now() + Duration::from_millis(1600));
            session.seek_hold_target_sec = clamped;
            client
                .push_direct_media_at(&next_master, None, &session.handle.title, clamped * 1000)
                .await
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }

    // B. 实时重封装流模式（DirectStream 无损直通 / 免装 DLNA / 旧版 TV v0.1.7）：拖动与切音轨通过服务端重定位并同步偏移字幕
    if session.plan.protocol == StreamProtocol::LegacyTs
        && matches!(req.action.as_str(), "seek" | "audio_track")
    {
        if req.action == "seek" {
            let sec = req.value.ok_or_else(|| "缺少跳转秒数".to_string())?;
            session.base_offset_sec = clamp_transcode_seek_sec(sec, session.probe.duration_sec);
        } else if req.action == "audio_track" {
            let idx = req.value.unwrap_or(0) as usize;
            let mut next_offset = session.last_known_pos_sec.max(session.base_offset_sec);
            match &session.transport {
                MediaTransport::HeyoSyncTv { client } => {
                    if let Some(tel) = client.latest_telemetry().await {
                        let pb = tel
                            .get("playback_state")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let pos_sec =
                            tel.get("position_ms").and_then(|v| v.as_u64()).unwrap_or(0) / 1000;
                        if matches!(pb, "PLAYING" | "PAUSED") && pos_sec > 0 {
                            next_offset = session.base_offset_sec.saturating_add(pos_sec);
                        }
                    }
                }
                MediaTransport::Dlna {
                    av_transport_url, ..
                } => {
                    if let Ok(info) = state
                        .dlna_client
                        .get_position_info(av_transport_url, None)
                        .await
                    {
                        if info.rel_time_sec > 0 {
                            next_offset = session.base_offset_sec.saturating_add(info.rel_time_sec);
                        }
                    }
                }
            }
            session.base_offset_sec =
                clamp_transcode_seek_sec(next_offset, session.probe.duration_sec);
            session.audio_index = idx;
        }
        session.stream_rev = session.stream_rev.saturating_add(1);
        session.last_known_pos_sec = session.base_offset_sec;
        session.seek_hold_until = Some(Instant::now() + Duration::from_millis(1600));
        session.seek_hold_target_sec = session.base_offset_sec;
        let next_url = session.server.transcode_url(
            &session.handle.video_token,
            session.mode,
            session.base_offset_sec,
            session.audio_index,
            session.stream_rev,
        );
        let shifted_sub_url = if session.plan.tier == PlaybackTier::DirectStream {
            if let Some(st) = session.handle.subtitle_token.as_deref() {
                let kf_ms = if session.base_offset_sec > 0 {
                    probe_keyframe_ms_before(Path::new(&session.video_path), session.base_offset_sec)
                        .await
                        .unwrap_or_else(|| session.base_offset_sec.saturating_mul(1000))
                } else {
                    0
                };
                Some(session.server.subtitle_vtt_url_with_offset_ms(st, kf_ms))
            } else {
                None
            }
        } else {
            None
        };
        session.play_url = next_url.clone();
        match &session.transport {
            MediaTransport::HeyoSyncTv { client } => {
                client
                    .push_direct_media(&next_url, shifted_sub_url.as_deref(), &session.handle.title)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            MediaTransport::Dlna {
                av_transport_url, ..
            } => {
                state
                    .dlna_client
                    .play_media(
                        av_transport_url,
                        &next_url,
                        &session.handle.title,
                        "video/mp2t",
                        0,
                        None,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        return Ok(());
    }

    if req.action == "audio_track" {
        session.audio_index = req.value.unwrap_or(0) as usize;
    }
    if req.action == "seek" {
        if let Some(sec) = req.value {
            session.last_known_pos_sec = sec;
            session.seek_hold_until = Some(Instant::now() + Duration::from_millis(1500));
            session.seek_hold_target_sec = sec;
        }
    }

    match &session.transport {
        MediaTransport::HeyoSyncTv { client } => {
            let val_str = req
                .text_value
                .clone()
                .or_else(|| req.value.map(|v| v.to_string()));
            client
                .send_media_cmd(&req.action, val_str)
                .await
                .map_err(|e| e.to_string())?;
        }
        MediaTransport::Dlna {
            av_transport_url,
            rendering_control_url,
        } => match req.action.as_str() {
            "play" => state
                .dlna_client
                .play(av_transport_url)
                .await
                .map_err(|e| e.to_string())?,
            "pause" => state
                .dlna_client
                .pause(av_transport_url)
                .await
                .map_err(|e| e.to_string())?,
            "seek" => {
                let sec = req.value.ok_or_else(|| "缺少跳转秒数".to_string())?;
                state
                    .dlna_client
                    .seek_seconds(av_transport_url, sec)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            "volume" => {
                let vol = req.value.unwrap_or(50).min(100) as u8;
                let rc_url = rendering_control_url
                    .as_deref()
                    .ok_or_else(|| "该电视未提供 DLNA 音量控制接口".to_string())?;
                state
                    .dlna_client
                    .set_volume(rc_url, vol)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            other => return Err(format!("免装 DLNA 模式暂不支持动作: {other}")),
        },
    }
    Ok(())
}

/// 影院播放期实时健康诊断：
/// 1) 推片满 3.5 秒（或电视已报错）但本机 HTTP 服收到 `0` 个请求 → 100% 确诊为防火墙入站拦截或路由器 AP 隔离（无需干等 18 秒）；
/// 2) 为未升级 v0.1.9 的旧版电视补齐结构化 `player_error_code`，并智能修正其硬编码的“60GB 原盘请切兼容转码”失真提示。
#[allow(clippy::too_many_arguments)]
fn evaluate_cinema_playback_health(
    elapsed: Duration,
    transport_state: &str,
    raw_error: Option<&str>,
    raw_error_code: Option<&str>,
    request_count: u64,
    bytes_sent: u64,
    file_size_bytes: u64,
    mode: MediaTranscodeMode,
    firewall_allowed: bool,
    bind_ip: Ipv4Addr,
    server_port: u16,
    target_tv_ip: Ipv4Addr,
) -> Option<(String, String)> {
    let upper_state = transport_state.to_ascii_uppercase();
    let not_playing_yet = !upper_state.contains("PLAY") && !upper_state.contains("PAUSE");

    if request_count == 0
        && (raw_error.is_some() || (elapsed >= Duration::from_millis(3500) && not_playing_yet))
    {
        let msg = if !firewall_allowed {
            format!(
                "电视未能连入本机媒体端口 {server_port}（收到 0 个请求）：当前目录程序尚未放行 Windows 防火墙，请点击右侧「一键放行并重播」"
            )
        } else {
            format!(
                "电视 ({target_tv_ip}) 未能连入本机 {bind_ip}:{server_port}（收到 0 个请求）：请检查路由器 AP 隔离/访客网络或第三方安全软件防火墙"
            )
        };
        return Some(("network_blocked".to_string(), msg));
    }

    let err_text = raw_error?;
    let lower = err_text.to_ascii_lowercase();

    let inferred_code = if let Some(c) = raw_error_code.filter(|s| !s.is_empty()) {
        c.to_string()
    } else if err_text.contains("音轨") || lower.contains("audio") {
        "audio_unsupported".to_string()
    } else if err_text.contains("防火墙")
        || err_text.contains("无法连入")
        || lower.contains("cannot connect")
    {
        "network_blocked".to_string()
    } else if lower.contains("http 5") || err_text.contains("转码服务") {
        "transcode_failed".to_string()
    } else if err_text.contains("硬件不支持")
        || err_text.contains("封装")
        || err_text.contains("内存不足")
        || lower.contains("video format")
        || lower.contains("container")
        || lower.contains("memory")
    {
        "video_or_container_unsupported".to_string()
    } else {
        "other".to_string()
    };

    // 纠偏旧版 TV v0.1.8 硬编码的“60GB 原盘…请切换兼容转码”失真文案
    if err_text.contains("60GB 高码率原盘")
        || (lower.contains("timed out") && lower.contains("switch to compatible transcode"))
    {
        if mode != MediaTranscodeMode::Direct {
            return Some((
                "transcode_failed".to_string(),
                format!(
                    "局域网读取或本机转码分片超时（已收 {request_count} 次请求 · 已发 {:.1} MB），可点击右侧试播「原画」或打开「体检排查」",
                    bytes_sent as f64 / 1_048_576.0
                ),
            ));
        }
        if file_size_bytes < 2 * 1024 * 1024 * 1024 {
            return Some((
                "other".to_string(),
                "局域网读取超时或无线传输抖动，请检查电视与电脑网络连接稳定性".to_string(),
            ));
        }
    }

    Some((inferred_code, err_text.to_string()))
}

#[tauri::command]
async fn get_media_position(state: State<'_, BackendState>) -> Result<MediaPositionDto, String> {
    let fw_allowed = { state.snapshot.lock().await.firewall_allowed };
    let mut guard = state.active_media.lock().await;
    let session = guard
        .as_mut()
        .ok_or_else(|| "当前没有活跃影片会话".to_string())?;

    // 计算服务端实时向电视推送文件的局域网真实速率（MB/s）
    let xfer = session.server.transfer_snapshot();
    let live_encoder_label = session
        .server
        .active_encoder_label()
        .unwrap_or_else(|| session.encoder_label.clone());
    let now = Instant::now();
    let dt = now.duration_since(session.last_speed_ts).as_secs_f32();
    if dt >= 0.45 {
        let delta = xfer.bytes_sent.saturating_sub(session.last_bytes_sent);
        session.last_speed_mbs = (delta as f32 / (1024.0 * 1024.0)) / dt;
        session.last_bytes_sent = xfer.bytes_sent;
        session.last_speed_ts = now;
    }
    let speed_mbs = (session.last_speed_mbs * 10.0).round() / 10.0;
    let mode = session.mode;
    // 仅老式无定长 LegacyTs 需要叠加 base_offset_sec；原画 HttpRange 与点播 VodHls 均由电视端汇报绝对进度
    let offset_sec = if session.plan.protocol == StreamProtocol::LegacyTs {
        session.base_offset_sec
    } else {
        0
    };
    let probed_dur = session.probe.duration_sec;
    let selected_audio = session.audio_index;

    let parse_tv_tracks = |tel: &serde_json::Value, key: &str| -> Vec<TvTrackInfo> {
        tel.get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let index = item.get("index")?.as_i64()? as i32;
                        let label = item
                            .get("label")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Track")
                            .to_string();
                        let selected = item
                            .get("selected")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        Some(TvTrackInfo {
                            index,
                            label,
                            selected,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut has_live_telemetry = false;
    let mut raw_err_code: Option<String> = None;
    let mut dto = match &session.transport {
        MediaTransport::HeyoSyncTv { client } => {
            if let Some(tel) = client.latest_telemetry().await {
                has_live_telemetry = true;
                let pos_sec = tel.get("position_ms").and_then(|v| v.as_u64()).unwrap_or(0) / 1000;
                let dur_sec = tel.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0) / 1000;
                let playing = tel.get("playing").and_then(|v| v.as_bool()).unwrap_or(false);
                let pb_state = tel
                    .get("playback_state")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if playing {
                            "PLAYING".to_string()
                        } else {
                            "BUFFERING".to_string()
                        }
                    });
                let buffered_pct = tel
                    .get("buffered_pct")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    .min(100) as u8;
                let player_error = tel
                    .get("player_error")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                raw_err_code = tel
                    .get("player_error_code")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let tv_sub_tracks = parse_tv_tracks(&tel, "sub_tracks");
                let tv_audio_tracks = parse_tv_tracks(&tel, "audio_tracks");
                MediaPositionDto {
                    rel_time_sec: offset_sec.saturating_add(pos_sec),
                    duration_sec: if dur_sec > 0 { dur_sec } else { probed_dur },
                    transport_state: pb_state,
                    volume: Some(100),
                    buffered_pct,
                    player_error,
                    player_error_code: None,
                    encoder_label: Some(live_encoder_label.clone()),
                    request_count: xfer.request_count,
                    firewall_allowed: fw_allowed,
                    speed_mbs,
                    total_sent_bytes: xfer.bytes_sent,
                    active_streams: xfer.active_streams,
                    transcode_mode: mode,
                    selected_audio_index: selected_audio,
                    tv_sub_tracks,
                    tv_audio_tracks,
                }
            } else {
                MediaPositionDto {
                    rel_time_sec: session.last_known_pos_sec,
                    duration_sec: probed_dur,
                    transport_state: "BUFFERING".to_string(),
                    volume: Some(100),
                    buffered_pct: 0,
                    player_error: None,
                    player_error_code: None,
                    encoder_label: Some(live_encoder_label.clone()),
                    request_count: xfer.request_count,
                    firewall_allowed: fw_allowed,
                    speed_mbs,
                    total_sent_bytes: xfer.bytes_sent,
                    active_streams: xfer.active_streams,
                    transcode_mode: mode,
                    selected_audio_index: selected_audio,
                    tv_sub_tracks: Vec::new(),
                    tv_audio_tracks: Vec::new(),
                }
            }
        }
        MediaTransport::Dlna {
            av_transport_url,
            rendering_control_url,
        } => {
            let info = state
                .dlna_client
                .get_position_info(av_transport_url, rendering_control_url.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            has_live_telemetry = true;
            MediaPositionDto {
                rel_time_sec: offset_sec.saturating_add(info.rel_time_sec),
                duration_sec: if info.duration_sec > 0 {
                    info.duration_sec
                } else {
                    probed_dur
                },
                transport_state: info.transport_state,
                volume: info.volume,
                buffered_pct: 0,
                player_error: None,
                player_error_code: None,
                encoder_label: Some(live_encoder_label),
                request_count: xfer.request_count,
                firewall_allowed: fw_allowed,
                speed_mbs,
                total_sent_bytes: xfer.bytes_sent,
                active_streams: xfer.active_streams,
                transcode_mode: mode,
                selected_audio_index: selected_audio,
                tv_sub_tracks: Vec::new(),
                tv_audio_tracks: Vec::new(),
            }
        }
    };

    // 执行 3.5s 零入站请求自检与错误分类纠偏
    let mut err_to_record: Option<String> = None;
    if let Some((err_code, err_msg)) = evaluate_cinema_playback_health(
        session.pushed_at.elapsed(),
        &dto.transport_state,
        dto.player_error.as_deref(),
        raw_err_code.as_deref(),
        xfer.request_count,
        xfer.bytes_sent,
        session.handle.size_bytes,
        session.mode,
        fw_allowed,
        session.server.bind_ip(),
        session.server.port(),
        session.target_ip,
    ) {
        if dto.transport_state.eq_ignore_ascii_case("BUFFERING") {
            dto.transport_state = "ERROR".to_string();
        }
        if session.last_logged_player_err.as_deref() != Some(err_msg.as_str()) {
            session.last_logged_player_err = Some(err_msg.clone());
            err_to_record = Some(err_msg.clone());
        }
        dto.player_error_code = Some(err_code);
        dto.player_error = Some(err_msg);
    } else if dto.transport_state.eq_ignore_ascii_case("PLAYING") {
        session.last_logged_player_err = None;
    }

    // 拖动进度条 / 切音轨后的 1.6s 保护窗口内抑制滞后遥测回弹；
    // 仅在收到真实非 BUFFERING 遥测并命中目标区间后才提前解除，绝不被 latest_telemetry==None 占位分支自毁！
    if let Some(hold_until) = session.seek_hold_until {
        if Instant::now() < hold_until {
            if dto.rel_time_sec.abs_diff(session.seek_hold_target_sec) > 3 {
                dto.rel_time_sec = session.seek_hold_target_sec;
            } else if has_live_telemetry && !dto.transport_state.eq_ignore_ascii_case("BUFFERING") {
                session.seek_hold_until = None;
            }
        } else {
            session.seek_hold_until = None;
        }
    }

    let mut pending_resume_save: Option<(String, u64, u64, u64)> = None;
    if dto.rel_time_sec > 0 {
        session.last_known_pos_sec = dto.rel_time_sec;
        if session.last_resume_save_ts.elapsed() >= Duration::from_secs(15) {
            session.last_resume_save_ts = Instant::now();
            pending_resume_save = Some((
                session.video_path.clone(),
                session.handle.size_bytes,
                dto.rel_time_sec,
                dto.duration_sec,
            ));
        }
    }
    // 先释放 active_media 锁再写日志与断点，避免磁盘抖动或锁嵌套卡死异步播控
    drop(guard);
    if let Some(ref err_msg) = err_to_record {
        state.record_failure("cinema-play", err_msg).await;
    }
    if let Some((vp, sz, pos, dur)) = pending_resume_save {
        tokio::task::spawn_blocking(move || {
            resume::save_resume_position(&vp, sz, pos, dur);
        });
    }
    Ok(dto)
}

#[tauri::command]
async fn cancel_pin_pairing(state: State<'_, BackendState>) -> Result<(), String> {
    *state.pending_pin.lock().await = None;
    *state.pending_approved.lock().await = None;
    Ok(())
}

#[tauri::command]
async fn stop_session(app: AppHandle, state: State<'_, BackendState>) -> Result<(), String> {
    state.stop_all_sessions().await;
    state.emit_snapshot(&app).await;
    Ok(())
}

#[tauri::command]
async fn check_and_fix_firewall(
    app: AppHandle,
    state: State<'_, BackendState>,
    apply: bool,
) -> Result<FirewallStatus, String> {
    let fw_res = tokio::task::spawn_blocking(move || {
        if apply {
            firewall::apply_firewall_rule_elevated()
        } else {
            Ok(firewall::check_firewall_status())
        }
    })
    .await
    .map_err(|e| format!("检测任务中断: {e}"))?;

    let fw = match fw_res {
        Ok(st) => {
            if st.allowed {
                state.clear_failure().await;
            } else if apply {
                state.record_failure("firewall", &st.message).await;
            }
            st
        }
        Err(err) => {
            state.record_failure("firewall", &err).await;
            return Err(err);
        }
    };

    {
        let mut snap = state.snapshot.lock().await;
        snap.firewall_allowed = fw.allowed;
    }
    state.emit_snapshot(&app).await;
    Ok(fw)
}

#[tauri::command]
async fn prepare_ports(state: State<'_, BackendState>) -> Result<PortPrepareReport, String> {
    let pref = *state.preferred_lan_ip.lock().await;
    let selected_ip = {
        let snap = state.snapshot.lock().await;
        snap.selected_device_id
            .as_ref()
            .and_then(|id| snap.devices.iter().find(|d| &d.id == id))
            .map(|d| d.ip)
    };
    let bind_ip = pick_lan_ip_for_target(selected_ip, pref).unwrap_or(Ipv4Addr::LOCALHOST);
    tokio::task::spawn_blocking(move || prepare_service_ports(bind_ip))
        .await
        .map_err(|e| format!("端口准备检查中断: {e}"))
}

#[tauri::command]
async fn run_cast_diagnostics(state: State<'_, BackendState>) -> Result<DiagnosticReport, String> {
    let pref = *state.preferred_lan_ip.lock().await;
    let selected_dev = {
        let snap = state.snapshot.lock().await;
        snap.selected_device_id
            .as_ref()
            .and_then(|id| snap.devices.iter().find(|d| &d.id == id))
            .cloned()
    };
    let last_fail = state.last_failure.lock().await.clone();
    Ok(diagnostics::run_full_diagnostics(pref, selected_dev, last_fail).await)
}

#[tauri::command]
async fn export_diagnostic_bundle(state: State<'_, BackendState>) -> Result<String, String> {
    let report = run_cast_diagnostics(state).await?;
    diagnostics::export_diagnostic_report(&report)
}

#[tauri::command]
async fn recover_system_audio(
    app: AppHandle,
    state: State<'_, BackendState>,
) -> Result<String, String> {
    let msg = tokio::task::spawn_blocking(heyosync_capture::force_recover_system_audio)
        .await
        .map_err(|e| format!("恢复声音任务失败: {e}"))??;
    {
        let mut snap = state.snapshot.lock().await;
        snap.audio_healthy = true;
    }
    state.emit_snapshot(&app).await;
    Ok(msg)
}

#[tauri::command]
async fn get_app_meta() -> Result<updater::AppMetaInfo, String> {
    Ok(updater::get_app_meta(EMBEDDED_TV_VERSION_CODE))
}

#[tauri::command]
async fn set_update_mirror(prefix: String) -> Result<String, String> {
    updater::set_update_mirror(&prefix)
}

#[tauri::command]
async fn check_for_updates(
    state: State<'_, BackendState>,
    auto_mode: Option<bool>,
) -> Result<Option<updater::UpdateCheckResult>, String> {
    let res = updater::check_for_updates(auto_mode.unwrap_or(false)).await?;
    if let Some(ref found) = res {
        *state.last_update_check.lock().await = Some(found.clone());
    }
    Ok(res)
}

#[tauri::command]
async fn download_and_install_update(
    app: AppHandle,
    state: State<'_, BackendState>,
    mirror_override: Option<String>,
) -> Result<(), String> {
    // 纵深防御：只消费后端缓存的权威 Release 元数据，绝不信任前端回传的 URL / 哈希 / 版本号
    let cached = state
        .last_update_check
        .lock()
        .await
        .clone()
        .ok_or_else(|| "请先点击「检查更新」获取官方版本信息后再执行更新".to_string())?;
    updater::download_and_prepare_update(&app, cached, mirror_override).await?;

    // 替换重启前先优雅终止活跃投屏会话并强制恢复电脑系统音频，防止残留静音
    let _ = stop_session(app.clone(), state).await;
    let _ = heyosync_capture::force_recover_system_audio();
    tray::ALLOW_APP_EXIT.store(true, Ordering::SeqCst);

    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        app_clone.exit(0);
    });
    Ok(())
}

#[tauri::command]
async fn open_external_url(url: String) -> Result<(), String> {
    updater::open_external_url(&url)
}

#[tauri::command]
async fn get_app_language(state: State<'_, BackendState>) -> Result<Option<String>, String> {
    let saved = updater::get_saved_language();
    if let Some(ref l) = saved {
        *state.app_lang.lock().await = l.clone();
    }
    Ok(saved)
}

#[tauri::command]
async fn set_app_language(
    app: AppHandle,
    state: State<'_, BackendState>,
    lang: String,
    persist: Option<bool>,
) -> Result<String, String> {
    let normalized = if persist.unwrap_or(true) {
        updater::save_language(&lang)?
    } else {
        updater::normalize_language(&lang).to_string()
    };
    *state.app_lang.lock().await = normalized.clone();
    tray::update_tray_language(&app, &normalized);

    // 若当前正连接 HeyoSync TV（无论是实时投屏还是本地影片直推），立刻实时热切换电视端语言，并在统一锁序下原子同步网页码 QR！
    let mut need_emit_snap = false;
    {
        let mut live_guard = state.active_live.lock().await;
        if let Some(live) = live_guard.as_mut() {
            live.set_language(&normalized).await;
            let mut snap = state.snapshot.lock().await;
            snap.web_receiver_url = Some(live.dto.web_url.clone());
            need_emit_snap = true;
        }
    }
    if need_emit_snap {
        state.emit_snapshot(&app).await;
    }
    {
        let media_guard = state.active_media.lock().await;
        if let Some(media) = media_guard.as_ref() {
            if let MediaTransport::HeyoSyncTv { ref client } = media.transport {
                let _ = client.set_language(&normalized).await;
            }
        }
    }

    Ok(normalized)
}

/// 托盘退出统一优雅收尾：通知电视停播、回收 FFmpeg 转码进程并恢复电脑扬声器后再退出进程
pub(crate) async fn graceful_quit(app: AppHandle) {
    tray::ALLOW_APP_EXIT.store(true, Ordering::SeqCst);
    let state = app.state::<BackendState>();
    let _ = tokio::time::timeout(Duration::from_millis(1500), state.stop_all_sessions()).await;
    let _ = heyosync_capture::force_recover_system_audio();
    app.exit(0);
}

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            let _ = tray::show_or_recreate_main_window(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(BackendState::new())
        .invoke_handler(tauri::generate_handler![
            get_state_snapshot,
            list_lan_nics,
            list_capture_sources,
            set_preferred_lan_ip,
            scan_devices,
            add_manual_ip,
            remove_device,
            select_device,
            set_preferences,
            start_live_cast,
            get_active_live,
            toggle_privacy_mask,
            rotate_web_token,
            get_ffmpeg_capabilities,
            push_local_media,
            get_active_media,
            control_media,
            get_media_position,
            stop_session,
            cancel_pin_pairing,
            check_and_fix_firewall,
            recover_system_audio,
            get_embedded_apk_info,
            probe_adb_port,
            adb_deploy_tv,
            prepare_ports,
            run_cast_diagnostics,
            export_diagnostic_bundle,
            get_app_meta,
            set_update_mirror,
            check_for_updates,
            download_and_install_update,
            open_external_url,
            get_app_language,
            set_app_language,
        ])
        .setup(|app| {
            let init_lang = updater::get_saved_language().unwrap_or_else(|| "zh-CN".to_string());
            tray::setup_tray(app.handle(), &init_lang)?;
            if let Some(main_win) = app.get_webview_window(tray::MAIN_WINDOW_LABEL) {
                tray::attach_destroy_on_close(&main_win);
            }

            // 启动常驻 UDP 19839 电视存活信标监听器（事件阻塞 0 CPU 空转，兜底屏蔽 mDNS 的路由器）
            let beacon_cache = app.state::<BackendState>().beacon_cache.clone();
            tauri::async_runtime::spawn(async move {
                beacon_cache.start_background();
            });

            // 后台预热本机 FFmpeg / GPU 硬件编码探针缓存，确保首次拖入影片时 0ms 瞬时命中
            tauri::async_runtime::spawn(async move {
                let _ = tokio::task::spawn_blocking(detect_ffmpeg_capabilities).await;
            });

            // 后台异步检测 Windows 防火墙状态并更新快照，不阻塞主窗口瞬时冷启动
            let fw_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Ok(fw) = tokio::task::spawn_blocking(firewall::check_firewall_status).await {
                    let state = fw_app.state::<BackendState>();
                    {
                        let mut snap = state.snapshot.lock().await;
                        snap.firewall_allowed = fw.allowed;
                    }
                    state.emit_snapshot(&fw_app).await;
                }
            });

            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(1));
                loop {
                    interval.tick().await;
                    let state = handle.state::<BackendState>();

                    // 待机无投屏会话时快速跳过，保持常驻 0 CPU 唤醒开销
                    let is_idle = {
                        let snap = state.snapshot.lock().await;
                        snap.cast_mode == CastMode::Idle
                    };
                    if is_idle {
                        continue;
                    }

                    // 后台常驻响应电视遥控器在老式无定长兼容转码模式下发来的左右键快进/后退请求（HLS 与原画由电视端原生秒跳）
                    {
                        let mut m_guard = state.active_media.lock().await;
                        if let Some(session) = m_guard.as_mut() {
                            if session.plan.protocol == StreamProtocol::LegacyTs {
                                if let MediaTransport::HeyoSyncTv { ref client } = session.transport {
                                    let delta = client.take_pending_seek_delta();
                                    if delta != 0 {
                                        let cur_rel = client
                                            .latest_telemetry()
                                            .await
                                            .and_then(|t| t.get("position_ms").and_then(|v| v.as_u64()))
                                            .unwrap_or(0)
                                            / 1000;
                                        let cur_total = session.base_offset_sec.saturating_add(cur_rel) as i64;
                                        let target_sec = (cur_total + delta).max(0) as u64;
                                        session.base_offset_sec = clamp_transcode_seek_sec(
                                            target_sec,
                                            session.probe.duration_sec,
                                        );
                                        session.stream_rev = session.stream_rev.saturating_add(1);
                                        session.last_known_pos_sec = session.base_offset_sec;
                                        session.seek_hold_until =
                                            Some(Instant::now() + Duration::from_millis(1600));
                                        session.seek_hold_target_sec = session.base_offset_sec;
                                        let next_url = session.server.transcode_url(
                                            &session.handle.video_token,
                                            session.mode,
                                            session.base_offset_sec,
                                            session.audio_index,
                                            session.stream_rev,
                                        );
                                        let shifted_sub = if session.plan.tier
                                            == PlaybackTier::DirectStream
                                        {
                                            if let Some(st) =
                                                session.handle.subtitle_token.as_deref()
                                            {
                                                let kf_ms = if session.base_offset_sec > 0 {
                                                    probe_keyframe_ms_before(
                                                        Path::new(&session.video_path),
                                                        session.base_offset_sec,
                                                    )
                                                    .await
                                                    .unwrap_or_else(|| {
                                                        session.base_offset_sec.saturating_mul(1000)
                                                    })
                                                } else {
                                                    0
                                                };
                                                Some(
                                                    session
                                                        .server
                                                        .subtitle_vtt_url_with_offset_ms(st, kf_ms),
                                                )
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        };
                                        session.play_url = next_url.clone();
                                        let _ = client
                                            .push_direct_media(
                                                &next_url,
                                                shifted_sub.as_deref(),
                                                &session.handle.title,
                                            )
                                            .await;
                                    }
                                }
                            }
                        }
                    }

                    // 优先识别电视端按遥控器返回键主动发回的 CLIENT_STOP（优雅自动收尾恢复本机声音，不记为故障）
                    let tv_remote_stopped = {
                        let live_stopped = state
                            .active_live
                            .lock()
                            .await
                            .as_ref()
                            .is_some_and(ActiveLiveSession::take_tv_remote_stopped);
                        let media_stopped = state.active_media.lock().await.as_ref().is_some_and(|s| {
                            matches!(&s.transport, MediaTransport::HeyoSyncTv { client } if client.take_remote_stopped())
                        });
                        live_stopped || media_stopped
                    };
                    if tv_remote_stopped {
                        append_log_line(
                            "INFO",
                            "tv-client",
                            "电视端已主动退出投屏，桌面端自动停止推流并恢复本机音频",
                        );
                        state.stop_all_sessions().await;
                        if handle.get_webview_window(tray::MAIN_WINDOW_LABEL).is_some() {
                            let _ = handle.emit("heyosync://tv-session-ended", "remote_stopped");
                        }
                        state.emit_snapshot(&handle).await;
                        continue;
                    }

                    // 检测直连的 HeyoSync TV 是否意外掉线/关机/退出 App：若断连则立即停止空转并恢复电脑声音！
                    let tv_dropped = {
                        let live_dropped = state
                            .active_live
                            .lock()
                            .await
                            .as_ref()
                            .is_some_and(ActiveLiveSession::is_tv_disconnected);
                        let media_dropped = state.active_media.lock().await.as_ref().is_some_and(|s| {
                            matches!(&s.transport, MediaTransport::HeyoSyncTv { client } if client.is_closed())
                        });
                        live_dropped || media_dropped
                    };
                    if tv_dropped {
                        append_log_line(
                            "WARN",
                            "tv-client",
                            "检测到 HeyoSync TV 断开连接，自动停止当前会话并恢复电脑音频",
                        );
                        state.stop_all_sessions().await;
                        state
                            .record_failure(
                                "tv-disconnected",
                                "与 HeyoSync TV 的连接已断开，已自动停止投屏并恢复本机声音",
                            )
                            .await;
                        if handle.get_webview_window(tray::MAIN_WINDOW_LABEL).is_some() {
                            let _ = handle.emit("heyosync://tv-session-ended", "disconnected");
                        }
                        state.emit_snapshot(&handle).await;
                        continue;
                    }

                    let metrics = {
                        let guard = state.active_live.lock().await;
                        guard.as_ref().map(|live| live.current_metrics())
                    };
                    if let Some((fps, mbps, viewers, tv_rtt)) = metrics {
                        let mut snap = state.snapshot.lock().await;
                        snap.fps = Some(fps);
                        snap.bitrate_mbps = Some(mbps);
                        snap.web_viewers = viewers;
                        snap.latency_ms = tv_rtt;
                        if handle.get_webview_window(tray::MAIN_WINDOW_LABEL).is_some() {
                            let _ = handle.emit("heyosync://state-patch", snap.clone());
                        }
                    }
                }
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("构建 HeyoSync Tauri 运行时失败");

    app.run(|_app_handle, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() && !tray::ALLOW_APP_EXIT.load(Ordering::SeqCst) {
                api.prevent_exit();
            } else {
                let _ = heyosync_capture::force_recover_system_audio();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_tcp_adb_port_detects_open_listener() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind local listener");
        let port = listener.local_addr().expect("local addr").port();

        let accept_task = tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        let res = probe_tcp_adb_port(Ipv4Addr::LOCALHOST, port).await;
        let _ = accept_task.await;

        assert!(res.reachable);
        assert_eq!(res.port, port);
        assert!(res.latency_ms.is_some());
        assert!(res.error_kind.is_none());
    }

    #[tokio::test]
    async fn probe_tcp_adb_port_reports_refused_on_closed_port() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind ephemeral port");
        let closed_port = listener.local_addr().expect("local addr").port();
        drop(listener);

        let res = probe_tcp_adb_port(Ipv4Addr::LOCALHOST, closed_port).await;
        assert!(!res.reachable);
        assert_eq!(res.port, closed_port);
        assert!(res.latency_ms.is_none());
        assert_eq!(res.error_kind.as_deref(), Some("refused"));
    }

    #[tokio::test]
    async fn validates_adb_probe_args_and_timeout_branch() {
        assert!(parse_adb_probe_args("not-an-ip", Some(5555)).is_err());
        assert!(parse_adb_probe_args("192.168.1.999", None).is_err());
        assert!(parse_adb_probe_args("192.168.1.10", Some(0)).is_err());
        assert_eq!(
            parse_adb_probe_args(" 192.168.1.10 ", None).expect("valid default port"),
            (Ipv4Addr::new(192, 168, 1, 10), 5555)
        );

        // RFC 5737 TEST-NET-1 不可路由黑洞地址，使用极短 40ms 窗口稳定验证 timeout 分支
        let res = probe_tcp_adb_port_with_timeout(
            Ipv4Addr::new(192, 0, 2, 1),
            5555,
            Duration::from_millis(40),
        )
        .await;
        assert!(!res.reachable);
        assert!(matches!(
            res.error_kind.as_deref(),
            Some("timeout") | Some("unreachable")
        ));
    }

    #[test]
    fn cinema_health_diagnoses_zero_request_firewall_ap_isolation_and_rewrites_legacy_60gb_msg() {
        let host_ip = Ipv4Addr::new(192, 168, 5, 10);
        let tv_ip = Ipv4Addr::new(192, 168, 5, 27);

        // 1. 满 3.5 秒收到 0 个请求且当前目录未放行防火墙 → 立即确诊防火墙拦截，无需干等 18 秒
        let (code_fw, msg_fw) = evaluate_cinema_playback_health(
            Duration::from_millis(3600),
            "BUFFERING",
            None,
            None,
            0,
            0,
            35_300_000,
            MediaTranscodeMode::Compat1080p,
            false,
            host_ip,
            19851,
            tv_ip,
        )
        .expect("3.5s 零请求应立即输出防火墙诊断");
        assert_eq!(code_fw, "network_blocked");
        assert!(msg_fw.contains("19851"));
        assert!(msg_fw.contains("一键放行并重播"));

        // 2. 满 3.5 秒收到 0 个请求但 Windows 防火墙已放行 → 确诊路由器 AP 隔离或第三方防火墙
        let (code_ap, msg_ap) = evaluate_cinema_playback_health(
            Duration::from_millis(3600),
            "BUFFERING",
            None,
            None,
            0,
            0,
            35_300_000,
            MediaTranscodeMode::Direct,
            true,
            host_ip,
            19850,
            tv_ip,
        )
        .expect("3.5s 零请求应输出 AP 隔离诊断");
        assert_eq!(code_ap, "network_blocked");
        assert!(msg_ap.contains("AP 隔离"));

        // 3. 尚未满 3.5 秒且无报错时不误报
        assert!(evaluate_cinema_playback_health(
            Duration::from_millis(1200),
            "BUFFERING",
            None,
            None,
            0,
            0,
            35_300_000,
            MediaTranscodeMode::Direct,
            false,
            host_ip,
            19851,
            tv_ip,
        )
        .is_none());

        // 4. 旧版 TV v0.1.8 在 1080p 兼容模式 + 35.3MB 小文件下仍报“60GB 高码率原盘…请切换兼容转码”时自动纠偏
        let (code_legacy, msg_legacy) = evaluate_cinema_playback_health(
            Duration::from_secs(19),
            "ERROR",
            Some("局域网拉流超时或带宽不足（60GB 高码率原盘易超出百兆网口上限），请在电脑端切换「兼容转码」"),
            None,
            2,
            4096,
            35_300_000,
            MediaTranscodeMode::Compat1080p,
            true,
            host_ip,
            19850,
            tv_ip,
        )
        .expect("旧版失真文案应被纠偏");
        assert_eq!(code_legacy, "transcode_failed");
        assert!(!msg_legacy.contains("60GB 高码率原盘"));
        assert!(msg_legacy.contains("本机转码分片超时"));
        assert!(msg_legacy.contains("原画"));
    }
}
