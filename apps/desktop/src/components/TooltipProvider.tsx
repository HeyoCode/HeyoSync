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

    const showTip = (target: HTMLElement) => {
      const text = target.getAttribute('data-tip');
      if (!text) return;
      tipEl.textContent = text;
      const r = target.getBoundingClientRect();
      const left = Math.min(
        window.innerWidth - 266,
        Math.max(10, r.left + r.width / 2 - 120),
      );
      const top = r.top > 56 ? r.top - 42 : r.bottom + 10;
      tipEl.style.left = `${left}px`;
      tipEl.style.top = `${top}px`;
      tipEl.classList.add('show');
    };

    const hideTip = () => {
      tipEl.classList.remove('show');
    };

    const onOver = (e: PointerEvent) => {
      const host = (e.target as HTMLElement | null)?.closest<HTMLElement>('[data-tip]');
      if (host) showTip(host);
    };

    const onOut = (e: PointerEvent) => {
      const from = (e.target as HTMLElement | null)?.closest<HTMLElement>('[data-tip]');
      const to = (e.relatedTarget as HTMLElement | null)?.closest<HTMLElement>('[data-tip]');
      if (from && from !== to) hideTip();
    };

    const onDown = () => hideTip();

    document.addEventListener('pointerover', onOver);
    document.addEventListener('pointerout', onOut);
    document.addEventListener('pointerdown', onDown);
    return () => {
      document.removeEventListener('pointerover', onOver);
      document.removeEventListener('pointerout', onOut);
      document.removeEventListener('pointerdown', onDown);
    };
  }, []);

  return <div className="tooltip" ref={tipRef} role="tooltip" />;
}
