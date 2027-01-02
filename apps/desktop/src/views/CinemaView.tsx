import { useEffect, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import {
  api,
  formatBytes,
  formatDuration,
  isTauriRuntime,
  type DlnaPositionInfo,
  type FfmpegCapabilities,
  type MediaSessionDto,
  type MediaTranscodeMode,
  type TvDevice,
} from '../types/ipc';

interface CinemaViewProps {
  selectedDevice: TvDevice | null;
  activeMedia: MediaSessionDto | null;
  preferredMode: MediaTranscodeMode;
  onPreferredModeChange: (mode: MediaTranscodeMode) => void;
  customSub: string | null;
  onCustomSubChange: (path: string | null) => void;
  dragHover: boolean;
  pushing: boolean;
  firewallAllowed: boolean;
  fixingFirewall: boolean;
  onFixFirewall: () => Promise<boolean>;
  onOpenDiagnostics: () => void;
  onBack: () => void;
  onPushFile: (
    videoPath: string,
    subtitlePath?: string | null,
    pin?: string | null,
    transcodeMode?: MediaTranscodeMode,
    startSec?: number,
    audioIndex?: number,
  ) => Promise<boolean>;
  onStopMedia: () => Promise<void>;
  onOpenAdb: () => void;
  onToast: (msg: string, isErr?: boolean) => void;
}

const VIDEO_EXTS = ['mp4', 'mkv', 'mov', 'avi', 'ts', 'm2ts', 'webm', 'flv', 'wmv', 'm4v'];
const SUB_EXTS = ['srt', 'ass', 'ssa', 'vtt'];
const SPEEDS = [1, 1.25, 1.5, 2, 0.75];

const INITIAL_POS: DlnaPositionInfo = {
  relTimeSec: 0,
  durationSec: 0,
  transportState: 'BUFFERING',
  volume: 50,
  bufferedPct: 0,
  playerError: null,
  speedMbs: 0,
  totalSentBytes: 0,
  activeStreams: 0,
  transcodeMode: 'auto',
  selectedAudioIndex: 0,
};

export function CinemaView({
  selectedDevice,
  activeMedia,
  preferredMode,
  onPreferredModeChange,
  customSub,
  onCustomSubChange,
  dragHover,
  pushing,
  firewallAllowed,
  fixingFirewall,
  onFixFirewall,
  onOpenDiagnostics,
  onBack,
  onPushFile,
  onStopMedia,
  onOpenAdb,
  onToast,
}: CinemaViewProps) {
  const { bi } = useI18n();
  const rootRef = useRef<HTMLElement>(null);
  const [pos, setPos] = useState<DlnaPositionInfo>(INITIAL_POS);
  const [seekingVal, setSeekingVal] = useState<number | null>(null);
  const [volVal, setVolVal] = useState<number>(50);
  const volDraggingRef = useRef(false);
  const [controlling, setControlling] = useState(false);
  const [ffmpegCaps, setFfmpegCaps] = useState<FfmpegCapabilities | null>(null);
  const [audioIdx, setAudioIdx] = useState(0);
  const [subIdx, setSubIdx] = useState<number>(-1);
  const [speedIdx, setSpeedIdx] = useState<number>(0);
  const [resumeDismissed, setResumeDismissed] = useState(false);
  const [outdatedDismissed, setOutdatedDismissed] = useState(false);
  const subSyncedRef = useRef(false);
  const subHoldUntilRef = useRef(0);
  // 自动无感梯次降级自愈状态机记录：绑定单个 videoPath，记录已试模式并标记是否由智能自动触发，绝不死循环
  const autoFallbackRef = useRef<{
    path: string;
    autoChainActive: boolean;
    tried: Set<MediaTranscodeMode>;
    pending: boolean;
  }>({
    path: '',
    autoChainActive: false,
    tried: new Set(),
    pending: false,
  });

  useEffect(() => {
    if (!rootRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.from(rootRef.current, {
        y: 10,
        duration: 0.24,
        ease: 'power3.out',
        clearProps: 'transform',
      });
    }, rootRef);
    return () => ctx.revert();
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    api
      .getFfmpegCapabilities()
      .then((c) => setFfmpegCaps(c))
      .catch(() => {});
  }, []);

  useEffect(() => {
    if (activeMedia) {
      if (autoFallbackRef.current.path !== activeMedia.videoPath) {
        autoFallbackRef.current = {
          path: activeMedia.videoPath,
          autoChainActive: activeMedia.requestedMode === 'auto',
          tried: new Set([activeMedia.transcodeMode]),
          pending: false,
        };
      } else {
        autoFallbackRef.current.tried.add(activeMedia.transcodeMode);
        autoFallbackRef.current.pending = false;
        if (activeMedia.requestedMode === 'auto') {
          autoFallbackRef.current.autoChainActive = true;
        }
      }
      // 重置旧会话残留的报错快照，避免新会话首帧轮询前误读上一次 playerError
      setPos({
        ...INITIAL_POS,
        durationSec: activeMedia.durationSec,
        transcodeMode: activeMedia.transcodeMode,
        selectedAudioIndex: activeMedia.selectedAudioIndex,
      });
      // 回显实际生效模式（若处于自动降级链中则反映当前降级档位，否则对智能自动保持 auto 高亮）
      const syncedMode =
        activeMedia.requestedMode === 'auto' ? 'auto' : activeMedia.transcodeMode;
      onPreferredModeChange(syncedMode);
      setAudioIdx(activeMedia.selectedAudioIndex);
      setSubIdx((activeMedia.subtitleTracks?.length ?? 0) > 0 ? 0 : -1);
      setSpeedIdx(0);
      setResumeDismissed(false);
      subSyncedRef.current = false;
      subHoldUntilRef.current = 0;
    } else {
      autoFallbackRef.current = {
        path: '',
        autoChainActive: false,
        tried: new Set(),
        pending: false,
      };
      setPos(INITIAL_POS);
    }
  }, [activeMedia, onPreferredModeChange]);

  useEffect(() => {
    if (!activeMedia || !isTauriRuntime()) return;
    let alive = true;
    const poll = async () => {
      try {
        const info = await api.getMediaPosition();
        if (!alive) return;
        setPos(info);
        if (info.volume !== null && !volDraggingRef.current) setVolVal(info.volume);
        // 2.2s 手动切换保护窗内跳过旧遥测覆写；窗外无条件同步电视真实选中态（完整接受 -1 关闭字幕！）
        if (
          info.tvSubTracks &&
          info.tvSubTracks.length > 0 &&
          Date.now() >= subHoldUntilRef.current
        ) {
          const selPos = info.tvSubTracks.findIndex((t) => t.selected);
          const ready = !info.transportState.toUpperCase().includes('BUFFER');
          if (subSyncedRef.current || ready || selPos !== -1) {
            subSyncedRef.current = true;
            setSubIdx(selPos);
          }
        }
      } catch {
        // 忽略单次轮询抖动
      }
    };
    void poll();
    const timer = window.setInterval(poll, 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [activeMedia]);

  const handlePickVideo = async () => {
    if (!isTauriRuntime()) {
      onToast(bi('请在桌面端应用内选择本地视频文件', 'Please pick a local movie file inside the desktop app'), true);
      return;
    }
    try {
      const picked = await open({
        title: bi('选择要推送到电视的本地视频', 'Select Local Movie to Push to TV'),
        multiple: false,
        filters: [{ name: bi('视频文件', 'Video Files'), extensions: VIDEO_EXTS }],
      });
      if (typeof picked === 'string' && picked.length > 0) {
        const subToUse = customSub;
        onCustomSubChange(null);
        await onPushFile(picked, subToUse, null, preferredMode, 0, 0);
      }
    } catch (err) {
      onToast(bi(`打开文件选择器失败：${String(err)}`, `Failed to open file picker: ${String(err)}`), true);
    }
  };

  const handlePickSubtitle = async () => {
    if (customSub) {
      onCustomSubChange(null);
      onToast(bi('已清除手动字幕，恢复自动匹配同名文件', 'Cleared manual subtitle; restored auto-matching'));
      return;
    }
    if (!isTauriRuntime()) return;
    try {
      const picked = await open({
        title: bi('选择外挂字幕（可选）', 'Select External Subtitle (Optional)'),
        multiple: false,
        filters: [{ name: bi('字幕文件', 'Subtitles'), extensions: SUB_EXTS }],
      });
      if (typeof picked === 'string' && picked.length > 0) {
        onCustomSubChange(picked);
        onToast(bi('已附挂外挂字幕（自动防 GBK 乱码），选片时生效', 'Subtitle attached (auto UTF-8 WebVTT)'));
      }
    } catch (err) {
      onToast(bi(`选择字幕失败：${String(err)}`, `Failed to select subtitle: ${String(err)}`), true);
    }
  };

  const handleSwitchMode = async (nextMode: MediaTranscodeMode) => {
    if (nextMode !== 'direct' && nextMode !== 'auto' && ffmpegCaps && !ffmpegCaps.available) {
      onToast(
        bi('本机未安装 ffmpeg，无法开启兼容转码（请使用自动或原画）', 'FFmpeg not found; use Auto or Direct'),
        true,
      );
      return;
    }
    const prevMode = preferredMode;
    // 用户手动切模式时更新自动降级链状态
    autoFallbackRef.current.autoChainActive = nextMode === 'auto';
    if (nextMode === 'auto') {
      autoFallbackRef.current.tried = new Set();
    }
    onPreferredModeChange(nextMode);
    if (activeMedia && !pushing) {
      const curEffective =
        activeMedia.requestedMode === 'auto' ? 'auto' : activeMedia.transcodeMode;
      if (curEffective === nextMode) return;
      const resumeSec = Math.max(0, pos.relTimeSec);
      const ok = await onPushFile(
        activeMedia.videoPath,
        activeMedia.subtitlePath,
        null,
        nextMode,
        resumeSec,
        audioIdx,
      );
      if (!ok) {
        onPreferredModeChange(prevMode);
      }
    }
  };

  const handleFixFirewallAndReplay = async () => {
    const ok = await onFixFirewall();
    if (ok && activeMedia && !pushing) {
      const replayMode: MediaTranscodeMode =
        activeMedia.requestedMode === 'auto' ? 'auto' : activeMedia.transcodeMode;
      await onPushFile(
        activeMedia.videoPath,
        activeMedia.subtitlePath,
        null,
        replayMode,
        Math.max(0, pos.relTimeSec),
        audioIdx,
      );
    }
  };

  const handleRetryCurrentPush = async () => {
    if (!activeMedia || pushing) return;
    const replayMode: MediaTranscodeMode =
      activeMedia.requestedMode === 'auto' ? 'auto' : activeMedia.transcodeMode;
    await onPushFile(
      activeMedia.videoPath,
      activeMedia.subtitlePath,
      null,
      replayMode,
      Math.max(0, pos.relTimeSec),
      audioIdx,
    );
  };

  const runControl = async (
    action: 'play' | 'pause' | 'seek' | 'volume' | 'audio_track' | 'sub_track' | 'speed',
    value?: number,
    textValue?: string,
  ): Promise<boolean> => {
    if (controlling) return false;
    setControlling(true);
    try {
      await api.controlMedia(action, value, textValue);
      if (action === 'play') setPos((p) => ({ ...p, transportState: 'PLAYING' }));
      if (action === 'pause') setPos((p) => ({ ...p, transportState: 'PAUSED' }));
      if (action === 'seek' && value !== undefined) setPos((p) => ({ ...p, relTimeSec: value }));
      if (action === 'audio_track' && value !== undefined) {
        setAudioIdx(value);
        // VodHls / LegacyTs 切音轨会重建电视 ExoPlayer，重置倍速显示为 1x 并等待遥测回传真实字幕态
        if (activeMedia?.streamProtocol !== 'http-range') {
          setSpeedIdx(0);
          subSyncedRef.current = false;
          subHoldUntilRef.current = 0;
        }
      }
      return true;
    } catch (err) {
      onToast(String(err), true);
      return false;
    } finally {
      setControlling(false);
    }
  };

  const handleCycleAudioTrack = async () => {
    if (!activeMedia || activeMedia.audioTracks.length <= 1) return;
    const nextIdx = (audioIdx + 1) % activeMedia.audioTracks.length;
    const ok = await runControl('audio_track', nextIdx);
    if (!ok) return;
    const label = activeMedia.audioTracks[nextIdx]?.label ?? bi(`音轨 ${nextIdx + 1}`, `Track ${nextIdx + 1}`);
    onToast(bi(`已切换音轨：${label}`, `Switched audio track: ${label}`));
  };

  const subtitleTracks =
    pos.tvSubTracks && pos.tvSubTracks.length > 0
      ? pos.tvSubTracks
      : (activeMedia?.subtitleTracks ?? []);
  const handleCycleSubtitle = async () => {
    if (!activeMedia || subtitleTracks.length === 0) return;
    const nextPos = subIdx === -1 ? 0 : subIdx + 1 >= subtitleTracks.length ? -1 : subIdx + 1;
    const targetTrack = nextPos >= 0 ? subtitleTracks[nextPos] : null;
    const ok = await runControl('sub_track', undefined, String(targetTrack ? targetTrack.index : -1));
    if (!ok) return;
    subSyncedRef.current = true;
    subHoldUntilRef.current = Date.now() + 2200;
    setSubIdx(nextPos);
    onToast(
      targetTrack
        ? bi(`已切换字幕：${targetTrack.label}`, `Subtitle: ${targetTrack.label}`)
        : bi('已关闭字幕', 'Subtitles off'),
    );
  };

  const handleCycleSpeed = async () => {
    const next = (speedIdx + 1) % SPEEDS.length;
    const spd = SPEEDS[next];
    const ok = await runControl('speed', undefined, String(spd));
    if (!ok) return;
    setSpeedIdx(next);
    onToast(bi(`播放倍速：${spd}x`, `Playback speed: ${spd}x`));
  };

  const upperState = pos.transportState.toUpperCase();
  const isPaused = upperState.includes('PAUSE');
  const isBuffering = upperState.includes('BUFFER') || upperState.includes('TRANSITION');
  const isErr = upperState === 'ERROR' || Boolean(pos.playerError);
  const displaySec = seekingVal ?? pos.relTimeSec;
  const maxSec = Math.max(pos.durationSec, activeMedia?.durationSec ?? 0, displaySec, 1);

  const canPlay = Boolean(
    selectedDevice &&
      (selectedDevice.appOnline || selectedDevice.hasTvApp || selectedDevice.dlnaAvTransport),
  );
  const canTranscode = ffmpegCaps ? ffmpegCaps.available : true;

  const currentTrack = activeMedia?.audioTracks[audioIdx] ?? null;
  const currentSub = subIdx >= 0 ? subtitleTracks[subIdx] ?? null : null;
  const stateChipText = isErr
    ? bi('播放受阻', 'Playback Error')
    : isBuffering
      ? pos.bufferedPct > 0
        ? bi(`缓冲 ${pos.bufferedPct}%`, `Buffering ${pos.bufferedPct}%`)
        : bi('缓冲中…', 'Buffering…')
      : isPaused
        ? bi('已暂停', 'Paused')
        : bi('播放中', 'Playing');

  const tvLegacyBeforeHls =
    activeMedia?.tvVersionCode !== undefined &&
    activeMedia?.tvVersionCode !== null &&
    activeMedia.tvVersionCode < 9;
  const tvOutdated =
    activeMedia?.tvVersionCode !== undefined &&
    activeMedia?.tvVersionCode !== null &&
    activeMedia.tvVersionCode < 10;

  const tvCannot4k = Boolean(
    tvLegacyBeforeHls ||
      (activeMedia &&
        activeMedia.requestedMode === 'compat-4k' &&
        activeMedia.transcodeMode === 'compat-1080p'),
  );
  const compatBtnMode: MediaTranscodeMode =
    ffmpegCaps?.hevcEncoder && selectedDevice?.appOnline && !tvCannot4k
      ? 'compat-4k'
      : 'compat-1080p';
  const compatActive = preferredMode === 'compat-4k' || preferredMode === 'compat-1080p';
  const activeCompatEffective =
    activeMedia?.transcodeMode === 'compat-4k' || activeMedia?.transcodeMode === 'compat-1080p'
      ? activeMedia.transcodeMode
      : preferredMode;

  // 智能自动模式下的无感梯次降级自愈引擎：
  // 遇到真实解码/音轨不支持时自动按 direct → audio-compat → compat-4k → compat-1080p 阶梯续播；
  // 遇到 network_blocked（防火墙拦截 / 0 请求）绝不盲目降级转码！
  useEffect(() => {
    if (!activeMedia || !pos.playerError || pushing || !canTranscode) return;
    const state = autoFallbackRef.current;
    if (!state.autoChainActive || state.pending || state.path !== activeMedia.videoPath) {
      return;
    }
    const code = pos.playerErrorCode ?? 'other';
    if (code === 'network_blocked') {
      return;
    }
    const curMode = activeMedia.transcodeMode;
    state.tried.add(curMode);

    let nextMode: MediaTranscodeMode | null = null;
    if (code === 'audio_unsupported' && curMode === 'direct' && !state.tried.has('audio-compat')) {
      nextMode = 'audio-compat';
    } else if (
      code === 'audio_unsupported' ||
      code === 'video_or_container_unsupported' ||
      (code === 'other' && curMode === 'direct')
    ) {
      if (
        (curMode === 'direct' || curMode === 'audio-compat') &&
        compatBtnMode === 'compat-4k' &&
        !state.tried.has('compat-4k')
      ) {
        nextMode = 'compat-4k';
      } else if (!state.tried.has('compat-1080p')) {
        nextMode = 'compat-1080p';
      }
    } else if (
      code === 'transcode_failed' &&
      curMode === 'compat-4k' &&
      !state.tried.has('compat-1080p')
    ) {
      nextMode = 'compat-1080p';
    }

    if (!nextMode) return;
    state.tried.add(nextMode);
    state.pending = true;
    const resumeSec = Math.max(0, pos.relTimeSec);
    const modeLabel =
      nextMode === 'audio-compat'
        ? bi('无损视频 + 音频兼容流', 'Lossless Video + AAC Audio')
        : nextMode === 'compat-4k'
          ? bi('4K GPU 兼容流', '4K GPU Stream')
          : bi('1080p 兼容流', '1080p Compatible Stream');
    onToast(
      bi(
        `电视硬解受阻，正在自动切换至「${modeLabel}」无缝续播…`,
        `TV decode blocked — auto-switching to ${modeLabel}…`,
      ),
    );
    void onPushFile(
      activeMedia.videoPath,
      activeMedia.subtitlePath,
      null,
      nextMode,
      resumeSec,
      audioIdx,
    ).finally(() => {
      autoFallbackRef.current.pending = false;
    });
  }, [
    activeMedia,
    audioIdx,
    bi,
    canTranscode,
    compatBtnMode,
    onPushFile,
    onToast,
    pos.playerError,
    pos.playerErrorCode,
    pos.relTimeSec,
    pushing,
  ]);

  const commitSeek = () => {
    if (seekingVal !== null) {
      const target = seekingVal;
      setSeekingVal(null);
      void runControl('seek', target);
    }
  };

  const commitVolume = () => {
    if (volDraggingRef.current) {
      volDraggingRef.current = false;
      void runControl('volume', volVal);
    }
  };

  const isFirewallUnallowedNow =
    !firewallAllowed ||
    (activeMedia?.firewallAllowed === false && pos.firewallAllowed === false);
  const showFirewallPrewarnBanner = Boolean(
    activeMedia &&
      !pos.playerError &&
      isFirewallUnallowedNow &&
      (pos.requestCount ?? 0) === 0,
  );
  const showResumeBanner =
    Boolean(activeMedia?.resumeSec) && !resumeDismissed && pos.relTimeSec < 15 && !isErr;

  // 所有模式遇电视 playerError 均展示精准报错与自愈操作台；原画模式下若建议兼容则显示提示
  const showErrorBanner = Boolean(activeMedia && pos.playerError);
  const showOutdatedBanner = Boolean(tvOutdated && !outdatedDismissed);
  const showCompatRecommend = Boolean(
    activeMedia &&
      !pos.playerError &&
      activeMedia.transcodeMode === 'direct' &&
      activeMedia.recommendCompat &&
      (isBuffering || pos.relTimeSec === 0),
  );
  // 单槽位互斥横幅优先级（彻底杜绝 800×468 / 680×420 小窗多横幅把播控栏挤出视口裁切）
  const activeBanner: 'error' | 'firewall' | 'resume' | 'outdated' | 'compat' | null =
    showErrorBanner
      ? 'error'
      : showFirewallPrewarnBanner
        ? 'firewall'
        : showResumeBanner
          ? 'resume'
          : showOutdatedBanner
            ? 'outdated'
            : showCompatRecommend
              ? 'compat'
              : null;

  const liveEncoderLabel = pos.encoderLabel || activeMedia?.encoderLabel || '';

  return (
    <section className="substage" ref={rootRef}>
      <div className="sub-head">
        <button type="button" className="back-btn" onClick={onBack}>
          <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2">
            <path d="M10 3.5L5.5 8 10 12.5" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
          {bi('返回', 'Back')}
        </button>

        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {!activeMedia && (
            <button
              type="button"
              className="mode-kicker"
              onClick={() => void handlePickSubtitle()}
              data-tip={
                customSub
                  ? bi('点击清除手动字幕', 'Clear manual subtitle')
                  : bi('自动匹配同名 .srt/.ass/.vtt 并防 GBK 乱码；也可手动指定', 'Auto-matches .srt/.ass/.vtt (UTF-8/GBK safe)')
              }
            >
              {customSub ? bi('已附挂字幕 ✕', 'Subtitle ✕') : bi('+ 字幕', '+ Subtitle')}
            </button>
          )}
          <div className="dock">
            <button
              type="button"
              className={`dock-btn${preferredMode === 'auto' ? ' active' : ''}`}
              disabled={pushing}
              onClick={() => void handleSwitchMode('auto')}
              data-tip={bi(
                '推荐：结合电视硬解画像自动择优（原画直推 / 无损视频+转音频 / 4K HEVC / 1080p fMP4 HLS）',
                'Recommended: auto-picks Direct Play, Lossless Video+Audio, 4K HEVC or 1080p fMP4 HLS',
              )}
            >
              {bi('智能自动', 'Auto')}
            </button>
            <button
              type="button"
              className={`dock-btn${preferredMode === 'direct' ? ' active' : ''}`}
              disabled={pushing}
              onClick={() => void handleSwitchMode('direct')}
              data-tip={bi('强制零转码原画直推（0 CPU/GPU 占用）', 'Force zero-transcode Direct Play')}
            >
              {bi('原画', 'Direct')}
            </button>
            <button
              type="button"
              className={`dock-btn${preferredMode === 'audio-compat' ? ' active' : ''}`}
              disabled={pushing || !canTranscode}
              onClick={() => void handleSwitchMode('audio-compat')}
              data-tip={bi('视频 0 损耗直通，仅将 TrueHD/DTS 转为 320k AAC（fMP4 HLS 秒跳+字幕）', 'Video copy + 320k AAC (fMP4 HLS + subtitles)')}
            >
              {bi('仅转音频', 'Audio')}
            </button>
            <button
              type="button"
              className={`dock-btn${compatActive ? ' active' : ''}`}
              disabled={pushing || !canTranscode}
              onClick={() =>
                void handleSwitchMode(
                  preferredMode === 'compat-4k' ? 'compat-1080p' : compatBtnMode,
                )
              }
              data-tip={bi(
                ffmpegCaps?.vulkanLibplacebo
                  ? 'GPU 兼容压码（Vulkan HDR→SDR 映射 + fMP4 HLS 点播秒跳，再点可切 1080p）'
                  : 'GPU 兼容压码（4K HEVC / 1080p H.264 + fMP4 HLS 点播秒跳）',
                'GPU Transcode with fMP4 HLS instant seek & HDR tone mapping (click again to toggle 1080p)',
              )}
            >
              {activeCompatEffective === 'compat-4k'
                ? bi('4K 压码', '4K GPU')
                : activeCompatEffective === 'compat-1080p'
                  ? bi('1080p 兼容', '1080p')
                  : bi('兼容转码', 'Compat')}
            </button>
          </div>
        </div>
      </div>

      {activeMedia ? (
        <div className="cinema-drop solid">
          <div className="cinema-player">
            <div className="cinema-meta">
              <div style={{ minWidth: 0 }}>
                <div className="cinema-title" title={activeMedia.title}>
                  {activeMedia.title}
                </div>
                <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 3 }} className="num">
                  {formatBytes(activeMedia.sizeBytes)}
                  {activeMedia.videoSummary ? ` · ${activeMedia.videoSummary}` : ''}
                  {' · '}
                  <span style={{ color: isErr ? 'var(--danger)' : isBuffering ? 'var(--warn)' : 'var(--ok)', fontWeight: 600 }}>
                    {stateChipText}
                  </span>
                  {pos.speedMbs > 0 ? ` · ${pos.speedMbs.toFixed(1)} MB/s` : ''}
                  {subtitleTracks.length > 0 ? bi(` · ${subtitleTracks.length} 字幕`, ` · ${subtitleTracks.length} Sub`) : ''}
                </div>
              </div>
              <button
                type="button"
                className="mode-kicker"
                onClick={handlePickVideo}
                disabled={pushing}
                data-tip={bi('换播另一部影片（自动保存当前断点并回收旧进程）', 'Switch movie (auto-saves resume point)')}
              >
                {bi('换片', 'Change')}
              </button>
            </div>

            {activeBanner === 'error' && pos.playerError && (
              <div className="cinema-hint-bar err">
                <span className="cinema-hint-text" title={pos.playerError}>
                  {pos.playerError}
                </span>
                <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                  {pos.playerErrorCode === 'network_blocked' ? (
                    isFirewallUnallowedNow ? (
                      <button
                        type="button"
                        className="diag-mini-btn"
                        disabled={fixingFirewall || pushing}
                        onClick={() => void handleFixFirewallAndReplay()}
                      >
                        {fixingFirewall || pushing
                          ? bi('放行重推中…', 'Allowing & Replaying…')
                          : bi('一键放行并重播', 'Allow Firewall & Replay')}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="diag-mini-btn"
                        disabled={pushing}
                        onClick={() => void handleRetryCurrentPush()}
                      >
                        {pushing ? bi('重推中…', 'Retrying…') : bi('重推重试', 'Retry')}
                      </button>
                    )
                  ) : pos.playerErrorCode === 'transcode_failed' ||
                    activeMedia.transcodeMode === 'compat-1080p' ? (
                    activeMedia.transcodeMode !== 'direct' ? (
                      <button
                        type="button"
                        className="diag-mini-btn"
                        disabled={pushing}
                        onClick={() => void handleSwitchMode('direct')}
                      >
                        {pushing ? bi('切换中…', 'Switching…') : bi('试播原画', 'Try Direct')}
                      </button>
                    ) : null
                  ) : canTranscode ? (
                    <button
                      type="button"
                      className="diag-mini-btn"
                      disabled={pushing}
                      onClick={() =>
                        void handleSwitchMode(
                          activeMedia.transcodeMode === 'direct' &&
                            (pos.playerErrorCode === 'audio_unsupported' ||
                              /音轨|audio/i.test(pos.playerError ?? ''))
                            ? 'audio-compat'
                            : 'compat-1080p',
                        )
                      }
                    >
                      {pushing
                        ? bi('切换中…', 'Switching…')
                        : activeMedia.transcodeMode === 'direct' &&
                            (pos.playerErrorCode === 'audio_unsupported' ||
                              /音轨|audio/i.test(pos.playerError ?? ''))
                          ? bi('仅转音频', 'Audio Compat')
                          : bi('降级 1080p', 'Use 1080p')}
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="mode-kicker"
                    onClick={onOpenDiagnostics}
                  >
                    {bi('排查', 'Diagnose')}
                  </button>
                </div>
              </div>
            )}

            {activeBanner === 'firewall' && (
              <div className="cinema-hint-bar err">
                <span className="cinema-hint-text">
                  {bi(
                    '当前目录程序尚未放行 Windows 防火墙，电视入站拉取视频流可能被拦截',
                    'Current executable is not allowed in Windows Firewall; TV pull stream may be blocked',
                  )}
                </span>
                <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                  <button
                    type="button"
                    className="diag-mini-btn"
                    disabled={fixingFirewall || pushing}
                    onClick={() => void handleFixFirewallAndReplay()}
                  >
                    {fixingFirewall || pushing
                      ? bi('放行重推中…', 'Allowing…')
                      : bi('一键放行并重播', 'Allow & Replay')}
                  </button>
                  <button
                    type="button"
                    className="mode-kicker"
                    onClick={onOpenDiagnostics}
                  >
                    {bi('排查', 'Diagnose')}
                  </button>
                </div>
              </div>
            )}

            {activeBanner === 'resume' && activeMedia.resumeSec && (
              <div className="cinema-hint-bar">
                <span className="cinema-hint-text">
                  {bi(
                    `上次观看到 ${formatDuration(activeMedia.resumeSec)}，是否直接续播？`,
                    `Previously watched to ${formatDuration(activeMedia.resumeSec)}. Resume?`,
                  )}
                </span>
                <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                  <button
                    type="button"
                    className="diag-mini-btn"
                    onClick={() => {
                      const sec = activeMedia.resumeSec ?? 0;
                      setResumeDismissed(true);
                      void runControl('seek', sec);
                    }}
                  >
                    {bi('继续播放', 'Resume')}
                  </button>
                  <button
                    type="button"
                    className="mode-kicker"
                    onClick={() => setResumeDismissed(true)}
                  >
                    {bi('忽略', 'Dismiss')}
                  </button>
                </div>
              </div>
            )}

            {activeBanner === 'outdated' && (
              <div className="cinema-hint-bar">
                <span className="cinema-hint-text">
                  {bi(
                    '电视端有新版 v0.1.9：一键升级解锁 4K 原生超清点播直推、5s 极速连通检测与精准故障细分',
                    'Upgrade TV app to v0.1.9 for native 4K VOD Direct Play, fast 5s probe & precise diagnostics',
                  )}
                </span>
                <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                  <button type="button" className="diag-mini-btn" onClick={onOpenAdb}>
                    {bi('一键升级', 'Upgrade')}
                  </button>
                  <button
                    type="button"
                    className="mode-kicker"
                    onClick={() => setOutdatedDismissed(true)}
                  >
                    {bi('忽略', 'Dismiss')}
                  </button>
                </div>
              </div>
            )}

            {activeBanner === 'compat' && (
              <div className="cinema-hint-bar">
                <span className="cinema-hint-text" title={activeMedia.recommendReason ?? ''}>
                  {activeMedia.recommendReason}
                </span>
                {canTranscode && (
                  <button
                    type="button"
                    className="diag-mini-btn"
                    disabled={pushing}
                    onClick={() => void handleSwitchMode(activeMedia.recommendMode ?? 'compat-1080p')}
                  >
                    {pushing ? bi('切换中…', 'Switching…') : bi('切兼容模式', 'Use Compat')}
                  </button>
                )}
              </div>
            )}

            <div>
              <input
                type="range"
                className="cinema-slider"
                min={0}
                max={maxSec}
                value={Math.min(displaySec, maxSec)}
                onChange={(e) => setSeekingVal(Number(e.target.value))}
                onPointerUp={commitSeek}
                onPointerCancel={commitSeek}
                onKeyUp={(e) => {
                  if (e.key.startsWith('Arrow') || e.key === 'Home' || e.key === 'End') {
                    commitSeek();
                  }
                }}
                aria-label={bi('播放进度', 'Playback progress')}
              />
              <div className="cinema-time-row num">
                <span>{formatDuration(displaySec)}</span>
                <span data-tip={activeMedia.decisionReason ?? liveEncoderLabel}>
                  {liveEncoderLabel}
                </span>
                <span>{maxSec > 1 ? formatDuration(maxSec) : '--:--'}</span>
              </div>
            </div>

            <div className="cinema-controls">
              <div className="dock">
                <button
                  type="button"
                  className="dock-btn"
                  onClick={() => void runControl('seek', Math.max(0, pos.relTimeSec - 15))}
                  data-tip={bi('后退 15 秒', 'Rewind 15s')}
                >
                  -15s
                </button>
                <button
                  type="button"
                  className="dock-btn active"
                  onClick={() => void runControl(isPaused ? 'play' : 'pause')}
                >
                  {isPaused ? bi('继续', 'Resume') : bi('暂停', 'Pause')}
                </button>
                <button
                  type="button"
                  className="dock-btn"
                  onClick={() => void runControl('seek', pos.relTimeSec + 15)}
                  data-tip={bi('快进 15 秒', 'Forward 15s')}
                >
                  +15s
                </button>
                {activeMedia.audioTracks.length > 1 && (
                  <button
                    type="button"
                    className="dock-btn"
                    onClick={() => void handleCycleAudioTrack()}
                    data-tip={bi(
                      `点击切换音轨（当前：${currentTrack?.label ?? '默认'}）`,
                      `Switch audio track (${currentTrack?.label ?? 'Default'})`,
                    )}
                  >
                    {bi(`音轨 ${audioIdx + 1}/${activeMedia.audioTracks.length}`, `Audio ${audioIdx + 1}/${activeMedia.audioTracks.length}`)}
                  </button>
                )}
                {activeMedia.viaTvApp && subtitleTracks.length > 0 && (
                  <button
                    type="button"
                    className={`dock-btn${subIdx >= 0 ? ' active' : ''}`}
                    onClick={() => void handleCycleSubtitle()}
                    data-tip={bi(
                      currentSub ? `点击切换字幕（当前：${currentSub.label}）` : '字幕已关闭，点击开启',
                      currentSub ? `Subtitle: ${currentSub.label}` : 'Subtitles off; click to enable',
                    )}
                  >
                    {subIdx >= 0 ? bi(`字幕 ${subIdx + 1}`, `Sub ${subIdx + 1}`) : bi('字幕关', 'Sub Off')}
                  </button>
                )}
                {activeMedia.viaTvApp && !tvLegacyBeforeHls && (
                  <button
                    type="button"
                    className="dock-btn num"
                    onClick={() => void handleCycleSpeed()}
                    data-tip={bi('切换播放倍速', 'Cycle playback speed')}
                  >
                    {SPEEDS[speedIdx]}x
                  </button>
                )}
                <button
                  type="button"
                  className="dock-btn danger"
                  onClick={() => void onStopMedia()}
                  data-tip={bi('停止播放、保存断点并清理转码与切片缓存', 'Stop playback & clean up stream')}
                >
                  {bi('停止', 'Stop')}
                </button>
              </div>

              {selectedDevice?.dlnaRenderingCtrl && !activeMedia.viaTvApp && (
                <label className="vol-wrap" data-tip={bi('调节电视端播放音量', 'Adjust TV volume')}>
                  <span>{bi('音量', 'Vol')}</span>
                  <input
                    type="range"
                    className="vol-slider"
                    min={0}
                    max={100}
                    value={volVal}
                    onPointerDown={() => {
                      volDraggingRef.current = true;
                    }}
                    onChange={(e) => {
                      volDraggingRef.current = true;
                      setVolVal(Number(e.target.value));
                    }}
                    onPointerUp={commitVolume}
                    onPointerCancel={commitVolume}
                    onKeyUp={(e) => {
                      if (e.key.startsWith('Arrow') || e.key === 'Home' || e.key === 'End') {
                        commitVolume();
                      }
                    }}
                    aria-label={bi('电视音量', 'TV Volume')}
                  />
                  <span className="num" style={{ minWidth: 24, textAlign: 'right' }}>
                    {volVal}
                  </span>
                </label>
              )}
            </div>
          </div>
        </div>
      ) : (
        <div
          className={`cinema-drop${dragHover ? ' drag-over' : ''}`}
          role="region"
          aria-label={bi('拖入本地视频直推区', 'Drop local movie to push')}
        >
          <svg
            width="38"
            height="38"
            viewBox="0 0 24 24"
            fill="none"
            stroke="var(--accent)"
            strokeWidth="1.7"
            aria-hidden="true"
          >
            <rect x="3" y="4" width="18" height="16" rx="3" />
            <path d="M10 9l5 3-5 3V9Z" fill="var(--accent)" />
          </svg>

          <div style={{ fontSize: 15, fontWeight: 600, textAlign: 'center' }}>
            {pushing
              ? bi('正在智能匹配最佳通路并推送至电视…', 'Selecting optimal playback path & pushing…')
              : dragHover
                ? bi('松开鼠标，立即推送到电视', 'Drop to push to TV immediately')
                : bi('将本地视频拖到这里，或点击选片', 'Drop a local movie here, or pick a file')}
          </div>

          <div style={{ fontSize: 12, color: 'var(--muted)', textAlign: 'center' }}>
            {selectedDevice
              ? canPlay
                ? bi(
                    `目标：${selectedDevice.name} (${selectedDevice.ip}) · ${selectedDevice.appOnline ? 'HeyoSync TV 增强端' : 'DLNA 免装'}`,
                    `Target: ${selectedDevice.name} (${selectedDevice.ip}) · ${selectedDevice.appOnline ? 'HeyoSync TV' : 'DLNA Direct'}`,
                  )
                : bi(
                    `「${selectedDevice.name}」未发现可播放通道，请切换电视或先装端`,
                    `"${selectedDevice.name}" has no playback route; switch TV or deploy TV app`,
                  )
              : bi('请先在顶部胶囊选择一台局域网电视', 'Select a LAN TV from the top pill first')}
          </div>

          <button
            type="button"
            className="cta-pill"
            disabled={pushing || !canPlay}
            onClick={() => void handlePickVideo()}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
              <polygon points="6,4 20,12 6,20" />
            </svg>
            {pushing ? bi('推送中…', 'Pushing…') : bi('选择本地视频', 'Choose Movie File')}
          </button>
        </div>
      )}
    </section>
  );
}
