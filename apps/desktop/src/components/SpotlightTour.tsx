import { useEffect, useState, type RefObject } from 'react';

interface SpotlightTourProps {
  open: boolean;
  windowRef: RefObject<HTMLDivElement | null>;
  onClose: () => void;
}

const TOUR_STEPS = [
  {
    sel: '#tvPillBtn',
    title: '一触切换局域网电视',
    desc: '顶部灵动胶囊自动识别电视品牌与有线/Wi-Fi 状态，支持一键扫描或手动添加 IP。',
  },
  {
    sel: '#homeView',
    title: '三种核心投屏直达',
    desc: '零冗余菜单：直接推本地 4K 原画影片（免装 DLNA），后续还将解锁实时隐私投屏与网页免装码。',
  },
  {
    sel: '#adbBtn',
    title: '免 U 盘 ADB 远程装端',
    desc: '支持传统 5555 与 Android 11+ 无线配对码，内置加密推送与自动拉起电视端（Phase 3 解锁）。',
  },
];

export function SpotlightTour({ open, windowRef, onClose }: SpotlightTourProps) {
  const [stepIdx, setStepIdx] = useState(0);
  const [rect, setRect] = useState({
    spotLeft: 0,
    spotTop: 0,
    spotW: 0,
    spotH: 0,
    cardLeft: 20,
    cardTop: 80,
  });

  useEffect(() => {
    if (!open) {
      setStepIdx(0);
      return;
    }

    const updatePosition = () => {
      const winEl = windowRef.current;
      const target = document.querySelector<HTMLElement>(TOUR_STEPS[stepIdx].sel);
      if (!winEl || !target) return;
      const winR = winEl.getBoundingClientRect();
      const elR = target.getBoundingClientRect();
      const pad = 6;
      const spotLeft = elR.left - winR.left - pad;
      const spotTop = elR.top - winR.top - pad;
      const spotW = elR.width + pad * 2;
      const spotH = elR.height + pad * 2;

      const below = elR.bottom - winR.top + 16;
      const cardTop = below + 150 < winR.height ? below : Math.max(16, elR.top - winR.top - 154);
      const cardLeft = Math.min(
        winR.width - 284,
        Math.max(16, elR.left - winR.left + elR.width / 2 - 134),
      );
      setRect({ spotLeft, spotTop, spotW, spotH, cardLeft, cardTop });
    };

    const timer = window.setTimeout(updatePosition, 30);
    window.addEventListener('resize', updatePosition);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('resize', updatePosition);
      document.removeEventListener('keydown', onKey);
    };
  }, [open, stepIdx, windowRef, onClose]);

  if (!open) return null;

  const step = TOUR_STEPS[stepIdx];
  const isLast = stepIdx === TOUR_STEPS.length - 1;

  return (
    <div className="tour-overlay" role="dialog" aria-label="交互引导">
      <div
        className="tour-spot"
        style={{
          left: rect.spotLeft,
          top: rect.spotTop,
          width: rect.spotW,
          height: rect.spotH,
        }}
      />
      <div
        className="tour-card"
        style={{ left: rect.cardLeft, top: rect.cardTop }}
      >
        <span className="tour-step-tag">
          {stepIdx + 1} / {TOUR_STEPS.length}
        </span>
        <div className="tour-title">{step.title}</div>
        <div className="tour-desc">{step.desc}</div>
        <div className="tour-foot">
          <button
            type="button"
            onClick={onClose}
            style={{ fontSize: 12.5, color: 'var(--muted)' }}
          >
            跳过
          </button>
          <button
            type="button"
            className="cta-pill"
            style={{ height: 30, padding: '0 14px', fontSize: 12.5 }}
            onClick={() => {
              if (isLast) onClose();
              else setStepIdx((i) => i + 1);
            }}
          >
            {isLast ? '完成体验' : '下一步'}
          </button>
        </div>
      </div>
    </div>
  );
}
