import { useEffect, useState, type RefObject } from 'react';
import { useI18n } from '../i18n';

interface SpotlightTourProps {
  open: boolean;
  windowRef: RefObject<HTMLDivElement | null>;
  onClose: () => void;
}

const TOUR_STEPS = [
  {
    sel: '#tvPillBtn',
    titleZh: '一触切换局域网电视',
    titleEn: 'Switch LAN TVs in One Click',
    descZh: '顶部灵动胶囊自动识别电视品牌与在线状态，支持一键扫描或手动添加 IP。',
    descEn: 'The top pill auto-detects TV brands on your LAN, with 1-click scan or manual IP input.',
  },
  {
    sel: '#homeView',
    titleZh: '三种核心投屏直达',
    titleEn: 'Three Casting Modes Ready',
    descZh: '支持原生 2K/4K 实时投屏、4K 原画推影片与浏览器免装网页码，按场景一键直达。',
    descEn: 'Jump straight into native 2K/4K live screen cast, 4K movie push, or zero-install Web Cast.',
  },
  {
    sel: '#adbBtn',
    titleZh: '免 U 盘 ADB 远程装端',
    titleEn: '1-Click Remote ADB Deploy',
    descZh: '支持传统 5555 与 Android 11+ 无线配对码，无需 U 盘一键推送并自动拉起电视端。',
    descEn: 'Supports legacy 5555 and Android 11+ pairing code to push & launch HeyoSync TV remotely.',
  },
];

export function SpotlightTour({ open, windowRef, onClose }: SpotlightTourProps) {
  const { bi } = useI18n();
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
    <div className="tour-overlay" role="dialog" aria-label={bi('交互引导', 'Quick Tour')}>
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
        <div className="tour-title">{bi(step.titleZh, step.titleEn)}</div>
        <div className="tour-desc">{bi(step.descZh, step.descEn)}</div>
        <div className="tour-foot">
          <button
            type="button"
            onClick={onClose}
            style={{ fontSize: 12.5, color: 'var(--muted)' }}
          >
            {bi('跳过', 'Skip')}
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
            {isLast ? bi('完成体验', 'Done') : bi('下一步', 'Next')}
          </button>
        </div>
      </div>
    </div>
  );
}
