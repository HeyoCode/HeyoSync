import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { AboutUpdateModal } from './components/AboutUpdateModal';
import { AdbModal } from './components/AdbModal';
import { DiagnosticsModal } from './components/DiagnosticsModal';
import { FirewallBanner } from './components/FirewallBanner';
import { SpotlightTour } from './components/SpotlightTour';
import { TooltipProvider } from './components/TooltipProvider';
import { TvPill } from './components/TvPill';
import { useI18n } from './i18n';
import { CinemaView } from './views/CinemaView';
import { HomeStage, type ViewName } from './views/HomeStage';
import { LiveStageView } from './views/LiveStageView';
import { ScreenView } from './views/ScreenView';
import { WebView } from './views/WebView';
import {
  api,
  DEFAULT_SNAPSHOT,
  isTauriRuntime,
  type AppStateSnapshot,
  type AudioRouteMode,
  type CaptureSourceInfo,
  type LiveSessionDto,
  type LiveTransportMode,
  type LocalInterface,
  type MediaSessionDto,
  type MediaTranscodeMode,
  type QualityPreset,
  type UpdateCheckResult,
} from './types/ipc';

const VIDEO_EXT_RE = /\.(mp4|mkv|mov|avi|ts|m2ts|webm|flv|wmv|m4v)$/i;
const AUDIO_CYCLE: AudioRouteMode[] = ['tv-only', 'both', 'pc-only'];

export function App() {
  const { bi, lang, toggleLang } = useI18n();
  const windowRef = useRef<HTMLDivElement>(null);
  const [snapshot, setSnapshot] = useState<AppStateSnapshot>(DEFAULT_SNAPSHOT);
  const [view, setView] = useState<ViewName>('home');
  const [theme, setTheme] = useState<'light' | 'dark'>(() => {
    const saved = localStorage.getItem('heyosync.theme');
    return saved === 'dark' ? 'dark' : 'light';
  });
  const [scanning, setScanning] = useState(false);
  const scanningRef = useRef(false);
  const [fixingFw, setFixingFw] = useState(false);
  const [adbOpen, setAdbOpen] = useState(false);
  const [diagOpen, setDiagOpen] = useState(false);
  const [diagRefreshTick, setDiagRefreshTick] = useState(0);
  const [tourOpen, setTourOpen] = useState(false);
  const [aboutOpen, setAboutOpen] = useState(false);
  const [availableUpdate, setAvailableUpdate] = useState<UpdateCheckResult | null>(null);

  // Phase 1：本地影片直推态
  const [activeMedia, setActiveMedia] = useState<MediaSessionDto | null>(null);
  const [pushing, setPushing] = useState(false);
  const [dragHover, setDragHover] = useState(false);
  const [cinemaMode, setCinemaMode] = useState<MediaTranscodeMode>('auto');
  const [cinemaCustomSub, setCinemaCustomSub] = useState<string | null>(null);
  const cinemaModeRef = useRef<MediaTranscodeMode>('auto');
  cinemaModeRef.current = cinemaMode;
  const cinemaCustomSubRef = useRef<string | null>(null);
  cinemaCustomSubRef.current = cinemaCustomSub;

  // Phase 2：实时画面投屏与网页极速端态
  const [sources, setSources] = useState<CaptureSourceInfo[]>([]);
  const [loadingSources, setLoadingSources] = useState(false);
  const [liveSession, setLiveSession] = useState<LiveSessionDto | null>(null);
  const lastSyncedWebUrlRef = useRef<string | null>(null);
  const [startingLive, setStartingLive] = useState(false);
  const [previewUrl, setPreviewUrl] = useState<string | null>(null);

  // 首次陌生电脑 4 位 PIN 信任确认（支持输码校验、输错原地重输、或遥控器按允许自动直通）
  const [pinPrompt, setPinPrompt] = useState<{
    retry: (pin: string) => Promise<void>;
  } | null>(null);
  const [pinInput, setPinInput] = useState('');
  const [pinError, setPinError] = useState<string | null>(null);
  const [pinVerifying, setPinVerifying] = useState(false);

  // 网卡与轻提示
  const [nics, setNics] = useState<LocalInterface[]>([]);
  const [nicOpen, setNicOpen] = useState(false);
  const nicPopoverRef = useRef<HTMLDivElement>(null);
  const nicBtnRef = useRef<HTMLButtonElement>(null);
  const [toast, setToast] = useState<{
    msg: string;
    err: boolean;
    actionLabel?: string;
    onAction?: () => void;
  } | null>(null);
  const toastTimerRef = useRef<number | null>(null);

  const clearToastTimer = useCallback(() => {
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
      toastTimerRef.current = null;
    }
  }, []);

  const scheduleToastDismiss = useCallback(
    (ms: number) => {
      clearToastTimer();
      toastTimerRef.current = window.setTimeout(() => {
        toastTimerRef.current = null;
        setToast(null);
      }, ms);
    },
    [clearToastTimer],
  );

  const showToast = useCallback(
    (msg: string, err = false) => {
      setToast({ msg, err });
      // 带「排查」按钮的错误提示停留 10 秒，避免用户来不及点击就自动消失
      scheduleToastDismiss(err ? 10000 : 3600);
    },
    [scheduleToastDismiss],
  );

  const showUpdateToast = useCallback(
    (latestVersion: string) => {
      setToast({
        msg: bi(
          `发现新版本 v${latestVersion}，支持一键在线更新`,
          `New version v${latestVersion} available — 1-click update ready`,
        ),
        err: false,
        actionLabel: bi('去更新', 'Update'),
        onAction: () => {
          clearToastTimer();
          setToast(null);
          setAboutOpen(true);
        },
      });
      scheduleToastDismiss(12000);
    },
    [clearToastTimer, scheduleToastDismiss, bi],
  );

  const showUpdateToastRef = useRef(showUpdateToast);
  showUpdateToastRef.current = showUpdateToast;

  useEffect(() => () => clearToastTimer(), [clearToastTimer]);

  const closeAdb = useCallback(() => setAdbOpen(false), []);
  const closeDiag = useCallback(() => setDiagOpen(false), []);
  const closeTour = useCallback(() => setTourOpen(false), []);
  const closeAbout = useCallback(() => setAboutOpen(false), []);

  // 仅依赖原始字符串 snapshot.webReceiverUrl + lastSyncedWebUrlRef 去重，
  // 数学保证同一 URL 最多触发 1 次同步，彻底根除对象引用循环导致的无限 IPC 请求死循环！
  useEffect(() => {
    const targetUrl = snapshot.webReceiverUrl;
    if (!isTauriRuntime() || !targetUrl) {
      lastSyncedWebUrlRef.current = null;
      return;
    }
    if (lastSyncedWebUrlRef.current === targetUrl) return;
    lastSyncedWebUrlRef.current = targetUrl;
    let cancelled = false;
    api
      .getActiveLive()
      .then((live) => {
        if (!cancelled && live) {
          lastSyncedWebUrlRef.current = live.webUrl;
          setLiveSession(live);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [snapshot.webReceiverUrl]);

  // 软件启动后延迟 2 秒自动检查更新（仅挂载执行一次，避免切换语言重复请求 GitHub API）
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlistenAbout: (() => void) | null = null;
    api
      .onOpenAbout(() => {
        if (!disposed) setAboutOpen(true);
      })
      .then((fn) => {
        if (disposed) fn();
        else unlistenAbout = fn;
      })
      .catch(() => {});

    const timer = window.setTimeout(() => {
      api
        .checkForUpdates(true)
        .then((res) => {
          if (!disposed && res?.hasUpdate) {
            setAvailableUpdate(res);
            const notifiedKey = `heyosync.notified.${res.latestVersion}`;
            if (!sessionStorage.getItem(notifiedKey)) {
              sessionStorage.setItem(notifiedKey, '1');
              showUpdateToastRef.current(res.latestVersion);
            }
          }
        })
        .catch(() => {});
    }, 2000);

    return () => {
      disposed = true;
      window.clearTimeout(timer);
      if (unlistenAbout) unlistenAbout();
    };
  }, []);

  // 监听电视遥控器直接按「允许并永久信任」或拒绝/超时事件
  useEffect(() => {
    if (!pinPrompt || !isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    api
      .onPinApproved((payload) => {
        if (disposed) return;
        if (payload.approved) {
          const action = pinPrompt.retry;
          setPinPrompt(null);
          setPinError(null);
          setPinVerifying(false);
          void action('__REMOTE_APPROVED__');
        } else {
          setPinPrompt(null);
          setPinInput('');
          setPinError(null);
          setPinVerifying(false);
          showToast(payload.message || bi('电视端未同意配对', 'TV declined pairing request'), true);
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
  }, [pinPrompt, showToast, bi]);

  const handleCancelPin = useCallback(() => {
    setPinPrompt(null);
    setPinInput('');
    setPinError(null);
    setPinVerifying(false);
    if (isTauriRuntime()) {
      void api.cancelPinPairing().catch(() => {});
    }
  }, []);

  const handleSubmitPin = useCallback(async () => {
    if (!pinPrompt || pinInput.length !== 4 || pinVerifying) return;
    const action = pinPrompt.retry;
    const code = pinInput;
    setPinVerifying(true);
    setPinError(null);
    try {
      await action(code);
    } finally {
      setPinVerifying(false);
    }
  }, [pinPrompt, pinInput, pinVerifying]);

  const openDiagnostics = useCallback(() => {
    clearToastTimer();
    setToast(null);
    setDiagOpen(true);
    setDiagRefreshTick((n) => n + 1);
  }, [clearToastTimer]);

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', theme);
    localStorage.setItem('heyosync.theme', theme);
  }, [theme]);

  const selectedDevice = useMemo(
    () => snapshot.devices.find((d) => d.id === snapshot.selectedDeviceId) ?? null,
    [snapshot.devices, snapshot.selectedDeviceId],
  );

  const refreshSources = useCallback(async () => {
    if (!isTauriRuntime()) return;
    setLoadingSources(true);
    try {
      const list = await api.listCaptureSources();
      setSources(list);
    } catch (err) {
      showToast(bi(`枚举窗口失败：${String(err)}`, `Failed to list capture sources: ${String(err)}`), true);
    } finally {
      setLoadingSources(false);
    }
  }, [showToast, bi]);

  const handleScan = useCallback(
    async (silent = false) => {
      if (!isTauriRuntime()) {
        if (!silent) {
          showToast(bi('浏览器预览模式未连接本地引擎', 'Preview mode is not connected to native engine'));
        }
        return;
      }
      if (scanningRef.current) return;
      scanningRef.current = true;
      setScanning(true);
      try {
        const list = await api.scanDevices();
        if (!silent) {
          const onlineCnt = list.filter((d) => d.online).length;
          const offlineCnt = list.length - onlineCnt;
          if (onlineCnt > 0 && offlineCnt > 0) {
            showToast(
              bi(
                `发现 ${onlineCnt} 台在线电视（另有 ${offlineCnt} 台离线已保存）`,
                `Found ${onlineCnt} online TV(s) (${offlineCnt} offline saved)`,
              ),
            );
          } else if (onlineCnt > 0) {
            showToast(bi(`发现 ${onlineCnt} 台在线电视`, `Found ${onlineCnt} online LAN TV(s)`));
          } else if (offlineCnt > 0) {
            showToast(
              bi(
                `暂未发现在线电视（保留 ${offlineCnt} 台离线已保存记录）`,
                `No online TV found (${offlineCnt} offline saved)`,
              ),
            );
          } else {
            showToast(bi('未发现在线电视，可手动添加电视 IP', 'No online TV found; try adding TV IP manually'));
          }
        }
      } catch (err) {
        if (!silent) {
          showToast(bi(`扫描失败：${String(err)}`, `Scan failed: ${String(err)}`), true);
        }
      } finally {
        scanningRef.current = false;
        setScanning(false);
      }
    },
    [showToast, bi],
  );

  // 启动时瞬时水合 Rust 后端状态快照（托盘销毁重开后自动回到活跃影片或实时舞台）
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlistenPatch: (() => void) | null = null;
    let unlistenPreview: (() => void) | null = null;
    let unlistenTvEnded: (() => void) | null = null;

    (async () => {
      try {
        const [snap, media, live] = await Promise.all([
          api.getStateSnapshot(),
          api.getActiveMedia().catch(() => null),
          api.getActiveLive().catch(() => null),
        ]);
        if (disposed) return;
        setSnapshot(snap);
        if (media) {
          setActiveMedia(media);
          if (snap.castMode === 'media-direct') setView('cinema');
        }
        if (live) {
          lastSyncedWebUrlRef.current = live.webUrl;
          setLiveSession(live);
          if (snap.castMode === 'screen-live') setView('live');
          else if (snap.castMode === 'web-receiver') setView('web');
        }

        const fnPatch = await api.onStatePatch((next) => {
          if (disposed) return;
          setSnapshot(next);
          if (next.castMode === 'idle') {
            lastSyncedWebUrlRef.current = null;
            setActiveMedia(null);
            setLiveSession(null);
            setPreviewUrl(null);
            // 电视断连或主动退出后自动退回首页舞台，防止停留在 live 空白舞台锁死
            setView((cur) => (cur === 'live' ? 'home' : cur));
          } else if (next.audioRouteDetail) {
            const nextDetail = next.audioRouteDetail;
            setLiveSession((cur) =>
              cur && cur.audioStrategy !== nextDetail
                ? { ...cur, audioStrategy: nextDetail }
                : cur,
            );
          }
        });
        if (disposed) {
          fnPatch();
          return;
        }
        unlistenPatch = fnPatch;

        const fnPreview = await api.onLivePreview((dataUrl) => {
          if (!disposed) setPreviewUrl(dataUrl);
        });
        if (disposed) {
          fnPreview();
          return;
        }
        unlistenPreview = fnPreview;

        const fnTvEnded = await api.onTvSessionEnded((reason) => {
          if (disposed) return;
          if (reason === 'remote_stopped') {
            showToastRef.current(
              biRef.current(
                '电视端已主动退出投屏，已自动停止推流并恢复本机声音',
                'TV exited casting — streaming stopped & PC audio restored',
              ),
              false,
            );
          } else {
            showToastRef.current(
              biRef.current(
                '与 HeyoSync TV 连接已断开，已自动停止投屏并恢复本机声音',
                'Disconnected from HeyoSync TV — streaming stopped & PC audio restored',
              ),
              true,
            );
          }
        });
        if (disposed) {
          fnTvEnded();
          return;
        }
        unlistenTvEnded = fnTvEnded;

        // 每次冷启动/窗口重建后在后台静默刷新一次真实在线态（无论是否有历史缓存，防止一直显示陈旧离线缓存）
        if (!scanningRef.current) {
          scanningRef.current = true;
          setScanning(true);
          try {
            await api.scanDevices();
          } finally {
            scanningRef.current = false;
            if (!disposed) setScanning(false);
          }
        }
      } catch (err) {
        if (!disposed) showToast(bi(`初始化状态失败：${String(err)}`, `Initialization failed: ${String(err)}`), true);
      }
    })();

    return () => {
      disposed = true;
      if (unlistenPatch) unlistenPatch();
      if (unlistenPreview) unlistenPreview();
      if (unlistenTvEnded) unlistenTvEnded();
    };
  }, [showToast]);

  // 切入「投画面」视图时自动刷新本机显示器与活跃窗口列表
  useEffect(() => {
    if (view === 'screen') {
      void refreshSources();
    }
  }, [view, refreshSources]);

  const handlePushFile = useCallback(
    async (
      videoPath: string,
      subtitlePath?: string | null,
      pin?: string | null,
      transcodeMode: MediaTranscodeMode = 'auto',
      startSec = 0,
      audioIndex = 0,
    ): Promise<boolean> => {
      if (!selectedDevice) {
        showToast(bi('请先在顶部选择一台局域网电视', 'Please select a LAN TV from the top pill first'), true);
        return false;
      }
      setPushing(true);
      try {
        const dto = await api.pushLocalMedia(
          selectedDevice.id,
          videoPath,
          subtitlePath,
          pin,
          transcodeMode,
          startSec,
          audioIndex,
        );
        setPinPrompt(null);
        setPinInput('');
        setPinError(null);
        setActiveMedia(dto);
        setLiveSession(null);
        setView('cinema');
        showToast(
          bi(
            `已开始推送（${dto.encoderLabel}）：${dto.title}`,
            `Streaming (${dto.encoderLabel}): ${dto.title}`,
          ),
        );
        return true;
      } catch (err) {
        const msg = String(err);
        if (msg.includes('PIN_REQUIRED')) {
          setPinInput('');
          setPinError(null);
          setPinPrompt({
            retry: async (code) => {
              await handlePushFile(videoPath, subtitlePath, code, transcodeMode, startSec, audioIndex);
            },
          });
        } else if (msg.includes('PIN_WRONG:')) {
          const detail = msg.split('PIN_WRONG:').slice(1).join('PIN_WRONG:').trim();
          setPinInput('');
          setPinError(detail || bi('配对码错误，请核对电视屏幕上的 4 位数字', 'Incorrect PIN; check the 4-digit code on TV'));
          setPinPrompt({
            retry: async (code) => {
              await handlePushFile(videoPath, subtitlePath, code, transcodeMode, startSec, audioIndex);
            },
          });
        } else {
          setPinPrompt(null);
          showToast(msg, true);
        }
        return false;
      } finally {
        setPushing(false);
      }
    },
    [selectedDevice, showToast, bi],
  );

  const pushFileRef = useRef(handlePushFile);
  pushFileRef.current = handlePushFile;
  const showToastRef = useRef(showToast);
  showToastRef.current = showToast;
  const biRef = useRef(bi);
  biRef.current = bi;

  // 监听 Tauri 原生窗口文件拖拽（仅挂载绑定一次，带 disposed 防竞态泄漏）
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlistenDrop: (() => void) | null = null;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (disposed) return;
        const t = event.payload.type;
        if (t === 'enter' || t === 'over') {
          setDragHover(true);
        } else if (t === 'leave') {
          setDragHover(false);
        } else if (t === 'drop') {
          setDragHover(false);
          const video = event.payload.paths.find((p) => VIDEO_EXT_RE.test(p));
          if (video) {
            setView('cinema');
            const subToUse = cinemaCustomSubRef.current;
            setCinemaCustomSub(null);
            void pushFileRef.current(video, subToUse, null, cinemaModeRef.current, 0, 0);
          } else if (event.payload.paths.length > 0) {
            showToastRef.current(
              biRef.current(
                '仅支持拖入视频文件（MP4 / MKV / MOV / TS 等）',
                'Only video files are supported (MP4 / MKV / MOV / TS, etc.)',
              ),
              true,
            );
          }
        }
      })
      .then((fn) => {
        if (disposed) fn();
        else unlistenDrop = fn;
      })
      .catch(() => {});

    return () => {
      disposed = true;
      if (unlistenDrop) unlistenDrop();
    };
  }, []);

  // 网卡选择器支持点击外部与按 Escape 自动收起
  useEffect(() => {
    if (!nicOpen) return;
    const onDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (
        target &&
        !nicPopoverRef.current?.contains(target) &&
        !nicBtnRef.current?.contains(target)
      ) {
        setNicOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setNicOpen(false);
    };
    document.addEventListener('pointerdown', onDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('pointerdown', onDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [nicOpen]);

  const handleStartLive = async (
    sourceId: string,
    transport: LiveTransportMode,
    gotoView: ViewName = 'live',
    pin?: string | null,
  ) => {
    if (!isTauriRuntime()) {
      showToast(
        bi('请在桌面端应用内启动实时捕获与硬件编码', 'Start live capture & encoding inside the desktop app'),
        true,
      );
      return;
    }
    setStartingLive(true);
    setPreviewUrl(null);
    try {
      const dto = await api.startLiveCast({
        sourceId,
        transport,
        deviceId: selectedDevice?.id ?? null,
        pseudoContentLength: true,
        pin: pin ?? null,
      });
      setPinPrompt(null);
      setPinInput('');
      setPinError(null);
      lastSyncedWebUrlRef.current = dto.webUrl;
      setLiveSession(dto);
      setActiveMedia(null);
      setView(gotoView);
      showToast(
        `${
          dto.tvConnectedName
            ? bi(`已直连 ${dto.tvConnectedName}`, `Connected to ${dto.tvConnectedName}`)
            : dto.isHardware
              ? bi('硬件编码已就绪', 'Hardware encoder ready')
              : bi('编码已就绪', 'Encoder ready')
        } · ${dto.audioStrategy}`,
      );
    } catch (err) {
      const msg = String(err);
      if (msg.includes('PIN_REQUIRED')) {
        setPinInput('');
        setPinError(null);
        setPinPrompt({
          retry: async (code) => {
            await handleStartLive(sourceId, transport, gotoView, code);
          },
        });
      } else if (msg.includes('PIN_WRONG:')) {
        const detail = msg.split('PIN_WRONG:').slice(1).join('PIN_WRONG:').trim();
        setPinInput('');
        setPinError(detail || bi('配对码错误，请核对电视屏幕上的 4 位数字', 'Incorrect PIN; check the 4-digit code on TV'));
        setPinPrompt({
          retry: async (code) => {
            await handleStartLive(sourceId, transport, gotoView, code);
          },
        });
      } else {
        setPinPrompt(null);
        showToast(msg, true);
      }
    } finally {
      setStartingLive(false);
    }
  };

  const handleToggleMask = async () => {
    try {
      const next = await api.togglePrivacyMask(!snapshot.privacyMasked);
      showToast(
        next
          ? bi('已开启电视黑屏遮罩并静音', 'TV privacy mask & mute enabled')
          : bi('已恢复实时画面', 'Live screen resumed'),
      );
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleCycleAudio = async () => {
    const idx = AUDIO_CYCLE.indexOf(snapshot.audioMode);
    const next = AUDIO_CYCLE[(idx + 1) % AUDIO_CYCLE.length];
    try {
      await api.setPreferences({ audioMode: next });
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleRotateWebToken = async () => {
    try {
      const updated = await api.rotateWebToken();
      lastSyncedWebUrlRef.current = updated.webUrl;
      setLiveSession(updated);
      showToast(
        bi('已生成全新一次性观看短码，旧链接立即失效', 'Generated a new one-time Web Cast token; old URL revoked'),
      );
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleSelectDevice = async (deviceId: string) => {
    try {
      await api.selectDevice(deviceId);
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleAddManualIp = async (ip: string): Promise<boolean> => {
    try {
      const dev = await api.addManualIp(ip);
      if (dev.online) {
        const caps: string[] = [];
        if (dev.appOnline) caps.push(bi('增强端', 'TV App'));
        if (dev.dlnaAvTransport) caps.push('DLNA');
        if (dev.adbLegacyPort) caps.push(`ADB:${dev.adbLegacyPort}`);
        const suffix = caps.length > 0 ? ` · ${caps.join(' / ')}` : '';
        showToast(bi(`已添加 ${dev.name} (${dev.ip})${suffix}`, `Added ${dev.name} (${dev.ip})${suffix}`));
      } else {
        showToast(
          bi(
            `已保存 ${dev.ip}（当前未探测到在线服务，请确认电视开机且同网段）`,
            `Saved ${dev.ip} (currently offline; verify TV power and LAN)`,
          ),
        );
      }
      return true;
    } catch (err) {
      showToast(String(err), true);
      return false;
    }
  };

  const handleRemoveDevice = async (deviceId: string) => {
    try {
      await api.removeDevice(deviceId);
      showToast(bi('已从设备列表移除', 'Device removed from saved list'));
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleStopSession = async () => {
    try {
      await api.stopSession();
      lastSyncedWebUrlRef.current = null;
      setActiveMedia(null);
      setLiveSession(null);
      setPreviewUrl(null);
      setView('home');
      showToast(
        bi('已停止投屏，本地链接已吊销并还原系统声音', 'Casting stopped; local token revoked & PC audio restored'),
      );
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleFixFirewall = useCallback(async (): Promise<boolean> => {
    setFixingFw(true);
    try {
      const st = await api.checkAndFixFirewall(true);
      showToast(st.message, !st.allowed);
      return st.allowed;
    } catch (err) {
      showToast(String(err), true);
      return false;
    } finally {
      setFixingFw(false);
    }
  }, [showToast]);

  const handleChangePrefs = async (prefs: {
    audioMode?: AudioRouteMode;
    isolateAppAudio?: boolean;
    quality?: QualityPreset;
  }) => {
    if (!isTauriRuntime()) {
      setSnapshot((s) => ({ ...s, ...prefs }));
      return;
    }
    try {
      await api.setPreferences(prefs);
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleToggleNicMenu = async () => {
    if (nicOpen) {
      setNicOpen(false);
      return;
    }
    if (isTauriRuntime()) {
      try {
        const list = await api.listLanNics();
        setNics(list);
      } catch {
        setNics([]);
      }
    }
    setNicOpen(true);
  };

  const handleChooseNic = async (ip: string | null) => {
    setNicOpen(false);
    try {
      const chosen = await api.setPreferredLanIp(ip);
      showToast(
        chosen
          ? bi(`已切换局域网网卡：${chosen}`, `Switched LAN adapter: ${chosen}`)
          : bi('已恢复自动优选物理网卡', 'Restored automatic physical NIC selection'),
      );
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleAudioRescue = async () => {
    if (!isTauriRuntime()) return;
    try {
      const msg = await api.recoverSystemAudio();
      showToast(msg);
    } catch (err) {
      showToast(String(err), true);
    }
  };

  const handleDiagQuickAction = async (action: string) => {
    switch (action) {
      case 'fix_firewall':
        await handleFixFirewall();
        break;
      case 'retry_scan':
        await handleScan();
        break;
      case 'recover_audio':
        await handleAudioRescue();
        break;
      case 'switch_nic':
        await handleChooseNic(null);
        break;
      case 'open_adb':
        setDiagOpen(false);
        setAdbOpen(true);
        break;
      case 'fallback_web':
        setDiagOpen(false);
        setView('web');
        break;
      default:
        break;
    }
  };

  const isLive = snapshot.castMode !== 'idle';

  return (
    <div className="app-host">
      <div className="window" ref={windowRef}>
        {/* 顶栏 */}
        <header className="topbar">
          <div className="brand">
            <span className="brand-icon" aria-hidden="true">
              <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2">
                <rect x="2.5" y="4" width="19" height="13" rx="3" />
                <path d="M8.5 20.5h7M12 17v3.5" strokeLinecap="round" />
              </svg>
            </span>
            <span>HeyoSync</span>
          </div>

          <TvPill
            devices={snapshot.devices}
            selectedDevice={selectedDevice}
            isLive={isLive}
            scanning={scanning}
            onSelect={(id) => void handleSelectDevice(id)}
            onScan={() => void handleScan(false)}
            onAddManualIp={handleAddManualIp}
            onRemoveDevice={handleRemoveDevice}
          />

          <div className="topbar-right">
            <button
              type="button"
              className="circle-btn"
              onClick={openDiagnostics}
              aria-label={bi('投屏排查与端口自检', 'Diagnostics & Port Check')}
              data-tip={bi(
                '投屏排查与端口自检 · 检测端口占用进程、网卡、防火墙与电视连通性',
                'Diagnostics & Port Check · Inspect NICs, firewall, ports & TV reachability',
              )}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9">
                <path d="M12 3l7 3v5c0 5-3.2 8.7-7 10-3.8-1.3-7-5-7-10V6l7-3Z" strokeLinejoin="round" />
                <path d="M9 12l2 2 4-4" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
            </button>
            <button
              id="adbBtn"
              type="button"
              className="circle-btn"
              onClick={() => setAdbOpen(true)}
              aria-label={bi('ADB 远程装端', '1-Click ADB Deploy')}
              data-tip={bi(
                'ADB 远程安装电视端 · 5555 与 Android 11+ 配对码',
                '1-Click Remote ADB Deploy · Legacy 5555 & Android 11+ Pairing',
              )}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9">
                <path d="M13 2L4.5 13.5H12L11 22l8.5-11.5H12L13 2Z" strokeLinejoin="round" />
              </svg>
            </button>
            <button
              type="button"
              className="circle-btn highlight"
              onClick={() => {
                setView('home');
                setTourOpen(true);
              }}
              aria-label={bi('交互引导', 'Quick Tour')}
              data-tip={bi('30 秒交互引导 · 快速上手', '30-Second Interactive Tour')}
            >
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
                <circle cx="12" cy="12" r="9.5" />
                <path d="M9.6 9.3a2.6 2.6 0 0 1 5 .9c0 1.8-2.6 2.2-2.6 3.8M12 17.5h.01" strokeLinecap="round" />
              </svg>
            </button>
            <button
              type="button"
              className="circle-btn"
              onClick={() => setTheme((t) => (t === 'light' ? 'dark' : 'light'))}
              aria-label={bi('切换深浅色', 'Toggle Light/Dark Theme')}
              data-tip={bi('切换深浅色外观', 'Toggle Light / Dark Appearance')}
            >
              {theme === 'light' ? (
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9">
                  <path d="M20 14.5A8 8 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5Z" strokeLinejoin="round" />
                </svg>
              ) : (
                <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9">
                  <circle cx="12" cy="12" r="4.5" />
                  <path
                    d="M12 2.5v2.2M12 19.3v2.2M4.9 4.9l1.6 1.6M17.5 17.5l1.6 1.6M2.5 12h2.2M19.3 12h2.2M4.9 19.1l1.6-1.6M17.5 6.5l1.6-1.6"
                    strokeLinecap="round"
                  />
                </svg>
              )}
            </button>
          </div>
        </header>

        <FirewallBanner
          visible={!snapshot.firewallAllowed}
          fixing={fixingFw}
          onFix={() => void handleFixFirewall()}
        />

        <div className={`signal-beam${isLive ? ' active' : ''}`} />

        {/* 中央大舞台 */}
        <main className="stage">
          {view === 'home' && (
            <HomeStage
              castMode={snapshot.castMode}
              activeTitle={liveSession?.sourceTitle ?? activeMedia?.title ?? null}
              webViewers={snapshot.webViewers}
              onOpenView={setView}
            />
          )}

          {view === 'screen' && (
            <ScreenView
              sources={sources}
              loadingSources={loadingSources}
              selectedDevice={selectedDevice}
              audioMode={snapshot.audioMode}
              isolateAppAudio={snapshot.isolateAppAudio}
              quality={snapshot.quality}
              starting={startingLive}
              onBack={() => setView(liveSession ? 'live' : 'home')}
              onRefreshSources={() => void refreshSources()}
              onChangePrefs={(p) => void handleChangePrefs(p)}
              onStartLive={(id, transport) => handleStartLive(id, transport, 'live')}
            />
          )}

          {view === 'live' && liveSession && (
            <LiveStageView
              session={liveSession}
              previewUrl={previewUrl}
              privacyMasked={snapshot.privacyMasked}
              audioMode={snapshot.audioMode}
              latencyMs={snapshot.latencyMs}
              fps={snapshot.fps}
              bitrateMbps={snapshot.bitrateMbps}
              webViewers={snapshot.webViewers}
              onToggleMask={() => void handleToggleMask()}
              onCycleAudio={() => void handleCycleAudio()}
              onOpenWebCode={() => setView('web')}
              onChangeSource={() => setView('screen')}
              onOpenAdb={() => setAdbOpen(true)}
              onStop={() => void handleStopSession()}
            />
          )}

          {view === 'cinema' && (
            <CinemaView
              selectedDevice={selectedDevice}
              activeMedia={activeMedia}
              preferredMode={cinemaMode}
              onPreferredModeChange={setCinemaMode}
              customSub={cinemaCustomSub}
              onCustomSubChange={setCinemaCustomSub}
              dragHover={dragHover}
              pushing={pushing}
              firewallAllowed={snapshot.firewallAllowed}
              fixingFirewall={fixingFw}
              onFixFirewall={handleFixFirewall}
              onOpenDiagnostics={openDiagnostics}
              onBack={() => setView('home')}
              onPushFile={handlePushFile}
              onStopMedia={handleStopSession}
              onOpenAdb={() => setAdbOpen(true)}
              onToast={showToast}
            />
          )}

          {view === 'web' && (
            <WebView
              hostLanIp={snapshot.hostLanIp}
              liveSession={liveSession}
              webViewers={snapshot.webViewers}
              starting={startingLive}
              onBack={() => setView(liveSession ? 'live' : 'home')}
              onStartQuickWeb={() => handleStartLive('primary', 'web', 'web')}
              onRotateToken={handleRotateWebToken}
              onOpenLiveStage={() => setView('live')}
              onStopLive={handleStopSession}
              onToast={showToast}
            />
          )}

          {/* 极简底部单行状态条 */}
          <footer className="status-footer">
            <button
              ref={nicBtnRef}
              type="button"
              className="footer-pill footer-pill-main num"
              onClick={() => void handleToggleNicMenu()}
              data-tip={bi(
                '点击切换本机物理局域网网卡（已自动过滤 WSL / VPN 虚拟网卡）',
                'Switch host physical LAN NIC (WSL / VPN adapters auto-filtered)',
              )}
            >
              <span className={`pulse-dot${snapshot.hostLanIp ? '' : ' warn'}`} />
              <span className="footer-pill-text">
                {snapshot.hostLanIp
                  ? `${bi('本机', 'Host')} ${snapshot.hostLanIp}`
                  : bi('未检测到物理局域网网卡', 'No physical LAN NIC')}
                {snapshot.encoderName
                  ? ` · ${snapshot.encoderName}`
                  : snapshot.firewallAllowed
                    ? bi(' · 防火墙已放行', ' · Firewall OK')
                    : bi(' · 待放行防火墙', ' · Firewall Pending')}
              </span>
            </button>

            <div className="footer-right-group">
              <button
                type="button"
                className="footer-pill"
                onClick={() => void handleAudioRescue()}
                data-tip={bi(
                  '异常退出时一键强制恢复电脑扬声器默认输出与取消静音',
                  'Force-restore PC default audio output & unmute',
                )}
              >
                {snapshot.audioHealthy ? bi('声音正常', 'Audio OK') : bi('恢复电脑声音', 'Restore Audio')}
              </button>

              <button
                type="button"
                className="footer-pill"
                onClick={toggleLang}
                data-tip={bi(
                  '切换中/英文界面（已连接的 HeyoSync TV 电视端将自动同步切换）',
                  'Switch EN / 中文 (connected HeyoSync TV switches automatically)',
                )}
              >
                {lang === 'en' ? '中' : 'EN'}
              </button>

              <button
                type="button"
                className="footer-pill num"
                onClick={() => setAboutOpen(true)}
                data-tip={
                  availableUpdate?.hasUpdate
                    ? bi(
                        `发现新版本 v${availableUpdate.latestVersion}，点击查看更新与关于信息`,
                        `Update v${availableUpdate.latestVersion} available — click to view`,
                      )
                    : bi('关于 HeyoSync、GitHub 主页与检查在线更新', 'About HeyoSync, GitHub & Updates')
                }
              >
                <svg
                  width="13"
                  height="13"
                  viewBox="0 0 24 24"
                  fill="currentColor"
                  aria-hidden="true"
                  style={{ flexShrink: 0, opacity: 0.85 }}
                >
                  <path d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.28-.01-1.02-.02-2-3.2.7-3.88-1.54-3.88-1.54-.52-1.33-1.28-1.69-1.28-1.69-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.76 2.7 1.25 3.36.96.1-.75.4-1.25.73-1.54-2.56-.29-5.25-1.28-5.25-5.7 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.08 11.08 0 0 1 5.79 0c2.21-1.49 3.18-1.18 3.18-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.43-2.7 5.4-5.27 5.69.41.36.78 1.07.78 2.15 0 1.55-.01 2.8-.01 3.18 0 .31.21.68.8.56A11.51 11.51 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z" />
                </svg>
                {availableUpdate?.hasUpdate && <span className="update-dot" />}
                <span>
                  v{snapshot.version}
                  {availableUpdate?.hasUpdate ? bi(' · 有新版本', ' · Update') : ''}
                </span>
              </button>
            </div>

            {nicOpen && (
              <div
                ref={nicPopoverRef}
                className="nic-popover"
                role="dialog"
                aria-label={bi('切换物理局域网网卡', 'Select LAN NIC')}
              >
                <div className="tv-pop-head">
                  <span>{bi('选择本机局域网网卡', 'Select Host LAN Adapter')}</span>
                  <button
                    type="button"
                    onClick={() => void handleChooseNic(null)}
                    style={{ color: 'var(--accent)', fontWeight: 600 }}
                  >
                    {bi('自动', 'Auto')}
                  </button>
                </div>
                {nics.length === 0 ? (
                  <div className="tv-pop-empty">{bi('未枚举到局域网 IPv4 网卡', 'No IPv4 LAN adapter found')}</div>
                ) : (
                  nics.map((n) => (
                    <button
                      key={`${n.name}-${n.ip}`}
                      type="button"
                      className={`tv-option${snapshot.hostLanIp === n.ip ? ' selected' : ''}`}
                      onClick={() => void handleChooseNic(n.ip)}
                    >
                      <span style={{ minWidth: 0 }}>
                        <div className="tv-opt-title">{n.name}</div>
                        <div className="tv-opt-tag num">
                          {n.ip} · {n.isVirtual ? bi('虚拟网卡', 'Virtual') : n.isWiredHint ? bi('有线', 'Ethernet') : bi('无线/物理', 'Wi-Fi / LAN')}
                        </div>
                      </span>
                      <span className={`pulse-dot ${n.isVirtual ? 'off' : 'idle'}`} />
                    </button>
                  ))
                )}
              </div>
            )}
          </footer>
        </main>

        <AdbModal
          open={adbOpen}
          selectedDevice={selectedDevice}
          onClose={closeAdb}
          onToast={showToast}
          onSwitchCastMode={(target) => {
            setAdbOpen(false);
            setView(target);
          }}
        />

        <DiagnosticsModal
          open={diagOpen}
          refreshTick={diagRefreshTick}
          onClose={closeDiag}
          onQuickAction={handleDiagQuickAction}
          onToast={showToast}
        />

        <AboutUpdateModal
          open={aboutOpen}
          initialUpdate={availableUpdate}
          onUpdateFound={setAvailableUpdate}
          onClose={closeAbout}
          onToast={showToast}
        />

        {pinPrompt && (
          <div className="modal-mask" role="dialog" aria-label={bi('输入电视 4 位信任配对码', 'Enter 4-Digit TV PIN')}>
            <div className="modal-card" style={{ width: 352 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <strong style={{ fontSize: 15.5 }}>{bi('首次连接信任校验', 'First-Time Trust Verification')}</strong>
                <button
                  type="button"
                  className="circle-btn"
                  onClick={handleCancelPin}
                  aria-label={bi('关闭', 'Close')}
                >
                  ✕
                </button>
              </div>
              <div style={{ fontSize: 12.5, color: 'var(--muted)', lineHeight: 1.5 }}>
                {bi(
                  '电视屏幕已显示 4 位配对码：请在下方输入，或直接用遥控器点「允许并永久信任」（电脑将自动直通）。',
                  'A 4-digit PIN is shown on your TV. Enter it below, or click "Allow & Trust Forever" with your TV remote.',
                )}
              </div>
              <input
                type="text"
                className="mini-input num"
                style={{ textAlign: 'center', fontSize: 20, letterSpacing: '0.28em', fontWeight: 600 }}
                maxLength={4}
                placeholder="0000"
                value={pinInput}
                onChange={(e) => {
                  setPinInput(e.target.value.replace(/\D/g, '').slice(0, 4));
                  if (pinError) setPinError(null);
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && pinInput.length === 4) {
                    void handleSubmitPin();
                  } else if (e.key === 'Escape') {
                    handleCancelPin();
                  }
                }}
                autoFocus
              />
              {pinError && (
                <div style={{ fontSize: 12, color: 'var(--danger)', textAlign: 'center', marginTop: -4 }}>
                  {pinError}
                </div>
              )}
              <button
                type="button"
                className="cta-pill"
                style={{ width: '100%', justifyContent: 'center' }}
                disabled={pinInput.length !== 4 || pinVerifying}
                onClick={() => void handleSubmitPin()}
              >
                {pinVerifying ? bi('正在校验…', 'Verifying…') : bi('验证并信任本机', 'Verify & Trust PC')}
              </button>
            </div>
          </div>
        )}

        <SpotlightTour
          open={tourOpen}
          windowRef={windowRef}
          onClose={closeTour}
        />

        {toast && (
          <div
            className={`toast-pill${toast.err ? ' err' : ''}`}
            role="status"
            onMouseEnter={clearToastTimer}
            onMouseLeave={() => scheduleToastDismiss(toast.err || toast.onAction ? 4500 : 2200)}
          >
            <span className="toast-msg" title={toast.msg}>
              {toast.msg}
            </span>
            {toast.err ? (
              <button
                type="button"
                className="toast-action"
                onClick={openDiagnostics}
              >
                {diagOpen ? bi('刷新体检', 'Re-check') : bi('排查', 'Diagnose')}
              </button>
            ) : toast.onAction && toast.actionLabel ? (
              <button
                type="button"
                className="toast-action"
                onClick={toast.onAction}
              >
                {toast.actionLabel}
              </button>
            ) : null}
          </div>
        )}
      </div>

      <TooltipProvider />
    </div>
  );
}
