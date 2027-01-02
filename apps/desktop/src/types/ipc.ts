import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { BrandSlug } from '../assets/tv-brands';

export type AudioRouteMode = 'tv-only' | 'both' | 'pc-only';
export type QualityPreset = 'presentation' | 'cinema' | 'low-bandwidth';
export type CastMode = 'idle' | 'screen-live' | 'media-direct' | 'web-receiver';
export type CaptureSourceKind = 'monitor' | 'window';
export type LiveTransportMode = 'heyosync-tv' | 'web' | 'dlna-ts';
export type MediaTranscodeMode = 'auto' | 'direct' | 'audio-compat' | 'compat-4k' | 'compat-1080p';
export type PlaybackTier = 'direct-play' | 'direct-stream' | 'transcode4k-hevc' | 'transcode1080p-h264';
export type StreamProtocol = 'http-range' | 'vod-hls' | 'legacy-ts';

export interface FfmpegCapabilities {
  available: boolean;
  ffmpegPath: string | null;
  ffprobePath: string | null;
  videoEncoder: string;
  isHardware: boolean;
  cudaFullPipeline?: boolean;
  hdrTonemapFilter?: boolean;
  hevcEncoder?: string | null;
  hevc10bit?: boolean;
  vulkanLibplacebo?: boolean;
  cudaHevcPipeline?: boolean;
}

export interface MediaSubtitleOption {
  index: number;
  label: string;
}

export interface ProbedAudioTrack {
  audioIndex: number;
  codec: string;
  channels: number;
  label: string;
  highRisk: boolean;
}

export interface TvDevice {
  id: string;
  name: string;
  ip: string;
  brand: BrandSlug;
  linkHint: string;
  online: boolean;
  udn?: string | null;
  dlnaLocation?: string | null;
  hasTvApp: boolean;
  appOnline: boolean;
  appVersion: string | null;
  adbLegacyPort: number | null;
  adbTlsPair: number | null;
  adbTlsConn: number | null;
  adbAuthorized: boolean;
  dlnaAvTransport: string | null;
  dlnaRenderingCtrl: string | null;
  pinned: boolean;
}

export interface AppStateSnapshot {
  version: string;
  hostLanIp: string | null;
  firewallAllowed: boolean;
  devices: TvDevice[];
  selectedDeviceId: string | null;
  castMode: CastMode;
  privacyMasked: boolean;
  audioMode: AudioRouteMode;
  isolateAppAudio: boolean;
  quality: QualityPreset;
  latencyMs: number | null;
  bitrateMbps: number | null;
  fps: number | null;
  audioHealthy: boolean;
  activeSourceTitle: string | null;
  encoderName: string | null;
  audioRouteDetail: string | null;
  webReceiverUrl: string | null;
  webViewers: number;
}

export interface LocalInterface {
  name: string;
  ip: string;
  netmask: string;
  isVirtual: boolean;
  isWiredHint: boolean;
  score: number;
}

export interface CaptureSourceInfo {
  id: string;
  kind: CaptureSourceKind;
  title: string;
  subtitle: string;
  width: number;
  height: number;
  isPrimary: boolean;
  isHdr: boolean;
  monitorIndex: number | null;
  deviceName?: string | null;
  hwnd: number | null;
  pid: number | null;
}

export interface LiveSessionDto {
  sourceId: string;
  sourceTitle: string;
  sourceKind: CaptureSourceKind;
  isHdr: boolean;
  encoderName: string;
  isHardware: boolean;
  audioStrategy: string;
  needsVirtualDriverHint: boolean;
  webUrl: string;
  qrSvg: string;
  dlnaLiveUrl: string | null;
  tvConnectedName: string | null;
  tvVersionCode?: number | null;
  encodeWidth?: number;
  encodeHeight?: number;
  encodeFps?: number;
}

export interface EmbeddedApkInfo {
  available: boolean;
  path: string;
  sizeBytes: number;
  versionName: string;
  versionCode: number;
}

export interface AdbProbeResult {
  ip: string;
  port: number;
  reachable: boolean;
  latencyMs: number | null;
  errorKind: 'refused' | 'timeout' | 'unreachable' | 'other' | null;
}

export interface DeployProgress {
  stage: string;
  percent: number;
  message: string;
}

export interface DeployResult {
  alreadyLatest: boolean;
  installedVersionCode: number | null;
  launched: boolean;
  message: string;
}

export interface MediaSessionDto {
  title: string;
  videoPath: string;
  subtitlePath: string | null;
  videoUrl: string;
  subtitleDetected: boolean;
  sizeBytes: number;
  mime: string;
  viaTvApp?: boolean;
  tvVersionCode?: number | null;
  requestedMode?: MediaTranscodeMode;
  transcodeMode: MediaTranscodeMode;
  effectiveTier?: PlaybackTier;
  streamProtocol?: StreamProtocol;
  decisionReason?: string;
  encoderLabel: string;
  ffmpegAvailable: boolean;
  durationSec: number;
  videoSummary: string;
  recommendCompat: boolean;
  recommendMode: MediaTranscodeMode | null;
  recommendReason: string | null;
  audioTracks: ProbedAudioTrack[];
  selectedAudioIndex: number;
  subtitleTracks?: MediaSubtitleOption[];
  resumeSec?: number | null;
  firewallAllowed?: boolean;
  serverPort?: number;
}

export interface TvTrackInfo {
  index: number;
  label: string;
  selected: boolean;
}

export interface DlnaPositionInfo {
  relTimeSec: number;
  durationSec: number;
  transportState: string;
  volume: number | null;
  bufferedPct: number;
  playerError: string | null;
  playerErrorCode?:
    | 'network_blocked'
    | 'audio_unsupported'
    | 'video_or_container_unsupported'
    | 'transcode_failed'
    | 'other'
    | string
    | null;
  encoderLabel?: string | null;
  requestCount?: number;
  firewallAllowed?: boolean;
  speedMbs: number;
  totalSentBytes: number;
  activeStreams: number;
  transcodeMode: MediaTranscodeMode;
  selectedAudioIndex: number;
  tvSubTracks?: TvTrackInfo[];
  tvAudioTracks?: TvTrackInfo[];
}

export interface FirewallStatus {
  allowed: boolean;
  ruleName: string;
  exePath: string;
  message: string;
}

export interface PortOwnerInfo {
  pid: number;
  processName: string;
}

export interface PortCheckItem {
  service: string;
  preferredPort: number;
  assignedPort: number;
  preferredOccupied: boolean;
  occupiedBy: PortOwnerInfo | null;
  ready: boolean;
}

export interface PortPrepareReport {
  bindIp: string;
  allReady: boolean;
  items: PortCheckItem[];
}

export interface TroubleshootHint {
  code: string;
  title: string;
  cause: string;
  suggestions: string[];
  quickAction: string | null;
  quickActionLabel: string | null;
}

export interface DiagnosticCheckItem {
  id: string;
  title: string;
  status: 'ok' | 'warn' | 'error';
  detail: string;
  action: string | null;
  actionLabel: string | null;
}

export interface DiagnosticReport {
  checkedAt: number;
  hostLanIp: string | null;
  portReport: PortPrepareReport;
  checks: DiagnosticCheckItem[];
  lastFailure: TroubleshootHint | null;
}

export interface MirrorPreset {
  id: string;
  name: string;
  prefix: string;
  description: string;
}

export interface AppMetaInfo {
  appName: string;
  version: string;
  embeddedTvVersion: string;
  embeddedTvVersionCode: number;
  author: string;
  license: string;
  githubRepoUrl: string;
  githubAuthorUrl: string;
  githubReleasesUrl: string;
  githubIssuesUrl: string;
  mirrorPrefix: string;
  mirrorPresets: MirrorPreset[];
}

export interface UpdateCheckResult {
  currentVersion: string;
  latestVersion: string;
  hasUpdate: boolean;
  releaseName: string;
  releaseNotes: string;
  releaseUrl: string;
  publishedAt: string | null;
  assetName: string | null;
  assetSize: number | null;
  downloadUrl: string | null;
  expectedSha256: string | null;
  sha256SumsUrl: string | null;
  mirrorPrefix: string;
}

export interface UpdateProgressEvent {
  stage: 'downloading' | 'verifying' | 'extracting' | 'restarting' | string;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  message: string;
}

export const DEFAULT_SNAPSHOT: AppStateSnapshot = {
  version: '0.3.2',
  hostLanIp: null,
  firewallAllowed: true,
  devices: [],
  selectedDeviceId: null,
  castMode: 'idle',
  privacyMasked: false,
  audioMode: 'tv-only',
  isolateAppAudio: true,
  quality: 'presentation',
  latencyMs: null,
  bitrateMbps: null,
  fps: null,
  audioHealthy: true,
  activeSourceTitle: null,
  encoderName: null,
  audioRouteDetail: null,
  webReceiverUrl: null,
  webViewers: 0,
};

/** 判断是否处于 Tauri 原生桌面运行时内 */
export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export const api = {
  getStateSnapshot: () => invoke<AppStateSnapshot>('get_state_snapshot'),
  listLanNics: () => invoke<LocalInterface[]>('list_lan_nics'),
  setPreferredLanIp: (ip: string | null) =>
    invoke<string | null>('set_preferred_lan_ip', { ip }),
  scanDevices: () => invoke<TvDevice[]>('scan_devices'),
  addManualIp: (ip: string) => invoke<TvDevice>('add_manual_ip', { ip }),
  removeDevice: (deviceId: string) => invoke<TvDevice[]>('remove_device', { deviceId }),
  selectDevice: (deviceId: string) => invoke<void>('select_device', { deviceId }),
  setPreferences: (prefs: {
    audioMode?: AudioRouteMode;
    isolateAppAudio?: boolean;
    quality?: QualityPreset;
  }) => invoke<void>('set_preferences', prefs),

  // Phase 1/3：本地影片原画直推与大文件硬件兼容转码（自动择优 HeyoSync TV Media3 或免装 DLNA）
  getFfmpegCapabilities: () => invoke<FfmpegCapabilities>('get_ffmpeg_capabilities'),
  pushLocalMedia: (
    deviceId: string,
    videoPath: string,
    subtitlePath?: string | null,
    pin?: string | null,
    transcodeMode?: MediaTranscodeMode,
    startSec?: number,
    audioIndex?: number,
  ) =>
    invoke<MediaSessionDto>('push_local_media', {
      deviceId,
      videoPath,
      subtitlePath: subtitlePath ?? null,
      pin: pin ?? null,
      transcodeMode: transcodeMode ?? 'auto',
      startSec: startSec ?? 0,
      audioIndex: audioIndex ?? 0,
    }),
  getActiveMedia: () => invoke<MediaSessionDto | null>('get_active_media'),
  controlMedia: (
    action: 'play' | 'pause' | 'seek' | 'volume' | 'stop' | 'speed' | 'audio_track' | 'sub_track',
    value?: number,
    textValue?: string,
  ) =>
    invoke<void>('control_media', {
      req: { action, value: value ?? null, textValue: textValue ?? null },
    }),
  getMediaPosition: () => invoke<DlnaPositionInfo>('get_media_position'),

  // Phase 2/3：实时画面捕获、硬件编码、双层防回声与三通道（HeyoSync TV / 网页极速 / DLNA-TS）
  listCaptureSources: () => invoke<CaptureSourceInfo[]>('list_capture_sources'),
  startLiveCast: (req: {
    sourceId: string;
    transport: LiveTransportMode;
    deviceId?: string | null;
    pseudoContentLength?: boolean;
    pin?: string | null;
  }) => invoke<LiveSessionDto>('start_live_cast', { req }),
  getActiveLive: () => invoke<LiveSessionDto | null>('get_active_live'),
  togglePrivacyMask: (masked: boolean) =>
    invoke<boolean>('toggle_privacy_mask', { masked }),
  rotateWebToken: () => invoke<LiveSessionDto>('rotate_web_token'),

  // Phase 3：纯 Rust 新老全协议 ADB 远程装端与一键拉起
  getEmbeddedApkInfo: () => invoke<EmbeddedApkInfo>('get_embedded_apk_info'),
  probeAdbPort: (ip: string, port?: number) =>
    invoke<AdbProbeResult>('probe_adb_port', { ip, port: port ?? 5555 }),
  adbDeployTv: (req: {
    mode: '5555' | 'tls';
    ip: string;
    port: number;
    pairPort?: number | null;
    pairCode?: string | null;
  }) => invoke<DeployResult>('adb_deploy_tv', { req }),

  stopSession: () => invoke<void>('stop_session'),
  cancelPinPairing: () => invoke<void>('cancel_pin_pairing'),
  checkAndFixFirewall: (apply: boolean) =>
    invoke<FirewallStatus>('check_and_fix_firewall', { apply }),
  recoverSystemAudio: () => invoke<string>('recover_system_audio'),

  // Phase 4：投屏失败排查、端口预准备与脱敏诊断报告
  preparePorts: () => invoke<PortPrepareReport>('prepare_ports'),
  runCastDiagnostics: () => invoke<DiagnosticReport>('run_cast_diagnostics'),
  exportDiagnosticBundle: () => invoke<string>('export_diagnostic_bundle'),

  // Phase 5：作者与 GitHub 页面信息 + 在线更新 + 多语言同步
  getAppMeta: () => invoke<AppMetaInfo>('get_app_meta'),
  setUpdateMirror: (prefix: string) => invoke<string>('set_update_mirror', { prefix }),
  checkForUpdates: (autoMode = false) =>
    invoke<UpdateCheckResult | null>('check_for_updates', { autoMode }),
  downloadAndInstallUpdate: (mirrorOverride?: string | null) =>
    invoke<void>('download_and_install_update', {
      mirrorOverride: mirrorOverride ?? null,
    }),
  openExternalUrl: (url: string) => invoke<void>('open_external_url', { url }),
  getAppLanguage: () => invoke<string | null>('get_app_language'),
  setAppLanguage: (lang: string, persist = true) =>
    invoke<string>('set_app_language', { lang, persist }),

  onStatePatch: (cb: (snap: AppStateSnapshot) => void): Promise<UnlistenFn> =>
    listen<AppStateSnapshot>('heyosync://state-patch', (e) => cb(e.payload)),
  onLivePreview: (cb: (dataUrl: string) => void): Promise<UnlistenFn> =>
    listen<string>('heyosync://live-preview', (e) => cb(e.payload)),
  onAdbProgress: (cb: (p: DeployProgress) => void): Promise<UnlistenFn> =>
    listen<DeployProgress>('heyosync://adb-progress', (e) => cb(e.payload)),
  onPinApproved: (
    cb: (p: { approved: boolean; message?: string }) => void,
  ): Promise<UnlistenFn> =>
    listen<{ approved: boolean; message?: string }>('heyosync://pin-approved', (e) =>
      cb(e.payload),
    ),
  onUpdateProgress: (cb: (p: UpdateProgressEvent) => void): Promise<UnlistenFn> =>
    listen<UpdateProgressEvent>('heyosync://update-progress', (e) => cb(e.payload)),
  onOpenAbout: (cb: () => void): Promise<UnlistenFn> =>
    listen('heyosync://open-about', () => cb()),
  onTvSessionEnded: (cb: (reason: string) => void): Promise<UnlistenFn> =>
    listen<string>('heyosync://tv-session-ended', (e) => cb(e.payload)),
};

/** 格式化秒数为 HH:MM:SS 或 MM:SS */
export function formatDuration(sec: number): string {
  const safe = Math.max(0, Math.floor(Number.isFinite(sec) ? sec : 0));
  const h = Math.floor(safe / 3600);
  const m = Math.floor((safe % 3600) / 60);
  const s = safe % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  return h > 0 ? `${pad(h)}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
}

/** 格式化文件体积 */
export function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${bytes} B`;
}
