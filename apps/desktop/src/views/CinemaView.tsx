import { useEffect, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import gsap from 'gsap';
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
  dragHover: boolean;
  pushing: boolean;
  onBack: () => void;
  onPushFile: (
    videoPath: string,
    subtitlePath?: string | null,
    pin?: string | null,
    transcodeMode?: MediaTranscodeMode,
    startSec?: number,
    audioIndex?: number,
  ) => Promise<void>;
  onStopMedia: () => Promise<void>;
  onOpenAdb: () => void;
  onToast: (msg: string, isErr?: boolean) => void;
}

const VIDEO_EXTS = ['mp4', 'mkv', 'mov', 'avi', 'ts', 'm2ts', 'webm', 'flv', 'wmv', 'm4v'];
const SUB_EXTS = ['srt', 'ass', 'ssa', 'vtt'];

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
  transcodeMode: 'direct',
  selectedAudioIndex: 0,
};

export function CinemaView({
  selectedDevice,
  activeMedia,
  dragHover,
  pushing,
  onBack,
  onPushFile,
  onStopMedia,
  onOpenAdb,
  onToast,
}: CinemaViewProps) {
  const rootRef = useRef<HTMLElement>(null);
  const [pos, setPos] = useState<DlnaPositionInfo>(INITIAL_POS);
  const [seekingVal, setSeekingVal] = useState<number | null>(null);
  const [volVal, setVolVal] = useState<number>(50);
  const [customSub, setCustomSub] = useState<string | null>(null);
  const [controlling, setControlling] = useState(false);
  const [preferredMode, setPreferredMode] = useState<MediaTranscodeMode>('direct');
  const [ffmpegCaps, setFfmpegCaps] = useState<FfmpegCapabilities | null>(null);
  const [audioIdx, setAudioIdx] = useState(0);

  // 入场轻动效（不隐藏 opacity 防重渲染闪屏）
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

  // 探测本机 FFmpeg / NVENC 兼容转码能力
  useEffect(() => {
    if (!isTauriRuntime()) return;
    api
      .getFfmpegCapabilities()
      .then((c) => setFfmpegCaps(c))
      .catch(() => {});
  }, []);

  // 同步当前活跃影片的模式与音轨索引
  useEffect(() => {
    if (activeMedia) {
      setPreferredMode(activeMedia.transcodeMode);
      setAudioIdx(activeMedia.selectedAudioIndex);
    } else {
      setPos(INITIAL_POS);
    }
  }, [activeMedia]);

  // 正在推送播放时，每秒轮询电视端真实播放态、缓冲进度、拉流速度与报错原因
  useEffect(() => {
    if (!activeMedia || !isTauriRuntime()) return;
    let alive = true;
    const poll = async () => {
      try {
        const info = await api.getMediaPosition();
        if (!alive) return;
        setPos(info);
        if (info.volume !== null) setVolVal(info.volume);
      } catch {
        // 电视短暂繁忙时忽略单次轮询失败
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
      onToast('请在桌面端应用内选择本地视频文件', true);
      return;
    }
    try {
      const picked = await open({
        title: '选择要直推到电视的本地视频',
        multiple: false,
        filters: [{ name: '视频文件', extensions: VIDEO_EXTS }],
      });
      if (typeof picked === 'string' && picked.length > 0) {
        await onPushFile(picked, customSub, null, preferredMode, 0, 0);
      }
    } catch (err) {
      onToast(`打开文件选择器失败：${String(err)}`, true);
    }
  };

  const handlePickSubtitle = async () => {
    if (!isTauriRuntime()) return;
    try {
      const picked = await open({
        title: '选择外挂字幕（可选）',
        multiple: false,
        filters: [{ name: '字幕文件', extensions: SUB_EXTS }],
      });
      if (typeof picked === 'string' && picked.length > 0) {
        setCustomSub(picked);
        onToast('已附挂外挂字幕，选片时将随视频推送');
      }
    } catch (err) {
      onToast(`选择字幕失败：${String(err)}`, true);
    }
  };

  const handleSwitchMode = async (nextMode: MediaTranscodeMode) => {
    if (nextMode !== 'direct' && ffmpegCaps && !ffmpegCaps.available) {
      onToast('本机未安装 ffmpeg，无法开启兼容转码（请保持原画直推）', true);
      return;
    }
    setPreferredMode(nextMode);
    if (activeMedia && activeMedia.transcodeMode !== nextMode && !pushing) {
      const resumeSec = Math.max(0, pos.relTimeSec);
      await onPushFile(
        activeMedia.videoPath,
        activeMedia.subtitlePath,
        null,
        nextMode,
        resumeSec,
        audioIdx,
      );
    }
  };

  const runControl = async (
    action: 'play' | 'pause' | 'seek' | 'volume' | 'audio_track',
    value?: number,
  ) => {
    if (controlling) return;
    setControlling(true);
    try {
      await api.controlMedia(action, value);
      if (action === 'play') setPos((p) => ({ ...p, transportState: 'PLAYING' }));
      if (action === 'pause') setPos((p) => ({ ...p, transportState: 'PAUSED' }));
      if (action === 'seek' && value !== undefined) setPos((p) => ({ ...p, relTimeSec: value }));
      if (action === 'audio_track' && value !== undefined) setAudioIdx(value);
    } catch (err) {
      onToast(String(err), true);
    } finally {
      setControlling(false);
    }
  };

  const handleCycleAudioTrack = async () => {
    if (!activeMedia || activeMedia.audioTracks.length <= 1) return;
    const nextIdx = (audioIdx + 1) % activeMedia.audioTracks.length;
    await runControl('audio_track', nextIdx);
    const label = activeMedia.audioTracks[nextIdx]?.label ?? `音轨 ${nextIdx + 1}`;
    onToast(`已切换音轨：${label}`);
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
  const stateChipText = isErr
    ? '播放受阻'
    : isBuffering
      ? pos.bufferedPct > 0
        ? `缓冲 ${pos.bufferedPct}%`
        : '缓冲中…'
      : isPaused
        ? '已暂停'
        : '播放中';

  const tvOutdated =
    activeMedia?.tvVersionCode !== undefined &&
    activeMedia?.tvVersionCode !== null &&
    activeMedia.tvVersionCode < 5;

  const showCompatHintBanner =
    activeMedia &&
    activeMedia.transcodeMode === 'direct' &&
    (Boolean(pos.playerError) || (activeMedia.recommendCompat && (isBuffering || pos.relTimeSec === 0)));

  return (
    <section className="substage" ref={rootRef}>
      <div className="sub-head">
        <button type="button" className="back-btn" onClick={onBack}>
          <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2">
            <path d="M10 3.5L5.5 8 10 12.5" strokeLinecap="round" strokeLinejoin="round" />
          </svg>
          返回
        </button>

        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {!activeMedia && (
            <button
              type="button"
              className="mode-kicker"
              onClick={handlePickSubtitle}
              data-tip="默认自动匹配视频同目录同名 .srt/.ass/.vtt；也可手动指定字幕文件"
            >
              {customSub ? '已附挂字幕 ✓' : '+ 字幕'}
            </button>
          )}
          <div
            className="dock"
            data-tip={
              ffmpegCaps?.available
                ? `已就绪本机 FFmpeg（${ffmpegCaps.isHardware ? ffmpegCaps.videoEncoder + ' 硬编' : '软编'}）：60GB 原盘或老电视黑屏可秒切兼容转码`
                : '本机未检测到 ffmpeg，当前仅支持原画直推'
            }
          >
            <button
              type="button"
              className={`dock-btn${preferredMode === 'direct' ? ' active' : ''}`}
              disabled={pushing}
              onClick={() => void handleSwitchMode('direct')}
              data-tip="零转码原画直推（512KB 高速流式直出，零 CPU/GPU 占用）"
            >
              原画直推
            </button>
            <button
              type="button"
              className={`dock-btn${preferredMode === 'audio-compat' ? ' active' : ''}`}
              disabled={pushing || !canTranscode}
              onClick={() => void handleSwitchMode('audio-compat')}
              data-tip="视频无损直通，仅将 TrueHD / DTS-HD 实时转为兼容 AAC 解决无声"
            >
              仅转音频
            </button>
            <button
              type="button"
              className={`dock-btn${preferredMode === 'compat-1080p' ? ' active' : ''}`}
              disabled={pushing || !canTranscode}
              onClick={() => void handleSwitchMode('compat-1080p')}
              data-tip="硬件实时转 1080p 8-bit H.264 + AAC（专治 60GB 4K 杜比视界原盘与百兆网口老电视黑屏）"
            >
              兼容转码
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
                  {activeMedia.subtitleDetected ? ' · 字幕' : ''}
                </div>
              </div>
              <button
                type="button"
                className="mode-kicker"
                onClick={handlePickVideo}
                disabled={pushing}
                data-tip="切换推送另一部本地视频（旧链接与转码进程自动销毁）"
              >
                换片
              </button>
            </div>

            {tvOutdated && (
              <div className="cinema-hint-bar">
                <span className="cinema-hint-text">
                  当前电视端为旧版，请先升级至 v0.1.3 以解除 60GB 大文件与转码流缓冲死锁
                </span>
                <button type="button" className="diag-mini-btn" onClick={onOpenAdb}>
                  一键升级
                </button>
              </div>
            )}

            {showCompatHintBanner && (
              <div className={`cinema-hint-bar${pos.playerError ? ' err' : ''}`}>
                <span className="cinema-hint-text" title={pos.playerError ?? activeMedia.recommendReason ?? ''}>
                  {pos.playerError ?? activeMedia.recommendReason}
                </span>
                {canTranscode && (
                  <button
                    type="button"
                    className="diag-mini-btn"
                    disabled={pushing}
                    onClick={() =>
                      void handleSwitchMode(
                        pos.playerError?.includes('音轨') ? 'audio-compat' : (activeMedia.recommendMode ?? 'compat-1080p'),
                      )
                    }
                  >
                    {pushing ? '切换中…' : '切兼容转码'}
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
                onMouseUp={() => {
                  if (seekingVal !== null) {
                    const target = seekingVal;
                    setSeekingVal(null);
                    void runControl('seek', target);
                  }
                }}
                onTouchEnd={() => {
                  if (seekingVal !== null) {
                    const target = seekingVal;
                    setSeekingVal(null);
                    void runControl('seek', target);
                  }
                }}
                aria-label="播放进度"
              />
              <div className="cinema-time-row num">
                <span>{formatDuration(displaySec)}</span>
                <span>{activeMedia.encoderLabel}</span>
                <span>{maxSec > 1 ? formatDuration(maxSec) : '--:--'}</span>
              </div>
            </div>

            <div className="cinema-controls">
              <div className="dock">
                <button
                  type="button"
                  className="dock-btn"
                  onClick={() => void runControl('seek', Math.max(0, pos.relTimeSec - 15))}
                  data-tip="后退 15 秒"
                >
                  -15s
                </button>
                <button
                  type="button"
                  className="dock-btn active"
                  onClick={() => void runControl(isPaused ? 'play' : 'pause')}
                >
                  {isPaused ? '继续' : '暂停'}
                </button>
                <button
                  type="button"
                  className="dock-btn"
                  onClick={() => void runControl('seek', pos.relTimeSec + 15)}
                  data-tip="快进 15 秒"
                >
                  +15s
                </button>
                {activeMedia.audioTracks.length > 1 && (
                  <button
                    type="button"
                    className="dock-btn"
                    onClick={() => void handleCycleAudioTrack()}
                    data-tip={`点击切换音轨（当前：${currentTrack?.label ?? '默认'}，共 ${activeMedia.audioTracks.length} 轨）`}
                  >
                    音轨 {audioIdx + 1}/{activeMedia.audioTracks.length}
                  </button>
                )}
                <button
                  type="button"
                  className="dock-btn danger"
                  onClick={() => void onStopMedia()}
                  data-tip="停止电视播放并立即吊销本地文件访问 Token 与转码进程"
                >
                  停止
                </button>
              </div>

              {selectedDevice?.dlnaRenderingCtrl && !activeMedia.viaTvApp && (
                <label className="vol-wrap" data-tip="调节电视端播放音量">
                  <span>音量</span>
                  <input
                    type="range"
                    className="vol-slider"
                    min={0}
                    max={100}
                    value={volVal}
                    onChange={(e) => setVolVal(Number(e.target.value))}
                    onMouseUp={() => void runControl('volume', volVal)}
                    onTouchEnd={() => void runControl('volume', volVal)}
                    aria-label="电视音量"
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
          aria-label="拖入本地视频直推区"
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
              ? '正在准备并推送至电视…'
              : dragHover
                ? '松开鼠标，立即推送到电视'
                : '将本地视频拖到这里，或点击选片'}
          </div>

          <div style={{ fontSize: 12, color: 'var(--muted)', textAlign: 'center' }}>
            {selectedDevice
              ? canPlay
                ? `目标：${selectedDevice.name} (${selectedDevice.ip}) · ${selectedDevice.appOnline ? 'HeyoSync TV 增强端' : 'DLNA 免装'}`
                : `「${selectedDevice.name}」未发现可播放通道，请切换电视或先装端`
              : '请先在顶部胶囊选择一台局域网电视'}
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
            {pushing ? '推送中…' : '选择本地视频'}
          </button>
        </div>
      )}
    </section>
  );
}
