import { useEffect, useRef } from 'react';
import gsap from 'gsap';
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

const AUDIO_SHORT: Record<AudioRouteMode, string> = {
  'tv-only': '仅电视声',
  both: '双端发声',
  'pc-only': '电视静音',
};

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

  const metricsLabel = [
    resLabel,
    session.tvConnectedName ? `TV 直连` : session.isHardware ? '硬编' : '软编',
    latencyMs ? `${latencyMs} ms` : null,
    fps ? `${fps} fps` : null,
    bitrateMbps !== null ? `${bitrateMbps.toFixed(1)} Mbps` : null,
    !session.tvConnectedName ? `${webViewers} 端在线` : null,
  ]
    .filter(Boolean)
    .join(' · ');

  const tvOutdated =
    session.tvVersionCode !== undefined &&
    session.tvVersionCode !== null &&
    session.tvVersionCode < 5;

  return (
    <section className="substage" ref={rootRef}>
      {tvOutdated && (
        <div className="cinema-hint-bar">
          <span className="cinema-hint-text">
            建议一键升级电视端至 v0.1.4，立即解锁 2560×1440 / 4K 原生点对点超清直出
          </span>
          <button type="button" className="diag-mini-btn" onClick={onOpenAdb}>
            一键升级
          </button>
        </div>
      )}
      <div className="live-screen">
        {previewUrl && (
          <img
            src={previewUrl}
            alt="实时投屏轻量预览"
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
              data-tip={`编码器：${session.encoderName} · 关窗进托盘自动停采预览极低占用`}
            >
              {metricsLabel}
            </span>
          </div>

          {!previewUrl && (
            <div style={{ textAlign: 'center', padding: '8px 0' }}>
              <div style={{ fontSize: 18, fontWeight: 600, letterSpacing: '-0.02em' }}>
                正在实时推送画面
              </div>
              <div style={{ marginTop: 6, fontSize: 12.5, color: 'rgba(248,250,252,0.68)' }}>
                {session.dlnaLiveUrl ? 'DLNA 实时流 + 网页极速端同步就绪' : '网页极速接收端就绪 · 打开右侧「网页码」扫码观看'}
              </div>
            </div>
          )}

          <div className="live-badges">
            <span
              className="glass-tag"
              data-tip={
                session.needsVirtualDriverHint
                  ? '提示：本机未装虚拟声卡，可安装合法虚拟声卡以在无音箱电脑上实现防回声静音'
                  : '停止投屏或异常退出重启时均会自动还原电脑扬声器'
              }
            >
              {session.audioStrategy}
            </span>
            <span className="glass-tag">
              {session.sourceKind === 'window'
                ? '单窗口隐私模式'
                : session.isHdr
                  ? 'HDR → SDR 校准'
                  : 'DXGI 整屏直采'}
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
          <div style={{ fontSize: 15, fontWeight: 600 }}>电视已黑屏遮罩并静音</div>
          <div style={{ fontSize: 12, color: '#94a3b8' }}>切换私密文档不穿帮 · 点击下方「恢复画面」继续</div>
        </div>
      </div>

      <div className="dock-row" style={{ justifyContent: 'center' }}>
        <div className="dock">
          <button
            type="button"
            className={`dock-btn${privacyMasked ? ' active' : ''}`}
            onClick={onToggleMask}
            data-tip="立即向电视输出纯黑静音帧，切文档或输密码不穿帮"
          >
            {privacyMasked ? '恢复画面' : '黑屏遮罩'}
          </button>
          <button
            type="button"
            className="dock-btn active"
            onClick={onCycleAudio}
            data-tip="点击切换声音模式（仅电视声 / 双端发声 / 静音）"
          >
            {AUDIO_SHORT[audioMode]}
          </button>
          <button
            type="button"
            className="dock-btn"
            onClick={onOpenWebCode}
            data-tip="查看局域网网页免装二维码与短链接"
          >
            网页码
          </button>
          <button
            type="button"
            className="dock-btn"
            onClick={onChangeSource}
            data-tip="更换要投屏的显示器或单个窗口"
          >
            切画面
          </button>
          <button
            type="button"
            className="dock-btn danger"
            onClick={onStop}
            data-tip="停止推流并自动还原电脑扬声器默认输出"
          >
            停止
          </button>
        </div>
      </div>
    </section>
  );
}
