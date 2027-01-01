import { useEffect, useRef } from 'react';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import type { CastMode } from '../types/ipc';

export type ViewName = 'home' | 'screen' | 'live' | 'cinema' | 'web';

interface HomeStageProps {
  castMode: CastMode;
  activeTitle: string | null;
  webViewers: number;
  onOpenView: (view: ViewName) => void;
}

export function HomeStage({ castMode, activeTitle, webViewers, onOpenView }: HomeStageProps) {
  const { bi } = useI18n();
  const gridRef = useRef<HTMLElement>(null);

  useEffect(() => {
    if (!gridRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.from('.mode-card', {
        y: 8,
        duration: 0.26,
        stagger: 0.04,
        ease: 'power2.out',
        clearProps: 'transform',
      });
    }, gridRef);
    return () => ctx.revert();
  }, []);

  const hoverIn = (el: HTMLButtonElement) => {
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    gsap.to(el, { y: -4, scale: 1.015, duration: 0.22, ease: 'power2.out', overwrite: 'auto' });
  };

  const hoverOut = (el: HTMLButtonElement) => {
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    gsap.to(el, { y: 0, scale: 1, duration: 0.22, ease: 'power2.out', overwrite: 'auto' });
  };

  const isScreenLive = castMode === 'screen-live' || castMode === 'web-receiver';
  const isCinemaLive = castMode === 'media-direct';

  return (
    <section className="mode-cards" id="homeView" ref={gridRef}>
      <button
        type="button"
        className={`mode-card${isScreenLive ? ' primary-ready' : ''}`}
        onClick={() => onOpenView(isScreenLive ? 'live' : 'screen')}
        onMouseEnter={(e) => hoverIn(e.currentTarget)}
        onMouseLeave={(e) => hoverOut(e.currentTarget)}
        data-tip={bi(
          '整屏或单窗口隐私投屏 · Win11 隐藏黄框 + HDR 自动校准 + 防回声静音本机',
          'Full-screen or single-window privacy cast · Win11 borderless + HDR calibration + anti-echo mute',
        )}
      >
        <div className="mode-visual" aria-hidden="true">
          <svg viewBox="0 0 120 74" width="120" height="74">
            <rect width="120" height="74" fill="#0f172a" />
            <rect x="14" y="14" width="54" height="36" rx="5" fill="#1e293b" />
            <rect x="20" y="21" width="26" height="4" rx="2" fill="#38bdf8" />
            <rect x="20" y="29" width="40" height="14" rx="3" fill="#334155" />
            <rect x="74" y="14" width="32" height="36" rx="5" fill="#0071e3" />
            <rect x="34" y="57" width="52" height="5" rx="2.5" fill="#334155" />
          </svg>
        </div>
        <h2>{bi('投画面', 'Cast Screen')}</h2>
        <span className={`mode-kicker${isScreenLive ? ' live-badge' : ''}`}>
          {isScreenLive ? (
            <>
              <span className="pulse-dot ring" />
              {activeTitle ? bi('投屏中 · 进入舞台', 'Live · Open Stage') : bi('投屏中', 'Live')}
            </>
          ) : (
            bi('整屏 · 单窗口', 'Display · Window')
          )}
        </span>
      </button>

      <button
        type="button"
        className={`mode-card${isCinemaLive ? ' primary-ready' : ''}`}
        onClick={() => onOpenView('cinema')}
        onMouseEnter={(e) => hoverIn(e.currentTarget)}
        onMouseLeave={(e) => hoverOut(e.currentTarget)}
        data-tip={bi(
          '电视免装 App · 拖入本地 4K MKV/MP4 原画直推，自动识别同目录字幕',
          'Zero-install TV push · Drop local 4K MKV/MP4 with auto-matched external subtitles',
        )}
      >
        <div className="mode-visual" aria-hidden="true">
          <svg viewBox="0 0 120 74" width="120" height="74">
            <rect width="120" height="74" fill="#111317" />
            <rect x="0" y="10" width="120" height="50" fill="#1e222a" />
            <circle cx="60" cy="35" r="14" fill="rgba(255,255,255,0.14)" />
            <polygon points="56,28 56,42 68,35" fill="#ffffff" />
            <rect x="14" y="65" width="92" height="3" rx="1.5" fill="#333a45" />
            <rect x="14" y="65" width="42" height="3" rx="1.5" fill="#38bdf8" />
          </svg>
        </div>
        <h2>{bi('推影片', 'Push Movie')}</h2>
        <span className={`mode-kicker${isCinemaLive ? ' live-badge' : ''}`}>
          {isCinemaLive ? (
            <>
              <span className="pulse-dot ring" />
              {bi('直推中 · 点击控制', 'Playing · Controls')}
            </>
          ) : (
            bi('4K 原画 · 字幕', '4K Direct · Subtitles')
          )}
        </span>
      </button>

      <button
        type="button"
        className="mode-card"
        onClick={() => onOpenView('web')}
        onMouseEnter={(e) => hoverIn(e.currentTarget)}
        onMouseLeave={(e) => hoverOut(e.currentTarget)}
        data-tip={bi(
          '免装 App · 任意电视或平板浏览器打开一次性短链即可 200~800 ms 低延迟观看',
          'No app needed · Open a one-time LAN URL on any TV or tablet browser (200–800 ms)',
        )}
      >
        <div className="mode-visual" aria-hidden="true">
          <svg viewBox="0 0 21 21" width="54" height="54" shapeRendering="crispEdges">
            <rect width="21" height="21" fill="#ffffff" rx="2" />
            <path
              fill="#0f172a"
              d="M2,2h6v6h-6z M3,3v4h4v-4z M4,4h2v2h-2z M13,2h6v6h-6z M14,3v4h4v-4z M15,4h2v2h-2z M2,13h6v6h-6z M3,14v4h4v-4z M4,15h2v2h-2z M10,3h1v4h-1z M9,9h4v2h-4z M14,10h5v2h-5z M10,13h3v3h-3z M15,14h4v4h-4z"
            />
          </svg>
        </div>
        <h2>{bi('网页码', 'Web Cast')}</h2>
        <span className={`mode-kicker${isScreenLive ? ' live-badge' : ''}`}>
          {isScreenLive
            ? bi(`在线 ${webViewers} 端 · 查看码`, `${webViewers} Online · View QR`)
            : bi('免装 · 跨系统', 'Browser · Cross-OS')}
        </span>
      </button>
    </section>
  );
}
