import { useEffect, useRef } from 'react';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import type { AudioRouteMode, LiveSessionDto } from '../types/ipc';

interface LiveStageViewProps {
  session: LiveSessionDto;
  previewUrl: string | null;
  privacyMasked: boolean;
  audioMode: AudioRouteMode;
  latencyMs: number | null;
  fps: number | null;
  bitrateMbps: number | null;
  webViewers: number;
  onToggleMask: () => void;
  onCycleAudio: () => void;
  onOpenWebCode: () => void;
  onChangeSource: () => void;
  onOpenAdb: () => void;
  onStop: () => void;
}

export function LiveStageView({
  session,
  previewUrl,
  privacyMasked,
  audioMode,
  latencyMs,
  fps,
  bitrateMbps,
  webViewers,
  onToggleMask,
  onCycleAudio,
  onOpenWebCode,
  onChangeSource,
  onOpenAdb,
  onStop,
}: LiveStageViewProps) {
  const { bi, isEn } = useI18n();
  const rootRef = useRef<HTMLElement>(null);
  const curtainRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!rootRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.fromTo(
        rootRef.current,
        { y: 10, opacity: 0.7 },
        { y: 0, opacity: 1, duration: 0.28, ease: 'power3.out', clearProps: 'transform,opacity' },
      );
    }, rootRef);
    return () => ctx.revert();
  }, []);

  // GSAP 丝滑下滑/升起黑屏遮罩幕布（与后端纯黑静音帧同步联动）
  useEffect(() => {
    const el = curtainRef.current;
    if (!el) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      el.style.transform = privacyMasked ? 'translateY(0)' : 'translateY(-100%)';
      el.style.opacity = privacyMasked ? '1' : '0';
      return;
    }
    const ctx = gsap.context(() => {
      gsap.to(el, {
        yPercent: privacyMasked ? 0 : -100,
        opacity: privacyMasked ? 1 : 0,
        duration: 0.36,
        ease: 'power3.inOut',
      });
    }, rootRef);
    return () => ctx.revert();
  }, [privacyMasked]);

  const resLabel =
    session.encodeWidth && session.encodeHeight
      ? `${session.encodeWidth}×${session.encodeHeight}`
      : null;

  const audioLabel =
    audioMode === 'tv-only'
      ? bi('仅电视声', 'TV Only')
      : audioMode === 'both'
        ? bi('双端发声', 'Both')
        : bi('电视静音', 'TV Muted');

  const isHevcSession = /hevc|h\.?265/i.test(session.encoderName);
  const isVfrIdle =
    fps !== null && fps > 0 && fps <= 6 && (session.encodeFps ?? 60) >= 30;
  const fpsDisplay =
    fps !== null
      ? isVfrIdle
        ? bi(`${fps} fps 静态省流`, `${fps} fps Idle VFR`)
        : `${fps} fps`
      : null;

  const metricsLabel = [
    resLabel,
    session.tvConnectedName
      ? isHevcSession
        ? 'TV · HEVC'
        : bi('TV 直连', 'TV Direct')
      : session.isHardware
        ? bi('硬编', 'HW Enc')
        : bi('软编', 'SW Enc'),
    latencyMs ? `${latencyMs} ms` : null,
    fpsDisplay,
    bitrateMbps !== null ? `${bitrateMbps.toFixed(1)} Mbps` : null,
    !session.tvConnectedName ? (isEn ? `${webViewers} viewers` : `${webViewers} 端在线`) : null,
  ]
    .filter(Boolean)
    .join(' · ');

  const tvOutdated =
    session.tvVersionCode !== undefined &&
    session.tvVersionCode !== null &&
    session.tvVersionCode < 8;

  return (
    <section className="substage" ref={rootRef}>
      {tvOutdated && (
        <div className="cinema-hint-bar">
          <span className="cinema-hint-text">
            {bi(
              '建议一键升级电视端至 v0.1.7，解锁硬件 HEVC 4K60 省流、48kHz 无损 LPCM 与唇音锁相',
              'Upgrade HeyoSync TV to v0.1.7 for HW HEVC 4K60, lossless 48kHz LPCM & A/V sync lock',
            )}
          </span>
          <button type="button" className="diag-mini-btn" onClick={onOpenAdb}>
            {bi('一键升级', 'Upgrade')}
          </button>
        </div>
      )}
      <div className="live-screen">
        {previewUrl && (
          <img
            src={previewUrl}
            alt={bi('实时投屏轻量预览', 'Live cast preview')}
            className="live-preview-img"
            draggable={false}
          />
        )}

        <div className="live-overlay">
          <div className="live-badges">
            <span className="glass-tag">
              <span className="pulse-dot ring" />
              <span className="live-title-ellipsis">{session.sourceTitle}</span>
            </span>
            <span
              className="glass-tag num"
              data-tip={bi(
                `编码器：${session.encoderName} · 关窗进托盘自动停采预览极低占用`,
                `Encoder: ${session.encoderName} · Closing window stops preview for minimal RAM`,
              )}
            >
              {metricsLabel}
            </span>
          </div>

          {!previewUrl && (
            <div style={{ textAlign: 'center', padding: '8px 0' }}>
              <div style={{ fontSize: 18, fontWeight: 600, letterSpacing: '-0.02em' }}>
                {bi('正在实时推送画面', 'Live Screen Casting')}
              </div>
              <div style={{ marginTop: 6, fontSize: 12.5, color: 'rgba(248,250,252,0.68)' }}>
                {session.dlnaLiveUrl
                  ? bi('DLNA 实时流 + 网页极速端同步就绪', 'DLNA live stream & Web Receiver ready')
                  : isHevcSession
                    ? bi(
                        '硬件 HEVC (H.265) 超清直连电视中 · 静态桌面自动节能省流',
                        'Hardware HEVC (H.265) direct to TV · Auto VFR power-saving on static desktop',
                      )
                    : bi(
                        '网页极速接收端就绪 · 打开下方「网页码」扫码观看',
                        'Web Receiver ready · Click "Web QR" below to view QR code',
                      )}
              </div>
            </div>
          )}

          <div className="live-badges">
            <span
              className="glass-tag"
              data-tip={
                session.needsVirtualDriverHint
                  ? bi(
                      '提示：本机未装虚拟声卡，可安装合法虚拟声卡以在无音箱电脑上实现防回声静音',
                      'Tip: No virtual audio device detected on headless PC for speaker-free anti-echo',
                    )
                  : bi(
                      '停止投屏或异常退出重启时均会自动还原电脑扬声器',
                      'PC speaker output is automatically restored on stop or crash recovery',
                    )
              }
            >
              {session.audioStrategy}
            </span>
            <span className="glass-tag">
              {session.sourceKind === 'window'
                ? bi('单窗口隐私模式', 'Single-Window Privacy')
                : session.isHdr
                  ? bi('HDR → SDR 校准', 'HDR → SDR LUT')
                  : bi('DXGI 整屏直采', 'DXGI Fullscreen')}
            </span>
          </div>
        </div>

        {/* 黑屏遮罩幕布（GSAP 下滑） */}
        <div
          className="live-curtain"
          ref={curtainRef}
          style={{ transform: 'translateY(-100%)', opacity: 0 }}
        >
          <svg width="32" height="32" viewBox="0 0 24 24" fill="none" stroke="#94a3b8" strokeWidth="1.8">
            <path
              d="M3 3l18 18M10.6 10.7a3 3 0 0 0 4.2 4.2M9.9 5.1A10.7 10.7 0 0 1 12 5c5.5 0 9.5 4.8 10 7-.2 1-1 2.4-2.3 3.7M6.6 6.6C4.2 8.2 2.6 10.5 2 12c.6 2.2 4.5 7 10 7 1.6 0 3.1-.4 4.4-1"
              strokeLinecap="round"
            />
          </svg>
          <div style={{ fontSize: 15, fontWeight: 600 }}>
            {bi('电视已黑屏遮罩并静音', 'TV Privacy Mask & Mute Active')}
          </div>
          <div style={{ fontSize: 12, color: '#94a3b8' }}>
            {bi('切换私密文档不穿帮 · 点击下方「恢复画面」继续', 'Safe to switch private tabs · Click "Resume" below')}
          </div>
        </div>
      </div>

      <div className="dock-row" style={{ justifyContent: 'center' }}>
        <div className="dock">
          <button
            type="button"
            className={`dock-btn${privacyMasked ? ' active' : ''}`}
            onClick={onToggleMask}
            data-tip={bi(
              '立即向电视输出纯黑静音帧，切文档或输密码不穿帮',
              'Send black muted frames to TV immediately while switching private windows',
            )}
          >
            {privacyMasked ? bi('恢复画面', 'Resume') : bi('黑屏遮罩', 'Privacy Mask')}
          </button>
          <button
            type="button"
            className="dock-btn active"
            onClick={onCycleAudio}
            data-tip={bi(
              '点击切换声音模式（仅电视声 / 双端发声 / 静音）',
              'Cycle audio route (TV Only / Both / TV Muted)',
            )}
          >
            {audioLabel}
          </button>
          <button
            type="button"
            className="dock-btn"
            onClick={onOpenWebCode}
            data-tip={
              isHevcSession
                ? bi(
                    '当前为电视专属 HEVC 超清直连；如需网页免装观看请返回首页选「网页免装」通道',
                    'Active TV-only HEVC stream; use "Web Cast" mode on Home for browser viewing',
                  )
                : bi('查看局域网网页免装二维码与短链接', 'Show LAN Web Cast QR & URL')
            }
          >
            {bi('网页码', 'Web QR')}
          </button>
          <button
            type="button"
            className="dock-btn"
            onClick={onChangeSource}
            data-tip={bi('更换要投屏的显示器或单个窗口', 'Change display or application window')}
          >
            {bi('切画面', 'Source')}
          </button>
          <button
            type="button"
            className="dock-btn danger"
            onClick={onStop}
            data-tip={bi('停止推流并自动还原电脑扬声器默认输出', 'Stop casting and restore PC audio')}
          >
            {bi('停止', 'Stop')}
          </button>
        </div>
      </div>
    </section>
  );
}
