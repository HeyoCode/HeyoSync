import { useEffect, useRef } from 'react';

/**
 * 全站悬浮轻提示（基于任意元素的 data-tip 属性）
 * 核心设计原则：主界面保持极简零长句，所有技术细节按需悬浮呈现
 */
export function TooltipProvider() {
  const tipRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const tipEl = tipRef.current;
    if (!tipEl) return;
    let activeHost: HTMLElement | null = null;

    const showTip = (target: HTMLElement) => {
      const text = target.getAttribute('data-tip');
      if (!text) return;
      activeHost = target;
      tipEl.textContent = text;
      const r = target.getBoundingClientRect();
      const tipW = tipEl.offsetWidth || 240;
      const tipH = tipEl.offsetHeight || 34;
      const left = Math.min(
        Math.max(10, window.innerWidth - tipW - 10),
        Math.max(10, r.left + r.width / 2 - tipW / 2),
      );
      const top = r.top >= tipH + 14 ? r.top - tipH - 8 : r.bottom + 8;
      tipEl.style.left = `${left}px`;
      tipEl.style.top = `${top}px`;
      tipEl.classList.add('show');
    };

    const hideTip = () => {
      activeHost = null;
      tipEl.classList.remove('show');
    };

    const onOver = (e: PointerEvent) => {
      const host = (e.target as HTMLElement | null)?.closest<HTMLElement>('[data-tip]');
      if (host) {
        showTip(host);
      } else if (activeHost) {
        hideTip();
      }
    };

    const onOut = (e: PointerEvent) => {
      const from = (e.target as HTMLElement | null)?.closest<HTMLElement>('[data-tip]');
      const to = (e.relatedTarget as HTMLElement | null)?.closest<HTMLElement>('[data-tip]');
      if ((from && from !== to) || (activeHost && !activeHost.isConnected)) {
        hideTip();
      }
    };

    document.addEventListener('pointerover', onOver);
    document.addEventListener('pointerout', onOut);
    document.addEventListener('pointerdown', hideTip);
    document.addEventListener('keydown', hideTip);
    document.addEventListener('wheel', hideTip, { passive: true });
    document.addEventListener('scroll', hideTip, true);
    window.addEventListener('blur', hideTip);
    return () => {
      document.removeEventListener('pointerover', onOver);
      document.removeEventListener('pointerout', onOut);
      document.removeEventListener('pointerdown', hideTip);
      document.removeEventListener('keydown', hideTip);
      document.removeEventListener('wheel', hideTip);
      document.removeEventListener('scroll', hideTip, true);
      window.removeEventListener('blur', hideTip);
    };
  }, []);

  return <div className="tooltip" ref={tipRef} role="tooltip" />;
}
