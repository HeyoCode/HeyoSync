import { useEffect, useMemo, useRef, useState } from 'react';
import gsap from 'gsap';
import { getBrandSvg, type BrandSlug } from '../assets/tv-brands';
import {
  ADB_BRAND_GUIDES,
  classifyAdbError,
  getGuideById,
  getUnsupportedSystemInfo,
  localizeAdbError,
  localizeAdbProgress,
  localizeAdbResultMessage,
  resolveInitialGuideId,
  type AdbErrorCategory,
  type AdbGuideId,
  type BiText,
} from '../data/adbGuides';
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
  onSwitchCastMode?: (target: 'cinema' | 'web') => void;
}

type ModalStep = 'unsupported' | 'guide' | 'deploy';

interface ProbeState {
  status: 'idle' | 'probing' | 'ready' | 'closed' | 'timeout' | 'error';
  ip?: string;
  port?: number;
  latencyMs?: number | null;
  detail?: BiText;
}

/** 严格校验标准点分十进制 IPv4 地址（0..=255 四段，拒绝前导零混淆与越界） */
function isValidIpv4(ip: string): boolean {
  const segs = ip.split('.');
  if (segs.length !== 4) return false;
  return segs.every((seg) => {
    if (!/^(?:0|[1-9]\d{0,2})$/.test(seg)) return false;
    const n = Number(seg);
    return n >= 0 && n <= 255;
  });
}

function parseStrictPort(raw: string): number | null {
  if (!/^\d+$/.test(raw)) return null;
  const n = Number(raw);
  return Number.isInteger(n) && n >= 1 && n <= 65535 ? n : null;
}

function parseHostPort(raw: string, fallbackPort: number): { ip: string; port: number } | null {
  const cleaned = raw.replace(/\s+/g, '');
  if (!cleaned) return null;
  const parts = cleaned.split(':');
  if (parts.length > 2) return null;
  const ip = parts[0];
  if (!isValidIpv4(ip)) return null;
  const port = parts[1] ? parseStrictPort(parts[1]) : fallbackPort;
  if (port === null || port < 1 || port > 65535) return null;
  return { ip, port };
}

type TlsParseResult =
  | {
      ok: true;
      ip: string;
      connPort: number;
      pairPort: number | null;
      pairCode: string | null;
    }
  | {
      ok: false;
      reason: BiText;
    };

/**
 * 解析 Android 11+ 无线调试表单：
 * - 支持「首次配对」（填 IP:配对端口 + 6 位数字配对码 + 主界面连接端口）
 * - 支持「已配对跳过」（仅填 IP 或留空继承当前选中电视 IP，配对端口与配对码同时为空 + 主界面连接端口）
 */
function parseTlsTarget(
  rawPairAddr: string,
  rawPairCode: string,
  rawConnPort: string,
  fallbackIp?: string | null,
): TlsParseResult {
  const connPort = parseStrictPort(rawConnPort.trim());
  if (connPort === null) {
    return {
      ok: false,
      reason: {
        zh: '请填写无线调试主界面显示的动态连接端口（1~65535，如 41823）',
        en: 'Enter a valid Wireless Debugging connect port (1–65535, e.g. 41823)',
      },
    };
  }

  const cleanedAddr = rawPairAddr.replace(/\s+/g, '');
  let ip = '';
  let pairPort: number | null = null;

  if (!cleanedAddr) {
    if (fallbackIp && isValidIpv4(fallbackIp)) {
      ip = fallbackIp;
    } else {
      return {
        ok: false,
        reason: {
          zh: '请输入电视 IPv4 地址（首次配对填 IP:配对端口，已配对仅填电视 IP）',
          en: 'Enter TV IPv4 address (IP:PairPort for first pairing, or IP only if already paired)',
        },
      };
    }
  } else {
    const parts = cleanedAddr.split(':');
    if (parts.length > 2 || !isValidIpv4(parts[0])) {
      return {
        ok: false,
        reason: {
          zh: '请输入合法的电视 IPv4 地址（格式：192.168.1.58:37123 或 192.168.1.58）',
          en: 'Enter a valid TV IPv4 address (e.g. 192.168.1.58:37123 or 192.168.1.58)',
        },
      };
    }
    ip = parts[0];
    if (parts.length === 2 && parts[1] !== '') {
      const parsedPair = parseStrictPort(parts[1]);
      if (parsedPair === null) {
        return {
          ok: false,
          reason: {
            zh: '无线配对端口无效（需为 1~65535；若已配对过请删去冒号与配对端口，仅保留电视 IP）',
            en: 'Invalid pairing port (1–65535; if already paired, keep only the TV IP)',
          },
        };
      }
      pairPort = parsedPair;
    }
  }

  const code = rawPairCode.replace(/\s+/g, '');
  const hasPairPort = pairPort !== null;
  const hasCode = code.length > 0;

  if (hasPairPort && !/^\d{6}$/.test(code)) {
    return {
      ok: false,
      reason: {
        zh: '已填写配对端口，请同时输入电视弹窗上的 6 位数字配对码（若已配对过请删掉配对端口，仅保留电视 IP）',
        en: 'Pairing port is set — please also enter the 6-digit pairing code (or keep only the TV IP if already paired)',
      },
    };
  }
  if (!hasPairPort && hasCode) {
    return {
      ok: false,
      reason: {
        zh: '已输入 6 位配对码，请在左侧一并填写「IP:配对端口」（如 192.168.1.58:37123）',
        en: '6-digit code entered — please include the Pairing Port on the left (e.g. 192.168.1.58:37123)',
      },
    };
  }

  return {
    ok: true,
    ip,
    connPort,
    pairPort,
    pairCode: hasCode ? code : null,
  };
}

export function AdbModal({
  open,
  selectedDevice,
  onClose,
  onToast,
  onSwitchCastMode,
}: AdbModalProps) {
  const { bi, isEn } = useI18n();
  const pickText = (t: BiText) => (isEn ? t.en : t.zh);

  const [step, setStep] = useState<ModalStep>('guide');
  const [step2Unlocked, setStep2Unlocked] = useState(false);
  const [guideId, setGuideId] = useState<AdbGuideId>('generic-box');
  const [brandPickerOpen, setBrandPickerOpen] = useState(false);
  const [autoReadySkipped, setAutoReadySkipped] = useState(false);
  const [probeState, setProbeState] = useState<ProbeState>({ status: 'idle' });

  const [mode, setMode] = useState<'5555' | 'tls'>('5555');
  const [legacyTarget, setLegacyTarget] = useState('');
  const [tlsPairAddr, setTlsPairAddr] = useState('');
  const [pairCode, setPairCode] = useState('');
  const [tlsConnPort, setTlsConnPort] = useState('');
  const [apkInfo, setApkInfo] = useState<EmbeddedApkInfo | null>(null);
  const [deploying, setDeploying] = useState(false);
  const [deployErrorKind, setDeployErrorKind] = useState<AdbErrorCategory | null>(null);
  const [rawErrorMsg, setRawErrorMsg] = useState<string | null>(null);
  const [progress, setProgress] = useState<DeployProgress>({
    stage: 'idle',
    percent: 0,
    message: 'Ready',
  });

  const maskRef = useRef<HTMLDivElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const closeTimerRef = useRef<number | null>(null);
  const stepJumpTimerRef = useRef<number | null>(null);
  const probeSeqRef = useRef(0);
  const openRef = useRef(open);
  const deployingRef = useRef(false);
  const userInteractedRef = useRef(false);
  const modeTouchedInStep2Ref = useRef(false);
  const previousFocusRef = useRef<HTMLElement | null>(null);

  openRef.current = open;
  deployingRef.current = deploying;

  const clearTimers = () => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
    if (stepJumpTimerRef.current !== null) {
      window.clearTimeout(stepJumpTimerRef.current);
      stepJumpTimerRef.current = null;
    }
  };

  useEffect(
    () => () => {
      probeSeqRef.current += 1;
      clearTimers();
    },
    [],
  );

  const unsupportedInfo = useMemo(
    () => getUnsupportedSystemInfo(selectedDevice?.brand),
    [selectedDevice?.brand],
  );
  const currentGuide = useMemo(() => getGuideById(guideId), [guideId]);

  const currentBrandLogo = useMemo(() => {
    const devBrand = selectedDevice?.brand;
    const cnGroup: BrandSlug[] = ['konka', 'changhong', 'philips', 'panasonic', 'sharp'];
    let slug: BrandSlug = currentGuide.brandSlug;
    if (guideId === 'huawei' && devBrand === 'honor') {
      slug = 'honor';
    } else if (guideId === 'hisense' && devBrand === 'toshiba') {
      slug = 'toshiba';
    } else if (guideId === 'cn-android' && devBrand && cnGroup.includes(devBrand)) {
      slug = devBrand;
    }
    return getBrandSvg(slug);
  }, [guideId, selectedDevice?.brand, currentGuide.brandSlug]);

  // Step 1 显示与主动探测严格同源的目标 IP:Port
  const activeProbeTarget = useMemo(() => {
    return (
      parseHostPort(legacyTarget, 5555) ??
      (selectedDevice?.ip
        ? { ip: selectedDevice.ip, port: selectedDevice.adbLegacyPort ?? 5555 }
        : null)
    );
  }, [legacyTarget, selectedDevice?.ip, selectedDevice?.adbLegacyPort]);

  // 打开弹窗、关窗清理、或切换目标设备时：完整重置状态、分流与静默预检
  useEffect(() => {
    if (!open) {
      probeSeqRef.current += 1;
      clearTimers();
      setProbeState({ status: 'idle' });
      if (previousFocusRef.current && typeof previousFocusRef.current.focus === 'function') {
        previousFocusRef.current.focus();
        previousFocusRef.current = null;
      }
      return;
    }

    // 部署进行中，若后台 probe/scan 触发 snapshot 小幅刷新，绝不重置或打断活跃部署
    if (deployingRef.current) return;

    previousFocusRef.current = document.activeElement as HTMLElement | null;
    clearTimers();
    userInteractedRef.current = false;
    modeTouchedInStep2Ref.current = false;
    const mySeq = ++probeSeqRef.current;

    const initialGuide = resolveInitialGuideId(selectedDevice);
    setGuideId(initialGuide);
    setBrandPickerOpen(false);
    setDeployErrorKind(null);
    setRawErrorMsg(null);
    setPairCode('');
    setAutoReadySkipped(false);
    setStep2Unlocked(false);
    setProbeState({ status: 'idle' });
    setProgress({
      stage: 'idle',
      percent: 0,
      message: bi('就绪', 'Ready'),
    });

    if (selectedDevice) {
      const legacyPort = selectedDevice.adbLegacyPort ?? 5555;
      setLegacyTarget(`${selectedDevice.ip}:${legacyPort}`);
      setTlsPairAddr(
        selectedDevice.adbTlsPair
          ? `${selectedDevice.ip}:${selectedDevice.adbTlsPair}`
          : selectedDevice.ip,
      );
      setTlsConnPort(selectedDevice.adbTlsConn ? String(selectedDevice.adbTlsConn) : '');
      if (selectedDevice.adbTlsPair && !selectedDevice.adbLegacyPort) {
        setMode('tls');
      } else {
        setMode(getGuideById(initialGuide).recommendedMode);
      }
    } else {
      setLegacyTarget('');
      setTlsPairAddr('');
      setTlsConnPort('');
      setMode('5555');
    }

    if (isTauriRuntime()) {
      api
        .getEmbeddedApkInfo()
        .then((info) => {
          if (!openRef.current || mySeq !== probeSeqRef.current || deployingRef.current) return;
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

    // 实测已具备 Android ADB / HeyoSync TV 证据时，优先于品牌名推测，绝不误拦外接安卓盒子
    const hasAndroidEvidence = Boolean(
      selectedDevice?.adbLegacyPort ||
        selectedDevice?.adbTlsPair ||
        selectedDevice?.adbTlsConn ||
        selectedDevice?.adbAuthorized ||
        selectedDevice?.hasTvApp ||
        selectedDevice?.appOnline,
    );

    const blocked = getUnsupportedSystemInfo(selectedDevice?.brand);
    if (!hasAndroidEvidence && blocked) {
      setStep('unsupported');
      return;
    }

    // 仅当最近一次扫描/探测明确发现活跃 ADB 端口时才直接跳过教程进入 Step 2，避免历史 adbAuthorized 掩盖已关闭的 5555
    if (selectedDevice?.adbLegacyPort || selectedDevice?.adbTlsPair || selectedDevice?.adbTlsConn) {
      const readyPort =
        selectedDevice.adbLegacyPort ??
        selectedDevice.adbTlsConn ??
        selectedDevice.adbTlsPair ??
        5555;
      setAutoReadySkipped(true);
      setStep2Unlocked(true);
      setProbeState({
        status: 'ready',
        ip: selectedDevice.ip,
        port: readyPort,
        latencyMs: null,
      });
      setStep('deploy');
      return;
    }

    // 默认停在 Step 1 强提示与品牌教程；若存在目标 IP，后台静默探测一次 5555
    setStep('guide');
    if (selectedDevice?.ip && isTauriRuntime()) {
      const targetIp = selectedDevice.ip;
      api
        .probeAdbPort(targetIp, 5555)
        .then((res) => {
          if (!openRef.current || mySeq !== probeSeqRef.current || deployingRef.current) return;
          if (res.reachable) {
            setAutoReadySkipped(true);
            setStep2Unlocked(true);
            setProbeState({
              status: 'ready',
              ip: res.ip,
              port: res.port,
              latencyMs: res.latencyMs,
              detail: {
                zh: `已检测到 ${res.ip}:${res.port} 就绪（${res.latencyMs ?? 1} ms），可直接进入推送`,
                en: `ADB port ${res.ip}:${res.port} is open (${res.latencyMs ?? 1} ms) — ready to deploy`,
              },
            });
            if (!userInteractedRef.current) {
              setMode('5555');
              setStep('deploy');
            }
          }
        })
        .catch(() => {});
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, selectedDevice?.id]);

  // 订阅后端实时 ADB 部署进度（英文模式下自动本地化文案）
  useEffect(() => {
    if (!open || !isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    api
      .onAdbProgress((p) => {
        if (!disposed) {
          setProgress({
            ...p,
            message: localizeAdbProgress(p, isEn),
          });
        }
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
  }, [open, isEn]);

  // 弹窗打开或步骤切换后自动将键盘焦点移入弹窗内部主控元素
  useEffect(() => {
    if (!open) return;
    const raf = window.requestAnimationFrame(() => {
      const root = cardRef.current;
      if (!root) return;
      if (root.contains(document.activeElement)) return;
      const target =
        root.querySelector<HTMLElement>('input:not(:disabled)') ??
        root.querySelector<HTMLElement>('.cta-pill:not(:disabled)') ??
        root.querySelector<HTMLElement>('button:not(:disabled)');
      target?.focus();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [open, step]);

  // Escape 关闭 + Tab / Shift+Tab 模态框焦点闭环锁定（杜绝焦点击穿到背后主界面）
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (!deployingRef.current) {
          e.preventDefault();
          onClose();
        }
        return;
      }
      if (e.key === 'Tab' && cardRef.current) {
        const focusables = Array.from(
          cardRef.current.querySelectorAll<HTMLElement>(
            'button:not(:disabled), input:not(:disabled), [tabindex]:not([tabindex="-1"])',
          ),
        ).filter((el) => el.offsetParent !== null);
        if (focusables.length === 0) return;
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        const active = document.activeElement as HTMLElement | null;
        if (e.shiftKey) {
          if (!active || !cardRef.current.contains(active) || active === first) {
            e.preventDefault();
            last.focus();
          }
        } else if (!active || !cardRef.current.contains(active) || active === last) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open, onClose]);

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

  const handleSelectGuide = (nextId: AdbGuideId) => {
    userInteractedRef.current = true;
    modeTouchedInStep2Ref.current = false;
    probeSeqRef.current += 1;
    clearTimers();
    setGuideId(nextId);
    setBrandPickerOpen(false);
    const nextGuide = getGuideById(nextId);
    setMode(nextGuide.recommendedMode);
    if (nextGuide.recommendedMode === 'tls') {
      setProbeState({ status: 'idle' });
      setAutoReadySkipped(false);
    } else {
      setProbeState((prev) => (prev.status === 'ready' ? prev : { status: 'idle' }));
    }
  };

  const handleProbeNow = async () => {
    userInteractedRef.current = true;
    clearTimers();
    const target = activeProbeTarget;
    if (!target) {
      onToast(
        bi(
          '尚未选择电视，可点右侧按钮进入下一步手动输入电视 IP',
          'No TV selected yet — continue to Step 2 to enter its IP',
        ),
        false,
      );
      return;
    }
    if (!isTauriRuntime()) {
      setProbeState({
        status: 'closed',
        ip: target.ip,
        port: target.port,
        detail: {
          zh: '浏览器预览模式无法执行局域网端口探测',
          en: 'LAN port probe is unavailable in browser preview',
        },
      });
      return;
    }

    const mySeq = ++probeSeqRef.current;
    setProbeState({ status: 'probing', ip: target.ip, port: target.port });
    try {
      const res = await api.probeAdbPort(target.ip, target.port);
      if (!openRef.current || mySeq !== probeSeqRef.current || deployingRef.current) return;

      if (res.reachable) {
        setAutoReadySkipped(true);
        setStep2Unlocked(true);
        setProbeState({
          status: 'ready',
          ip: res.ip,
          port: res.port,
          latencyMs: res.latencyMs,
          detail: {
            zh: `已检测到 ${res.ip}:${res.port} 就绪（${res.latencyMs ?? 1} ms），正在进入推送…`,
            en: `ADB port ${res.ip}:${res.port} is open (${res.latencyMs ?? 1} ms) — proceeding…`,
          },
        });
        if (!modeTouchedInStep2Ref.current) {
          setMode('5555');
        }
        stepJumpTimerRef.current = window.setTimeout(() => {
          stepJumpTimerRef.current = null;
          if (openRef.current && mySeq === probeSeqRef.current && !deployingRef.current) {
            setStep('deploy');
          }
        }, 560);
      } else if (res.errorKind === 'refused') {
        setAutoReadySkipped(false);
        setProbeState({
          status: 'closed',
          ip: res.ip,
          port: res.port,
          detail: {
            zh: `${res.ip}:${res.port} 尚未开放，请先按上方步骤开启（Android 11+ 请点右上切换无线调试）`,
            en: `${res.ip}:${res.port} is still closed — follow the steps above (or click "Android 11+" at top-right)`,
          },
        });
      } else {
        setAutoReadySkipped(false);
        setProbeState({
          status: 'timeout',
          ip: res.ip,
          port: res.port,
          detail: {
            zh: `连接 ${res.ip} 超时，请确认电视已开机、IP 正确且与电脑在同一局域网`,
            en: `Timed out reaching ${res.ip} — verify TV power, IP address, and same LAN`,
          },
        });
      }
    } catch (err) {
      if (!openRef.current || mySeq !== probeSeqRef.current) return;
      const errStr = String(err);
      setProbeState({
        status: 'error',
        detail: { zh: errStr, en: errStr },
      });
    }
  };

  const handleProceedToStep2 = () => {
    userInteractedRef.current = true;
    probeSeqRef.current += 1;
    clearTimers();
    setStep2Unlocked(true);
    if (!modeTouchedInStep2Ref.current) {
      setMode(currentGuide.recommendedMode);
    }
    setStep('deploy');
  };

  const handleOpenGuideForBrand = (targetId?: AdbGuideId) => {
    if (deploying) return;
    probeSeqRef.current += 1;
    clearTimers();
    if (targetId) {
      handleSelectGuide(targetId);
    }
    setStep('guide');
  };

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
          bi(
            '请输入合法的电视 IPv4 与端口（如 192.168.1.83:5555）',
            'Enter a valid TV IPv4:port (e.g. 192.168.1.83:5555)',
          ),
          true,
        );
        return;
      }
      req = { mode: '5555', ip: parsed.ip, port: parsed.port };
    } else {
      const tlsParsed = parseTlsTarget(tlsPairAddr, pairCode, tlsConnPort, selectedDevice?.ip);
      if (!tlsParsed.ok) {
        onToast(pickText(tlsParsed.reason), true);
        return;
      }
      req = {
        mode: 'tls',
        ip: tlsParsed.ip,
        port: tlsParsed.connPort,
        pairPort: tlsParsed.pairPort,
        pairCode: tlsParsed.pairCode,
      };
    }

    probeSeqRef.current += 1;
    clearTimers();
    setDeploying(true);
    setDeployErrorKind(null);
    setRawErrorMsg(null);
    setProgress({
      stage: 'init',
      percent: 6,
      message: bi('正在连接电视 ADB 服务…', 'Connecting to TV ADB…'),
    });
    try {
      const res = await api.adbDeployTv(req);
      onToast(localizeAdbResultMessage(res.message, isEn));
      if (openRef.current) {
        closeTimerRef.current = window.setTimeout(() => {
          closeTimerRef.current = null;
          if (openRef.current) onClose();
        }, 1000);
      }
    } catch (err) {
      const raw = String(err);
      const kind = classifyAdbError(raw, mode);
      const localized = localizeAdbError(raw, kind, isEn);
      setDeployErrorKind(kind);
      setRawErrorMsg(raw);
      setProgress({ stage: 'error', percent: 0, message: localized });
      onToast(localized, true);
    } finally {
      setDeploying(false);
    }
  };

  const supportsDlna = Boolean(selectedDevice?.dlnaAvTransport);
  const showTvAuthPulse =
    deploying && (progress.stage === 'connect' || progress.stage === 'init') && mode === '5555';

  return (
    <div
      className="modal-mask"
      ref={maskRef}
      role="dialog"
      aria-modal="true"
      aria-labelledby="adb-modal-title"
      onClick={(e) => {
        if (e.target === maskRef.current && !deploying) onClose();
      }}
    >
      <div className="modal-card adb-modal" ref={cardRef}>
        {/* 固定顶栏：标题 + 双步向导指示器 + 关闭 */}
        <div className="adb-head">
          <div className="adb-head-left">
            <strong id="adb-modal-title" style={{ fontSize: 15.5 }}>
              {bi('ADB 一键安装电视端', '1-Click ADB TV Deploy')}
            </strong>
            {step !== 'unsupported' && (
              <nav
                className="adb-stepper"
                aria-label={bi('安装向导步骤', 'Deployment Wizard Steps')}
              >
                <button
                  type="button"
                  aria-current={step === 'guide' ? 'step' : undefined}
                  disabled={deploying}
                  className={`adb-step-chip ${step === 'guide' ? 'active' : 'done'}`}
                  onClick={() => handleOpenGuideForBrand()}
                >
                  <span className="adb-step-num">1</span>
                  <span>{bi('开启权限', 'Enable ADB')}</span>
                </button>
                <span className="adb-step-sep" aria-hidden="true">
                  ›
                </span>
                <button
                  type="button"
                  aria-current={step === 'deploy' ? 'step' : undefined}
                  disabled={deploying || (!step2Unlocked && step === 'guide')}
                  className={`adb-step-chip ${
                    step === 'deploy' ? 'active' : step2Unlocked ? 'done' : ''
                  }`}
                  onClick={() => {
                    if (step2Unlocked && !deploying) {
                      probeSeqRef.current += 1;
                      clearTimers();
                      setStep('deploy');
                    }
                  }}
                >
                  <span className="adb-step-num">2</span>
                  <span>{bi('推送安装', 'Deploy')}</span>
                </button>
              </nav>
            )}
          </div>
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

        {/* 场景 A：非 Android 封闭系统强拦截（LG webOS / 三星 Tizen / Apple TV） */}
        {step === 'unsupported' && unsupportedInfo && (
          <>
            <div className="adb-body">
              <div className="adb-unsupported-box">
                <div className="adb-unsupported-top">
                  <span
                    className="logo-chip"
                    style={{ width: 46, height: 26 }}
                    dangerouslySetInnerHTML={{ __html: getBrandSvg(unsupportedInfo.brand) }}
                  />
                  <div>
                    <div style={{ fontWeight: 600, fontSize: 14 }}>
                      {pickText(unsupportedInfo.brandLabel)} · {pickText(unsupportedInfo.osName)}
                    </div>
                    <div
                      style={{
                        fontSize: 12,
                        color: 'var(--warn-ink)',
                        fontWeight: 600,
                        marginTop: 1,
                      }}
                    >
                      {bi('该系统不支持安装 Android 电视端', 'Android TV App & ADB Not Supported')}
                    </div>
                  </div>
                </div>
                <p className="adb-unsupported-desc">{pickText(unsupportedInfo.reason)}</p>
              </div>
            </div>

            <div className="adb-foot adb-foot-stack">
              <div className="adb-foot-row">
                {supportsDlna ? (
                  <>
                    <button
                      type="button"
                      className="cta-pill"
                      style={{ flex: 1, justifyContent: 'center', height: 36 }}
                      onClick={() => {
                        if (onSwitchCastMode) onSwitchCastMode('cinema');
                        else onClose();
                      }}
                    >
                      {bi('改用免装推影片 (DLNA)', 'Use Push Movie (DLNA)')}
                    </button>
                    <button
                      type="button"
                      className="ghost-pill"
                      style={{ flex: 1, height: 36 }}
                      onClick={() => {
                        if (onSwitchCastMode) onSwitchCastMode('web');
                        else onClose();
                      }}
                    >
                      {bi('改用网页码投屏', 'Use Web Cast')}
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      type="button"
                      className="cta-pill"
                      style={{ flex: 1, justifyContent: 'center', height: 36 }}
                      onClick={() => {
                        if (onSwitchCastMode) onSwitchCastMode('web');
                        else onClose();
                      }}
                    >
                      {bi('改用免装网页码投屏', 'Use Zero-Install Web Cast')}
                    </button>
                    <button
                      type="button"
                      className="ghost-pill"
                      style={{ flex: 1, height: 36 }}
                      onClick={onClose}
                    >
                      {bi('我知道了', 'Got It')}
                    </button>
                  </>
                )}
              </div>
              <button
                type="button"
                className="adb-text-link"
                onClick={() => {
                  userInteractedRef.current = true;
                  setGuideId('generic-box');
                  setStep('guide');
                }}
              >
                {bi(
                  '识别有误？它其实是外接安卓电视盒子 → 继续 ADB 安装',
                  'Using an external Android TV box? Continue ADB deploy →',
                )}
              </button>
            </div>
          </>
        )}

        {/* 场景 B：Step 1 权限强提示 + 品牌/系统分步教程 + 固定可视探测反馈槽 */}
        {step === 'guide' && (
          <>
            <div className="adb-body">
              {/* 强提示琥珀警示条 */}
              <div className="adb-strong-alert" role="note">
                <svg
                  width="16"
                  height="16"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.1"
                  style={{ flexShrink: 0, marginTop: 1 }}
                  aria-hidden="true"
                >
                  <path d="M12 3 2.5 19.5h19L12 3Z" strokeLinejoin="round" />
                  <path d="M12 9.5v4.5M12 17h.01" strokeLinecap="round" />
                </svg>
                <div className="adb-strong-alert-text">
                  <strong>
                    {bi(
                      '推送前，必须先在电视开启「ADB/网络调试」与「允许安装未知来源」',
                      'Before pushing, enable "ADB / Network Debugging" & "Unknown Sources" on your TV',
                    )}
                  </strong>
                  <span>
                    {bi(
                      '首次推送时请盯着电视屏幕，弹出授权框后用遥控器勾选「一律允许」并确认。',
                      'Watch your TV on first push and select "Always allow from this computer" with the remote.',
                    )}
                  </span>
                </div>
              </div>

              {/* 品牌识别栏 + 快捷切换 */}
              <div className="adb-brand-bar">
                <div className="adb-brand-cur">
                  <span
                    className="logo-chip"
                    dangerouslySetInnerHTML={{ __html: currentBrandLogo }}
                  />
                  <div style={{ minWidth: 0 }}>
                    <div className="adb-brand-name" title={pickText(currentGuide.label)}>
                      {pickText(currentGuide.label)}
                    </div>
                    <div className="adb-brand-sub">
                      {pickText(currentGuide.systemBadge)}
                      {activeProbeTarget && (
                        <span className="num"> · {activeProbeTarget.ip}</span>
                      )}
                    </div>
                  </div>
                </div>
                <div className="adb-brand-actions">
                  {guideId !== 'android-11-tls' && (
                    <button
                      type="button"
                      className="adb-mini-chip"
                      onClick={() => handleSelectGuide('android-11-tls')}
                      data-tip={bi(
                        'Android 11+ / Google TV 无线调试 6 位配对码教程',
                        'Android 11+ / Google TV 6-digit wireless pairing guide',
                      )}
                    >
                      {bi('Android 11+ 无线', 'Android 11+')}
                    </button>
                  )}
                  <button
                    type="button"
                    aria-expanded={brandPickerOpen}
                    className={`adb-mini-chip ${brandPickerOpen ? 'active' : ''}`}
                    onClick={() => {
                      userInteractedRef.current = true;
                      setBrandPickerOpen((v) => !v);
                    }}
                  >
                    {bi(
                      brandPickerOpen ? '收起品牌 ▴' : '切换品牌 ▾',
                      brandPickerOpen ? 'Hide ▴' : 'Switch TV ▾',
                    )}
                  </button>
                </div>
              </div>

              {/* 可展开的全品牌/系统选择芯片板 */}
              {brandPickerOpen && (
                <div className="adb-brand-picker">
                  {ADB_BRAND_GUIDES.map((g) => (
                    <button
                      key={g.id}
                      type="button"
                      className={`mirror-chip ${g.id === guideId ? 'active' : ''}`}
                      onClick={() => handleSelectGuide(g.id)}
                    >
                      {pickText(g.shortLabel)}
                    </button>
                  ))}
                </div>
              )}

              {/* 分步操作路径胶囊卡 */}
              <ol className="adb-steps-list">
                {currentGuide.steps.map((s, idx) => (
                  <li key={idx} className="adb-step-item">
                    <span className="adb-step-badge">{idx + 1}</span>
                    <div className="adb-step-content">
                      <div className="adb-step-title">{pickText(s.title)}</div>
                      <div className="adb-path-row">
                        {s.path.map((seg, segIdx) => (
                          <span key={segIdx} className="adb-path-seg-wrap">
                            {segIdx > 0 && (
                              <span className="adb-path-arrow" aria-hidden="true">
                                ›
                              </span>
                            )}
                            <span className="adb-path-pill">{pickText(seg)}</span>
                          </span>
                        ))}
                      </div>
                    </div>
                  </li>
                ))}
              </ol>

              {/* 品牌避坑提示 */}
              {currentGuide.pitfall && (
                <div className="adb-pitfall-note">
                  <span aria-hidden="true">💡</span>
                  <span>{pickText(currentGuide.pitfall)}</span>
                </div>
              )}
            </div>

            {/* 固定可视探测反馈槽（置于滚动区外、底栏正上方，确保 800×468 / 680×420 下 100% 立即可见） */}
            {probeState.status !== 'idle' && (
              <div
                role="status"
                aria-live="polite"
                className={`adb-probe-bar ${
                  probeState.status === 'ready'
                    ? 'ok'
                    : probeState.status === 'probing'
                      ? 'info'
                      : 'warn'
                }`}
              >
                <span
                  className={`pulse-dot ${
                    probeState.status === 'ready'
                      ? ''
                      : probeState.status === 'probing'
                        ? 'idle'
                        : 'warn'
                  }`}
                />
                <span>
                  {probeState.status === 'probing'
                    ? bi(
                        `正在探测电视 ADB 端口 ${probeState.ip ?? ''}:${probeState.port ?? 5555}…`,
                        `Probing TV ADB port ${probeState.ip ?? ''}:${probeState.port ?? 5555}…`,
                      )
                    : probeState.detail
                      ? pickText(probeState.detail)
                      : ''}
                </span>
              </div>
            )}

            {/* Step 1 底部固定操作栏 */}
            <div className="adb-foot">
              {currentGuide.recommendedMode === '5555' && activeProbeTarget ? (
                <button
                  type="button"
                  className="ghost-pill"
                  style={{ height: 38, padding: '0 14px', flexShrink: 0 }}
                  disabled={probeState.status === 'probing'}
                  onClick={() => void handleProbeNow()}
                  data-tip={bi(
                    '仅执行无侵入端口连通检查，不会提前触发电视授权弹窗',
                    'Non-intrusive TCP port check without triggering any TV popup',
                  )}
                >
                  {probeState.status === 'probing'
                    ? bi('正在检测…', 'Checking…')
                    : bi('检测是否已开启', 'Check ADB Port')}
                </button>
              ) : (
                <button
                  type="button"
                  aria-expanded={brandPickerOpen}
                  className="ghost-pill"
                  style={{ height: 38, padding: '0 14px', flexShrink: 0 }}
                  onClick={() => {
                    userInteractedRef.current = true;
                    setBrandPickerOpen((v) => !v);
                  }}
                >
                  {bi('其他品牌教程', 'Other Brands')}
                </button>
              )}

              <button
                type="button"
                className="cta-pill"
                style={{ flex: 1, height: 38, justifyContent: 'center' }}
                onClick={handleProceedToStep2}
              >
                {currentGuide.recommendedMode === 'tls'
                  ? bi('我已打开配对码弹窗，去填写 →', 'Pairing Dialog Open, Continue →')
                  : bi('我已在电视开启，去推送 →', 'ADB Enabled, Continue →')}
              </button>
            </div>
          </>
        )}

        {/* 场景 C：Step 2 连接与推送安装页（支持 Enter 键快捷提交） */}
        {step === 'deploy' && (
          <form
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              flex: 1,
              minHeight: 0,
            }}
            onSubmit={(e) => {
              e.preventDefault();
              void handleDeploy();
            }}
          >
            <div className="adb-body">
              {/* 若端口已通自动放行，顶部给出轻盈绿灯提示 + 随时回看教程按钮 */}
              {autoReadySkipped && mode === '5555' && (
                <div className="adb-ready-banner" role="status">
                  <div className="adb-ready-left">
                    <span className="pulse-dot" />
                    <span>
                      {bi(
                        `已检测到电视 ADB 就绪${probeState.port ? `（端口 ${probeState.port}）` : ''}`,
                        `TV ADB Ready${probeState.port ? ` (port ${probeState.port})` : ''}`,
                      )}
                      {probeState.latencyMs != null && (
                        <span className="num"> · {probeState.latencyMs} ms</span>
                      )}
                    </span>
                  </div>
                  <button
                    type="button"
                    className="adb-text-link"
                    disabled={deploying}
                    onClick={() => handleOpenGuideForBrand()}
                  >
                    {bi('查看开启教程', 'View Guide')}
                  </button>
                </div>
              )}

              <div className="seg-pill">
                <button
                  type="button"
                  className={mode === '5555' ? 'active' : ''}
                  disabled={deploying}
                  onClick={() => {
                    modeTouchedInStep2Ref.current = true;
                    setMode('5555');
                  }}
                  data-tip={bi(
                    '适用于绝大多数小米、海信、TCL、创维、当贝等国产与经典安卓电视',
                    'For most Android TVs (Xiaomi, Hisense, TCL, Skyworth, etc.) with port 5555',
                  )}
                >
                  {bi('传统 5555', 'Legacy 5555')}
                </button>
                <button
                  type="button"
                  className={mode === 'tls' ? 'active' : ''}
                  disabled={deploying}
                  onClick={() => {
                    modeTouchedInStep2Ref.current = true;
                    setMode('tls');
                  }}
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
                  <div className="adb-tls-memo">
                    <span>
                      {bi(
                        '⚠ 首次配对请保持电视「6 位配对码」弹窗开启；已配对过的电视只需填 IP + 最下方连接端口',
                        '⚠ Keep TV 6-digit dialog open for first pairing; already paired TVs only need IP + connect port below',
                      )}
                    </span>
                    <button
                      type="button"
                      className="adb-text-link"
                      disabled={deploying}
                      onClick={() => handleOpenGuideForBrand('android-11-tls')}
                    >
                      {bi('完整步骤', 'Steps')}
                    </button>
                  </div>
                  <div style={{ display: 'grid', gridTemplateColumns: '1.45fr 1fr', gap: 8 }}>
                    <input
                      className="mini-input num"
                      value={tlsPairAddr}
                      disabled={deploying}
                      onChange={(e) => setTlsPairAddr(e.target.value)}
                      placeholder={bi(
                        '配对 IP:端口（已配对仅填 IP）',
                        'IP:PairPort (or IP only if paired)',
                      )}
                      aria-label={bi('无线配对地址与端口', 'Wireless pairing IP and port')}
                    />
                    <input
                      className="mini-input num"
                      inputMode="numeric"
                      value={pairCode}
                      disabled={deploying}
                      onChange={(e) => setPairCode(e.target.value.replace(/\D/g, '').slice(0, 6))}
                      placeholder={bi('6 位配对码 (已配对留空)', '6-digit code (optional)')}
                      maxLength={6}
                      aria-label={bi('6 位配对码', '6-digit pairing code')}
                    />
                  </div>
                  <input
                    className="mini-input num"
                    inputMode="numeric"
                    value={tlsConnPort}
                    disabled={deploying}
                    onChange={(e) => setTlsConnPort(e.target.value.replace(/\D/g, '').slice(0, 5))}
                    placeholder={bi(
                      '无线调试主界面显示的动态连接端口（必填，如 41823）',
                      'Wireless debugging main connect port (required, e.g. 41823)',
                    )}
                    aria-label={bi('无线调试连接端口', 'Wireless debugging connect port')}
                  />
                </div>
              )}

              {/* 握手阶段醒目提醒：留意电视遥控器确认 */}
              {showTvAuthPulse && (
                <div className="adb-auth-pulse" role="status">
                  <span className="pulse-dot ring" />
                  <span>
                    {bi(
                      '请看电视屏幕：若弹出「允许调试吗？」，用遥控器勾选「一律允许」并按确定',
                      'Look at your TV: if prompted, check "Always allow" and press OK with the remote',
                    )}
                  </span>
                </div>
              )}

              {/* 进度与状态区 */}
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
                            flex: 1,
                          }
                    }
                    title={rawErrorMsg ?? progress.message}
                  >
                    {progress.message}
                  </span>
                  <span className="num" style={{ flexShrink: 0 }}>
                    {progress.percent}%
                  </span>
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

              {/* 失败自救引导卡：按 9 类细粒度错误精准给出操作闭环 */}
              {progress.stage === 'error' && deployErrorKind && (
                <div className="adb-rescue-card" role="alert">
                  {deployErrorKind === 'not-enabled' && (
                    <>
                      <span>
                        {bi(
                          `电视可能尚未开启网络调试，请对照「${pickText(currentGuide.shortLabel)}」步骤核对开关状态。`,
                          `TV ADB may still be off. Check the "${pickText(currentGuide.shortLabel)}" steps and retry.`,
                        )}
                      </span>
                      <button
                        type="button"
                        className="diag-mini-btn"
                        onClick={() => handleOpenGuideForBrand()}
                      >
                        {bi('对照开启教程', 'View Steps')}
                      </button>
                    </>
                  )}
                  {deployErrorKind === 'unauthorized' && (
                    <span>
                      {bi(
                        '请用电视遥控器勾选弹窗里的「一律允许使用这台计算机进行调试」并按确定，然后点下方重试。',
                        'Select "Always allow from this computer" on your TV popup and click Retry below.',
                      )}
                    </span>
                  )}
                  {deployErrorKind === 'pairing' && (
                    <>
                      <span>
                        {bi(
                          '请确认未关闭电视上的 6 位配对码弹窗，并核对“配对端口”与主界面“连接端口”没有填反。',
                          'Ensure the 6-digit dialog stays open and verify Pairing Port vs. main Connect Port.',
                        )}
                      </span>
                      <button
                        type="button"
                        className="diag-mini-btn"
                        onClick={() => handleOpenGuideForBrand('android-11-tls')}
                      >
                        {bi('查看无线配对教程', 'Pairing Guide')}
                      </button>
                    </>
                  )}
                  {deployErrorKind === 'storage-full' && (
                    <span>
                      {bi(
                        '电视内部存储空间不足，请先在电视系统清理缓存或卸载闲置应用后再点击下方重试。',
                        'TV storage is full. Free up internal storage on your TV, then click Retry below.',
                      )}
                    </span>
                  )}
                  {deployErrorKind === 'sig-conflict' && (
                    <span>
                      {bi(
                        '电视上已存在不同签名的旧版 HeyoSync TV，请先用遥控器在电视上卸载旧版后再重新推送。',
                        'An older HeyoSync TV with a different signature exists. Uninstall it on TV first, then retry.',
                      )}
                    </span>
                  )}
                  {(deployErrorKind === 'install-blocked' ||
                    deployErrorKind === 'older-sdk' ||
                    deployErrorKind === 'abi-mismatch') && (
                    <>
                      <span>
                        {deployErrorKind === 'older-sdk'
                          ? bi(
                              '该电视安卓版本低于 5.0 (API 21)，请直接使用免装「推影片」或「网页码」。',
                              'TV Android version is below 5.0. Use Zero-Install Movie Push or Web Cast.',
                            )
                          : deployErrorKind === 'abi-mismatch'
                            ? bi(
                                '该设备非 ARM 处理器架构，请直接使用免装「网页码」或「推影片」。',
                                'Non-ARM TV architecture detected. Use Zero-Install Web Cast or Movie Push.',
                              )
                            : bi(
                                '电视安全策略拦截了安装：请开启「允许未知来源」或关闭纯净模式，亦可用 U 盘安装或改用免装通道。',
                                'TV security blocked install: allow Unknown Sources, sideload via USB, or use Zero-Install.',
                              )}
                      </span>
                      {onSwitchCastMode && (
                        <div style={{ display: 'flex', gap: 6, flexShrink: 0 }}>
                          {supportsDlna && (
                            <button
                              type="button"
                              className="diag-mini-btn"
                              onClick={() => onSwitchCastMode('cinema')}
                            >
                              {bi('推影片', 'Movie')}
                            </button>
                          )}
                          <button
                            type="button"
                            className="diag-mini-btn"
                            onClick={() => onSwitchCastMode('web')}
                          >
                            {bi('网页码', 'Web')}
                          </button>
                        </div>
                      )}
                    </>
                  )}
                  {deployErrorKind === 'other' && (
                    <>
                      <span>
                        {bi(
                          '如反复失败，可回看当前品牌开启教程或检查电视是否与电脑处于同一局域网。',
                          'If this persists, review the TV brand guide or verify both devices are on the same LAN.',
                        )}
                      </span>
                      <button
                        type="button"
                        className="diag-mini-btn"
                        onClick={() => handleOpenGuideForBrand()}
                      >
                        {bi('查看教程', 'Guide')}
                      </button>
                    </>
                  )}
                </div>
              )}
            </div>

            {/* Step 2 底部操作栏 */}
            <div className="adb-foot">
              <button
                type="button"
                className="ghost-pill"
                style={{ height: 38, padding: '0 13px', flexShrink: 0 }}
                disabled={deploying}
                onClick={() => handleOpenGuideForBrand()}
              >
                {bi('← 开启教程', '← Guide')}
              </button>
              <button
                type="submit"
                className="cta-pill"
                style={{ flex: 1, height: 38, justifyContent: 'center' }}
                disabled={deploying || (apkInfo !== null && !apkInfo.available)}
                data-tip={bi(
                  '推送后自动校验 SHA-256、安装、清理临时文件并拉起 HeyoSync TV',
                  'Pushes APK, verifies SHA-256, installs, cleans temp file & launches HeyoSync TV',
                )}
              >
                {deploying
                  ? bi('正在部署到电视…', 'Deploying to TV…')
                  : bi('推送并自动拉起', 'Push & Launch TV App')}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}
