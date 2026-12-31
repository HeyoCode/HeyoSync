import { useEffect, useRef, useState, type FormEvent } from 'react';
import gsap from 'gsap';
import { getBrandSvg } from '../assets/tv-brands';
import { useI18n } from '../i18n';
import type { TvDevice } from '../types/ipc';

interface TvPillProps {
  devices: TvDevice[];
  selectedDevice: TvDevice | null;
  isLive: boolean;
  scanning: boolean;
  onSelect: (deviceId: string) => void;
  onScan: () => void;
  onAddManualIp: (ip: string) => Promise<boolean>;
}

function getDeviceStatus(dev: TvDevice | null, isLive: boolean, isEn: boolean) {
  if (!dev) return { label: isEn ? 'No TV' : '未发现电视', dot: 'off' as const };
  if (isLive) return { label: isEn ? 'Casting' : '投屏中', dot: 'ring' as const };
  if (dev.appOnline) return { label: isEn ? 'TV App Ready' : '增强端就绪', dot: 'ring' as const };
  if (dev.hasTvApp && dev.adbAuthorized) return { label: isEn ? 'Wakeable' : '可唤醒', dot: 'idle' as const };
  if (dev.dlnaAvTransport) return { label: isEn ? 'DLNA Ready' : 'DLNA 免装', dot: 'idle' as const };
  if (dev.adbLegacyPort || dev.adbTlsPair) return { label: isEn ? 'ADB Ready' : '可装端', dot: 'off' as const };
  return { label: isEn ? 'Saved' : '已记录', dot: 'off' as const };
}

function getDeviceTag(dev: TvDevice, isEn: boolean): string {
  const parts: string[] = [dev.ip];
  if (dev.dlnaAvTransport) parts.push('DLNA');
  if (dev.appOnline) parts.push(isEn ? 'TV App' : '增强端');
  else if (dev.adbLegacyPort) parts.push(`ADB:${dev.adbLegacyPort}`);
  else if (dev.adbTlsPair) parts.push(isEn ? 'ADB Pair' : 'ADB配对');
  return parts.join(' · ');
}

export function TvPill({
  devices,
  selectedDevice,
  isLive,
  scanning,
  onSelect,
  onScan,
  onAddManualIp,
}: TvPillProps) {
  const { bi, isEn } = useI18n();
  const [open, setOpen] = useState(false);
  const [manualIp, setManualIp] = useState('');
  const [adding, setAdding] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

  // 点击外部或按 Escape 收起胶囊选单
  useEffect(() => {
    if (!open) return;
    const onClickOutside = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onClickOutside);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onClickOutside);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  // GSAP 弹性弹出动效（遵循 prefers-reduced-motion 与 context 清理）
  useEffect(() => {
    if (!open || !popRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.fromTo(
        popRef.current,
        { y: -8, scale: 0.96, opacity: 0 },
        { y: 0, scale: 1, opacity: 1, duration: 0.24, ease: 'power3.out' },
      );
    }, wrapRef);
    return () => ctx.revert();
  }, [open]);

  const status = getDeviceStatus(selectedDevice, isLive, isEn);
  const pillSvg = getBrandSvg(selectedDevice?.brand ?? 'generic');

  const handleManualSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = manualIp.trim();
    if (!trimmed || adding) return;
    setAdding(true);
    const ok = await onAddManualIp(trimmed);
    setAdding(false);
    if (ok) {
      setManualIp('');
      setOpen(false);
    }
  };

  return (
    <div className="tv-pill-wrap" ref={wrapRef}>
      <button
        id="tvPillBtn"
        type="button"
        className={`tv-pill${isLive ? ' live' : ''}`}
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        data-tip={
          selectedDevice
            ? bi(
                `${selectedDevice.name} (${selectedDevice.ip}) · 点击切换或手动输入 IP`,
                `${selectedDevice.name} (${selectedDevice.ip}) · Click to switch or enter IP`,
              )
            : bi('点击扫描局域网电视或手动输入电视 IP', 'Click to scan LAN TVs or add IP manually')
        }
      >
        <span
          className="logo-chip"
          dangerouslySetInnerHTML={{ __html: pillSvg }}
        />
        <span className="tv-pill-name">
          {selectedDevice
            ? selectedDevice.name
            : scanning
              ? bi('正在发现电视…', 'Scanning TVs…')
              : bi('选择局域网电视', 'Select LAN TV')}
        </span>
        <span className="tv-pill-stat num">
          <span className={`pulse-dot ${status.dot}`} />
          <span>{scanning && !selectedDevice ? bi('扫描中', 'Scanning') : status.label}</span>
        </span>
        <svg
          width="14"
          height="14"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.8"
          style={{
            color: 'var(--muted)',
            transform: open ? 'rotate(180deg)' : 'none',
            transition: 'transform 180ms ease',
            flexShrink: 0,
          }}
        >
          <path d="M4.5 6.5L8 10l3.5-3.5" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>

      {open && (
        <div className="tv-popover" ref={popRef} role="dialog" aria-label={bi('局域网电视列表', 'LAN TV List')}>
          <div className="tv-pop-head">
            <span>{bi(`局域网发现 ${devices.length} 台`, `${devices.length} TV(s) Found`)}</span>
            <button
              type="button"
              onClick={onScan}
              disabled={scanning}
              style={{
                color: 'var(--accent)',
                fontWeight: 600,
                display: 'inline-flex',
                alignItems: 'center',
                gap: 4,
              }}
            >
              <svg
                width="12"
                height="12"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2.3"
                className={scanning ? 'spin' : undefined}
              >
                <path d="M21 12a9 9 0 1 1-2.64-6.36" strokeLinecap="round" />
                <path d="M21 3v6h-6" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
              {scanning ? bi('扫描中', 'Scanning') : bi('扫描', 'Scan')}
            </button>
          </div>

          <div className="tv-pop-list">
            {devices.length === 0 ? (
              <div className="tv-pop-empty">
                {scanning
                  ? bi('正在探测有线与 Wi-Fi 同网段电视…', 'Scanning wired & Wi-Fi TVs on LAN…')
                  : bi('暂未发现电视，可点击扫描或在下方输入 IP', 'No TV found. Click Scan or add IP below')}
              </div>
            ) : (
              devices.map((dev) => {
                const st = getDeviceStatus(dev, isLive && selectedDevice?.id === dev.id, isEn);
                return (
                  <button
                    key={dev.id}
                    type="button"
                    className={`tv-option${selectedDevice?.id === dev.id ? ' selected' : ''}`}
                    onClick={() => {
                      onSelect(dev.id);
                      setOpen(false);
                    }}
                  >
                    <span className="tv-opt-left">
                      <span
                        className="logo-chip"
                        dangerouslySetInnerHTML={{ __html: getBrandSvg(dev.brand) }}
                      />
                      <span style={{ minWidth: 0 }}>
                        <div className="tv-opt-title">{dev.name}</div>
                        <div className="tv-opt-tag num">{getDeviceTag(dev, isEn)}</div>
                      </span>
                    </span>
                    <span className={`pulse-dot ${st.dot}`} />
                  </button>
                );
              })
            )}
          </div>

          <form className="manual-ip-row" onSubmit={handleManualSubmit}>
            <input
              type="text"
              className="manual-ip-input num"
              placeholder={bi('手动添加电视 IP，如 192.168.1.42', 'Add TV IP manually, e.g. 192.168.1.42')}
              value={manualIp}
              onChange={(e) => setManualIp(e.target.value)}
              aria-label={bi('手动添加电视 IP', 'Add TV IP manually')}
            />
            <button
              type="submit"
              className="manual-ip-btn"
              disabled={adding || !manualIp.trim()}
            >
              {adding ? bi('探测…', 'Probing…') : '+ IP'}
            </button>
          </form>
        </div>
      )}
    </div>
  );
}
