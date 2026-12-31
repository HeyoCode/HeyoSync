import { useEffect, useRef, useState } from 'react';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import type {
  AudioRouteMode,
  CaptureSourceInfo,
  LiveTransportMode,
  QualityPreset,
  TvDevice,
} from '../types/ipc';

interface ScreenViewProps {
  sources: CaptureSourceInfo[];
  loadingSources: boolean;
  selectedDevice: TvDevice | null;
  audioMode: AudioRouteMode;
  isolateAppAudio: boolean;
  quality: QualityPreset;
  starting: boolean;
  onBack: () => void;
  onRefreshSources: () => void;
  onChangePrefs: (prefs: {
    audioMode?: AudioRouteMode;
    isolateAppAudio?: boolean;
    quality?: QualityPreset;
  }) => void;
  onStartLive: (sourceId: string, transport: LiveTransportMode) => Promise<void>;
}

export function ScreenView({
  sources,
  loadingSources,
  selectedDevice,
  audioMode,
  isolateAppAudio,
  quality,
  starting,
  onBack,
  onRefreshSources,
  onChangePrefs,
  onStartLive,
}: ScreenViewProps) {
  const { bi } = useI18n();
  const rootRef = useRef<HTMLElement>(null);
  const [selectedId, setSelectedId] = useState<string>('');
  const [transport, setTransport] = useState<LiveTransportMode>('web');

  useEffect(() => {
    if (!selectedId && sources.length > 0) {
      setSelectedId(sources[0].id);
    } else if (selectedId && !sources.some((s) => s.id === selectedId) && sources.length > 0) {
      setSelectedId(sources[0].id);
    }
  }, [sources, selectedId]);

  const canTvApp = Boolean(
    selectedDevice &&
      (selectedDevice.appOnline ||
        selectedDevice.hasTvApp ||
        selectedDevice.adbLegacyPort ||
        selectedDevice.adbTlsConn),
  );
  const canDlna = Boolean(selectedDevice?.dlnaAvTransport);

  useEffect(() => {
    if (selectedDevice?.appOnline) {
      setTransport('heyosync-tv');
    } else if (transport === 'heyosync-tv' && !canTvApp) {
      setTransport('web');
    } else if (transport === 'dlna-ts' && !canDlna) {
      setTransport('web');
    }
  }, [selectedDevice?.id, selectedDevice?.appOnline, canTvApp, canDlna, transport]);

  const cycleTransport = () => {
    const opts: LiveTransportMode[] = ['web'];
    if (canTvApp) opts.unshift('heyosync-tv');
    if (canDlna) opts.push('dlna-ts');
    const idx = opts.indexOf(transport);
    setTransport(opts[(idx + 1) % opts.length]);
  };

  const transportLabel =
    transport === 'heyosync-tv'
      ? selectedDevice?.appOnline
        ? bi('通道：HeyoSync TV 低延迟', 'Route: HeyoSync TV')
        : bi('通道：自动拉起 TV 端', 'Route: Auto-Wake TV')
      : transport === 'dlna-ts'
        ? bi('通道：DLNA 实时兜底', 'Route: DLNA Live')
        : bi('通道：网页极速免装', 'Route: Web Cast');

  useEffect(() => {
    if (!rootRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.fromTo(
        rootRef.current,
        { y: 10, opacity: 0.75 },
        { y: 0, opacity: 1, duration: 0.26, ease: 'power3.out', clearProps: 'transform,opacity' },
      );
    }, rootRef);
    return () => ctx.revert();
  }, []);

  const currentSource = sources.find((s) => s.id === selectedId) ?? sources[0] ?? null;

  return (
    <section className="substage" ref={rootRef}>
      <div className="sub-head">
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          <button type="button" className="back-btn" onClick={onBack}>
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2">
              <path d="M10 3.5L5.5 8 10 12.5" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
            {bi('返回', 'Back')}
          </button>
          <button
            type="button"
            className="mode-kicker"
            onClick={onRefreshSources}
            disabled={loadingSources}
            data-tip={bi('重新枚举当前显示器与可见应用窗口', 'Re-scan displays and visible windows')}
          >
            {loadingSources ? bi('刷新中…', 'Refreshing…') : bi('刷新窗口', 'Refresh')}
          </button>
        </div>

        <div
          className="dock"
          data-tip={bi(
            '防回声：有物理声卡时优先免驱静音本机，无音箱台式机自动切虚拟声卡',
            'Anti-echo: mutes PC speakers via driverless loopback when available',
          )}
        >
          <button
            type="button"
            className={`dock-btn${audioMode === 'tv-only' ? ' active' : ''}`}
            onClick={() => onChangePrefs({ audioMode: 'tv-only' })}
          >
            {bi('仅电视声', 'TV Only')}
          </button>
          <button
            type="button"
            className={`dock-btn${audioMode === 'both' ? ' active' : ''}`}
            onClick={() => onChangePrefs({ audioMode: 'both' })}
          >
            {bi('双端发声', 'Both')}
          </button>
          <button
            type="button"
            className={`dock-btn${audioMode === 'pc-only' ? ' active' : ''}`}
            onClick={() => onChangePrefs({ audioMode: 'pc-only' })}
          >
            {bi('静音', 'Mute TV')}
          </button>
        </div>
      </div>

      <div className="win-grid scroll-grid">
        {sources.length === 0 ? (
          <div className="tv-pop-empty" style={{ gridColumn: '1 / -1' }}>
            {loadingSources
              ? bi('正在枚举显示器与桌面窗口…', 'Enumerating displays & windows…')
              : bi('未检测到可捕获源，请点击左上角刷新', 'No capture source found. Click Refresh')}
          </div>
        ) : (
          sources.map((src) => {
            const active = src.id === currentSource?.id;
            const isMon = src.kind === 'monitor';
            return (
              <button
                key={src.id}
                type="button"
                className={`win-card${active ? ' selected' : ''}`}
                onClick={() => setSelectedId(src.id)}
                data-tip={
                  isMon
                    ? src.isHdr
                      ? bi(
                          'DXGI 整屏捕获 · 自动执行 ACES HDR → SDR 色调映射防发灰',
                          'DXGI display capture · Real-time HDR → SDR LUT tone mapping',
                        )
                      : bi('DXGI 整屏捕获 · 硬件低延迟编码', 'DXGI display capture · Hardware low-latency encoding')
                    : bi(
                        '单窗口隐私模式 · Win11 隐藏黄框，遮挡弹窗不穿帮',
                        'Single-window privacy mode · Borderless capture prevents notification leaks',
                      )
                }
              >
                <div className="win-thumb" aria-hidden="true">
                  {isMon ? (
                    <svg viewBox="0 0 160 100">
                      <rect width="160" height="100" fill="#0f172a" />
                      <rect x="12" y="12" width="84" height="62" rx="6" fill="#1e293b" />
                      <rect x="102" y="12" width="46" height="62" rx="6" fill={src.isHdr ? '#0284c7' : '#172554'} />
                      <rect x="26" y="82" width="108" height="8" rx="4" fill="#334155" />
                    </svg>
                  ) : (
                    <svg viewBox="0 0 160 100">
                      <rect width="160" height="100" fill="#f8fafc" />
                      <rect width="160" height="18" fill="#e2e8f0" />
                      <circle cx="14" cy="9" r="3" fill="#94a3b8" />
                      <circle cx="25" cy="9" r="3" fill="#94a3b8" />
                      <rect x="16" y="30" width="76" height="7" rx="3" fill="#0f172a" />
                      <rect x="16" y="45" width="124" height="5" rx="2.5" fill="#cbd5e1" />
                      <rect x="16" y="58" width="96" height="24" rx="4" fill="#0071e3" opacity="0.2" />
                    </svg>
                  )}
                </div>
                <div className="win-title" title={src.title}>
                  {src.title}
                </div>
                <div className="win-sub num">{src.subtitle}</div>
              </button>
            );
          })
        )}
      </div>

      <div className="dock-row">
        <div className="dock">
          <button
            type="button"
            className={`dock-btn${quality === 'presentation' ? ' active' : ''}`}
            onClick={() => onChangePrefs({ quality: 'presentation' })}
            data-tip={bi(
              '原生 1:1 点对点超清 · 2K/4K 零缩放损失 22~30 Mbps High Profile，桌面文字锐利如刀',
              'Native 1:1 pixel-perfect 2K/4K @ 30fps (22–30 Mbps High Profile) for razor-sharp text',
            )}
          >
            {bi('原生超清', 'Native HD')}
          </button>
          <button
            type="button"
            className={`dock-btn${quality === 'cinema' ? ' active' : ''}`}
            onClick={() => onChangePrefs({ quality: 'cinema' })}
            data-tip={bi(
              '原生 60 帧高刷丝滑档 · 最高 2K 60fps 26 Mbps 硬件加速，动态视频与游戏更顺滑',
              'Smooth 60fps mode up to 2K 60fps (26 Mbps) for fluid video & motion',
            )}
          >
            {bi('原生 60帧', 'Native 60fps')}
          </button>
          <button
            type="button"
            className={`dock-btn${quality === 'low-bandwidth' ? ' active' : ''}`}
            onClick={() => onChangePrefs({ quality: 'low-bandwidth' })}
            data-tip={bi(
              '弱网省流档 · 720p 30fps 双线性抗锯齿缩放，隔墙 Wi-Fi 稳定不断连',
              'Low-bandwidth 720p 30fps with bilinear anti-aliasing for weak Wi-Fi',
            )}
          >
            {bi('720p 省流', '720p Saver')}
          </button>
          <button
            type="button"
            className={`dock-btn${isolateAppAudio ? ' active' : ''}`}
            onClick={() => onChangePrefs({ isolateAppAudio: !isolateAppAudio })}
            data-tip={bi(
              '投单窗口时仅采集目标应用声音，自动屏蔽微信/系统提示音',
              'Isolate target window audio and block system/chat notification sounds',
            )}
          >
            {bi('隔离提示音', 'Isolate Audio')}
          </button>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {(canTvApp || canDlna) && (
            <button
              type="button"
              className="mode-kicker"
              onClick={cycleTransport}
              data-tip={bi(
                '点击切换通道：HeyoSync TV (50~150ms) / 网页极速免装 (200~800ms) / DLNA 实时兜底',
                'Click to switch route: HeyoSync TV (50–150ms) / Web Cast / DLNA Live',
              )}
            >
              {transportLabel}
            </button>
          )}
          <button
            type="button"
            className="cta-pill"
            disabled={starting || !currentSource}
            onClick={() => currentSource && void onStartLive(currentSource.id, transport)}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
              <polygon points="6,4 20,12 6,20" />
            </svg>
            {starting ? bi('启动中…', 'Starting…') : bi('开始投屏', 'Start Cast')}
          </button>
        </div>
      </div>
    </section>
  );
}
