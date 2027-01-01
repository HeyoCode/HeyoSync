import { useEffect, useRef, useState } from 'react';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import {
  api,
  formatBytes,
  isTauriRuntime,
  type DeployProgress,
  type EmbeddedApkInfo,
  type TvDevice,
} from '../types/ipc';

interface AdbModalProps {
  open: boolean;
  selectedDevice: TvDevice | null;
  onClose: () => void;
  onToast: (msg: string, isErr?: boolean) => void;
}

function parseHostPort(raw: string, fallbackPort: number): { ip: string; port: number } | null {
  const cleaned = raw.replace(/\s+/g, '');
  if (!cleaned) return null;
  const parts = cleaned.split(':');
  const ip = parts[0];
  const port = parts[1] ? Number(parts[1]) : fallbackPort;
  if (!ip || !Number.isInteger(port) || port < 1 || port > 65535) return null;
  return { ip, port };
}

export function AdbModal({ open, selectedDevice, onClose, onToast }: AdbModalProps) {
  const { bi } = useI18n();
  const [mode, setMode] = useState<'5555' | 'tls'>('5555');
  const [legacyTarget, setLegacyTarget] = useState('');
  const [tlsPairAddr, setTlsPairAddr] = useState('');
  const [pairCode, setPairCode] = useState('');
  const [tlsConnPort, setTlsConnPort] = useState('');
  const [apkInfo, setApkInfo] = useState<EmbeddedApkInfo | null>(null);
  const [deploying, setDeploying] = useState(false);
  const [progress, setProgress] = useState<DeployProgress>({
    stage: 'idle',
    percent: 0,
    message: bi('就绪', 'Ready'),
  });
  const maskRef = useRef<HTMLDivElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const closeTimerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (closeTimerRef.current !== null) {
        window.clearTimeout(closeTimerRef.current);
      }
    },
    [],
  );

  useEffect(() => {
    if (!open) return;
    if (selectedDevice) {
      setLegacyTarget(`${selectedDevice.ip}:${selectedDevice.adbLegacyPort ?? 5555}`);
      setTlsPairAddr(
        selectedDevice.adbTlsPair
          ? `${selectedDevice.ip}:${selectedDevice.adbTlsPair}`
          : `${selectedDevice.ip}:`,
      );
      setTlsConnPort(
        selectedDevice.adbTlsConn ? String(selectedDevice.adbTlsConn) : '',
      );
      if (selectedDevice.adbTlsPair && !selectedDevice.adbLegacyPort) {
        setMode('tls');
      } else {
        setMode('5555');
      }
    }
    if (isTauriRuntime()) {
      api
        .getEmbeddedApkInfo()
        .then((info) => {
          setApkInfo(info);
          setProgress({
            stage: 'idle',
            percent: 0,
            message: info.available
              ? bi(
                  `内嵌 TV 接收端 v${info.versionName} (${formatBytes(info.sizeBytes)}) · 就绪`,
                  `Embedded TV App v${info.versionName} (${formatBytes(info.sizeBytes)}) · Ready`,
                )
              : bi(
                  '未检测到内嵌 APK，请先运行 build-embed-apk.ps1',
                  'Embedded APK missing. Run build-embed-apk.ps1 first',
                ),
          });
        })
        .catch(() => {});
    }
  }, [open, selectedDevice]);

  useEffect(() => {
    if (!open || !isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    api
      .onAdbProgress((p) => {
        if (!disposed) setProgress(p);
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !deploying) onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open, deploying, onClose]);

  useEffect(() => {
    if (!open || !cardRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.from(cardRef.current, {
        scale: 0.97,
        y: 10,
        duration: 0.22,
        ease: 'power3.out',
        clearProps: 'transform',
      });
    }, maskRef);
    return () => ctx.revert();
  }, [open]);

  if (!open) return null;

  const handleDeploy = async () => {
    if (!isTauriRuntime()) {
      onToast(bi('请在桌面端应用内执行远程 ADB 安装', 'Run remote ADB deploy inside the desktop app'), true);
      return;
    }
    if (deploying) return;

    let req: {
      mode: '5555' | 'tls';
      ip: string;
      port: number;
      pairPort?: number | null;
      pairCode?: string | null;
    };

    if (mode === '5555') {
      const parsed = parseHostPort(legacyTarget, 5555);
      if (!parsed) {
        onToast(
          bi('请输入有效的电视 IP 与端口（如 192.168.1.83:5555）', 'Enter a valid TV IP:port (e.g. 192.168.1.83:5555)'),
          true,
        );
        return;
      }
      req = { mode: '5555', ip: parsed.ip, port: parsed.port };
    } else {
      const pairParsed = parseHostPort(tlsPairAddr, 0);
      const connPortNum = Number(tlsConnPort.trim());
      if (!pairParsed || !Number.isInteger(connPortNum) || connPortNum < 1 || connPortNum > 65535) {
        onToast(
          bi(
            '请填全无线调试的 IP:配对端口、6 位配对码以及无线调试连接端口',
            'Please enter pairing IP:port, 6-digit code, and wireless debugging port',
          ),
          true,
        );
        return;
      }
      req = {
        mode: 'tls',
        ip: pairParsed.ip,
        port: connPortNum,
        pairPort: pairParsed.port > 0 ? pairParsed.port : null,
        pairCode: pairCode.trim() || null,
      };
    }

    setDeploying(true);
    setProgress({ stage: 'init', percent: 6, message: bi('正在连接电视 ADB 服务…', 'Connecting to TV ADB…') });
    try {
      const res = await api.adbDeployTv(req);
      onToast(res.message);
      if (closeTimerRef.current !== null) window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = window.setTimeout(() => {
        closeTimerRef.current = null;
        onClose();
      }, 1000);
    } catch (err) {
      const msg = String(err);
      setProgress({ stage: 'error', percent: 0, message: msg });
      onToast(msg, true);
    } finally {
      setDeploying(false);
    }
  };

  return (
    <div
      className="modal-mask"
      ref={maskRef}
      role="dialog"
      aria-label={bi('ADB 远程安装电视端', '1-Click ADB Deploy')}
      onClick={(e) => {
        if (e.target === maskRef.current && !deploying) onClose();
      }}
    >
      <div className="modal-card" ref={cardRef}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <strong style={{ fontSize: 15.5 }}>{bi('ADB 一键安装电视端', '1-Click ADB TV Deploy')}</strong>
          <button
            type="button"
            className="circle-btn"
            disabled={deploying}
            onClick={onClose}
            aria-label={bi('关闭', 'Close')}
          >
            ✕
          </button>
        </div>

        <div className="seg-pill">
          <button
            type="button"
            className={mode === '5555' ? 'active' : ''}
            disabled={deploying}
            onClick={() => setMode('5555')}
            data-tip={bi(
              '适用于绝大多数小米、海信、TCL、索尼、当贝等国产与经典安卓电视',
              'For most Android TVs (Xiaomi, Hisense, TCL, Sony, etc.) with port 5555',
            )}
          >
            {bi('传统 5555', 'Legacy 5555')}
          </button>
          <button
            type="button"
            className={mode === 'tls' ? 'active' : ''}
            disabled={deploying}
            onClick={() => setMode('tls')}
            data-tip={bi(
              '适用于 Android 11+ / Google TV 无线调试 6 位配对码（TLS 1.3 + SPAKE2）',
              'For Android 11+ / Google TV Wireless Debugging 6-digit code (TLS 1.3 + SPAKE2)',
            )}
          >
            {bi('Android 11+ 配对码', 'Android 11+ Pairing')}
          </button>
        </div>

        {mode === '5555' ? (
          <input
            className="mini-input num"
            value={legacyTarget}
            disabled={deploying}
            onChange={(e) => setLegacyTarget(e.target.value)}
            placeholder="192.168.1.83:5555"
            aria-label={bi('电视 ADB 地址', 'TV ADB address')}
          />
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ display: 'grid', gridTemplateColumns: '1.35fr 1fr', gap: 8 }}>
              <input
                className="mini-input num"
                value={tlsPairAddr}
                disabled={deploying}
                onChange={(e) => setTlsPairAddr(e.target.value)}
                placeholder={bi('配对 IP:端口 (可留空跳过配对)', 'Pairing IP:Port (optional)')}
                aria-label={bi('无线配对地址与端口', 'Wireless pairing IP and port')}
              />
              <input
                className="mini-input num"
                value={pairCode}
                disabled={deploying}
                onChange={(e) => setPairCode(e.target.value)}
                placeholder={bi('6 位配对码', '6-digit code')}
                maxLength={6}
                aria-label={bi('6 位配对码', '6-digit pairing code')}
              />
            </div>
            <input
              className="mini-input num"
              value={tlsConnPort}
              disabled={deploying}
              onChange={(e) => setTlsConnPort(e.target.value)}
              placeholder={bi(
                '无线调试主界面显示的动态连接端口（如 41823）',
                'Wireless debugging connect port (e.g. 41823)',
              )}
              aria-label={bi('无线调试连接端口', 'Wireless debugging connect port')}
            />
          </div>
        )}

        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'flex-start',
              gap: 8,
              fontSize: 12,
              color: 'var(--muted)',
            }}
          >
            <span
              style={
                progress.stage === 'error'
                  ? {
                      color: 'var(--danger)',
                      lineHeight: 1.45,
                      wordBreak: 'break-word',
                      flex: 1,
                    }
                  : {
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                      maxWidth: 290,
                    }
              }
              title={progress.message}
            >
              {progress.message}
            </span>
            <span className="num" style={{ flexShrink: 0 }}>{progress.percent}%</span>
          </div>
          <div
            style={{
              height: 6,
              borderRadius: 999,
              background: 'var(--bg-soft)',
              overflow: 'hidden',
            }}
          >
            <div
              style={{
                height: '100%',
                width: `${progress.percent}%`,
                background: progress.stage === 'error' ? 'var(--danger)' : 'var(--accent)',
                borderRadius: 999,
                transition: 'width 200ms ease',
              }}
            />
          </div>
        </div>

        <button
          type="button"
          className="cta-pill"
          style={{ width: '100%', justifyContent: 'center' }}
          disabled={deploying || (apkInfo !== null && !apkInfo.available)}
          onClick={() => void handleDeploy()}
          data-tip={bi(
            '推送后自动校验 SHA-256、安装、清理临时文件并拉起 HeyoSync TV',
            'Pushes APK, verifies SHA-256, installs, cleans temp file & launches HeyoSync TV',
          )}
        >
          {deploying ? bi('正在部署到电视…', 'Deploying to TV…') : bi('推送并自动拉起', 'Push & Launch TV App')}
        </button>
      </div>
    </div>
  );
}
