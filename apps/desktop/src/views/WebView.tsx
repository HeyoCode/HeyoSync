import { useEffect, useRef, useState } from 'react';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import type { LiveSessionDto } from '../types/ipc';

interface WebViewProps {
  hostLanIp: string | null;
  liveSession: LiveSessionDto | null;
  webViewers: number;
  starting: boolean;
  onBack: () => void;
  onStartQuickWeb: () => Promise<void>;
  onRotateToken: () => Promise<void>;
  onOpenLiveStage: () => void;
  onStopLive: () => Promise<void>;
  onToast: (msg: string, isErr?: boolean) => void;
}

export function WebView({
  hostLanIp,
  liveSession,
  webViewers,
  starting,
  onBack,
  onStartQuickWeb,
  onRotateToken,
  onOpenLiveStage,
  onStopLive,
  onToast,
}: WebViewProps) {
  const { bi } = useI18n();
  const rootRef = useRef<HTMLElement>(null);
  const [copied, setCopied] = useState(false);
  const copyTimerRef = useRef<number | null>(null);

  const webUrlDisplay = liveSession?.webUrl ?? '';

  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    },
    [],
  );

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

  const handleCopy = async () => {
    if (!liveSession) return;
    try {
      await navigator.clipboard.writeText(webUrlDisplay);
      setCopied(true);
      onToast(bi('已复制局域网免装观看地址', 'Copied LAN Web Cast URL'));
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => {
        copyTimerRef.current = null;
        setCopied(false);
      }, 1500);
    } catch {
      onToast(bi('复制失败，请手动选中地址复制', 'Copy failed, please copy manually'), true);
    }
  };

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
          {liveSession && (
            <button
              type="button"
              className="mode-kicker live-badge"
              onClick={onOpenLiveStage}
              data-tip={bi(
                '切换到实时画面控制坞（黑屏遮罩 / 切声音 / 切窗口）',
                'Open live stage controls (privacy mask / audio / switch source)',
              )}
            >
              <span className="pulse-dot ring" />
              {bi(`控制舞台 · ${webViewers} 端在线`, `Live Stage · ${webViewers} online`)}
            </button>
          )}
          <span
            className="mode-kicker"
            data-tip={bi(
              '一次性会话短码 + 同源校验，停投立即返回 404',
              'One-time token + same-origin check; returns 404 immediately on stop',
            )}
          >
            WebSocket-fMP4 · 200~800 ms
          </span>
        </div>
      </div>

      {liveSession ? (
        <div className="cinema-drop solid">
          <div className="qr-box" dangerouslySetInnerHTML={{ __html: liveSession.qrSvg }} />

          <div style={{ display: 'flex', alignItems: 'center', gap: 8, maxWidth: '100%' }}>
            <code className="url-code num">{webUrlDisplay}</code>
            <button
              type="button"
              className="cta-pill"
              style={{ height: 34, padding: '0 16px', fontSize: 12.5 }}
              onClick={() => void handleCopy()}
            >
              {copied ? bi('已复制', 'Copied') : bi('复制', 'Copy')}
            </button>
          </div>

          <div className="dock">
            <button
              type="button"
              className="dock-btn"
              onClick={() => void onRotateToken()}
              data-tip={bi(
                '立即作废旧短链并生成全新一次性观看口令',
                'Revoke old URL immediately and generate a new one-time token',
              )}
            >
              {bi('刷新短码', 'New Token')}
            </button>
            <button
              type="button"
              className="dock-btn active"
              onClick={onOpenLiveStage}
              data-tip={bi(
                '进入实时预览与黑屏遮罩悬浮控制坞',
                'Open live preview and privacy mask controls',
              )}
            >
              {bi('实时控制', 'Live Stage')}
            </button>
            <button
              type="button"
              className="dock-btn danger"
              onClick={() => void onStopLive()}
              data-tip={bi(
                '停止网页免装推流并立即吊销访问短链',
                'Stop web stream and revoke link immediately',
              )}
            >
              {bi('停止', 'Stop')}
            </button>
          </div>
        </div>
      ) : (
        <div className="cinema-drop solid">
          <svg viewBox="0 0 21 21" width="96" height="96" shapeRendering="crispEdges" aria-hidden="true">
            <rect width="21" height="21" fill="#ffffff" rx="2" />
            <path
              fill="#0f172a"
              d="M1,1h7v7h-7z M2,2v5h5v-5z M3,3h3v3h-3z M13,1h7v7h-7z M14,2v5h5v-5z M15,3h3v3h-3z M1,13h7v7h-7z M2,14v5h5v-5z M3,15h3v3h-3z M9,2h1v3h-1z M11,1h1v4h-1z M9,9h4v2h-4z M14,9h6v2h-6z M1,9h5v2h-5z M9,13h4v3h-4z M15,13h5v3h-5z M10,17h4v3h-4z M16,17h4v3h-4z"
            />
          </svg>

          <div style={{ fontSize: 14, fontWeight: 600 }} className="num">
            {bi('物理局域网地址：', 'Host LAN IP: ')}
            {hostLanIp ?? bi('未检测到物理网卡', 'No physical NIC detected')}
          </div>

          <div style={{ fontSize: 12, color: 'var(--muted)', textAlign: 'center', maxWidth: 380 }}>
            {bi(
              '电视、投影或平板浏览器打开一次性短链，按确认键即可有声全屏低延迟观看，无需安装任何 App。',
              'Open the one-time LAN link in any TV, projector, or tablet browser for instant fullscreen audio playback — no app required.',
            )}
          </div>

          <button
            type="button"
            className="cta-pill"
            disabled={starting || !hostLanIp}
            onClick={() => void onStartQuickWeb()}
          >
            {starting
              ? bi('正在启动编码服务…', 'Starting encoder…')
              : bi('开启免装网页码（主显示器）', 'Start Web Cast (Primary Display)')}
          </button>
        </div>
      )}
    </section>
  );
}
