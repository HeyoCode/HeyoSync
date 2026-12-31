import { useCallback, useEffect, useRef, useState } from 'react';
import gsap from 'gsap';
import { useI18n } from '../i18n';
import { api, isTauriRuntime, type DiagnosticReport } from '../types/ipc';

interface DiagnosticsModalProps {
  open: boolean;
  refreshTick: number;
  onClose: () => void;
  onQuickAction: (action: string) => Promise<void>;
  onToast: (msg: string, isErr?: boolean) => void;
}

export function DiagnosticsModal({
  open,
  refreshTick,
  onClose,
  onQuickAction,
  onToast,
}: DiagnosticsModalProps) {
  const { bi } = useI18n();
  const maskRef = useRef<HTMLDivElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);
  const [report, setReport] = useState<DiagnosticReport | null>(null);

  const runCheck = useCallback(async () => {
    if (!isTauriRuntime()) {
      onToast(bi('请在桌面端应用内运行本机端口与网络体检', 'Run diagnostics inside the desktop app'), true);
      return;
    }
    setLoading(true);
    try {
      const rep = await api.runCastDiagnostics();
      setReport(rep);
    } catch (err) {
      onToast(bi(`体检失败：${String(err)}`, `Diagnostics failed: ${String(err)}`), true);
    } finally {
      setLoading(false);
    }
  }, [onToast, bi]);

  useEffect(() => {
    if (open) {
      void runCheck();
    }
  }, [open, refreshTick, runCheck]);

  // Escape 关闭独立监听，与 GSAP 入场动效解耦
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  // 仅在弹窗打开瞬间执行一次轻量位移动效（不隐藏 opacity，杜绝重渲染导致不可见）
  useEffect(() => {
    if (!open || !cardRef.current) return;
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const ctx = gsap.context(() => {
      gsap.from(cardRef.current, {
        scale: 0.97,
        y: 10,
        duration: 0.2,
        ease: 'power3.out',
        clearProps: 'transform',
      });
    }, maskRef);
    return () => ctx.revert();
  }, [open]);

  if (!open) return null;

  const handleAction = async (action: string) => {
    if (busyAction) return;
    setBusyAction(action);
    try {
      if (action === 'reprepare_ports') {
        const pr = await api.preparePorts();
        onToast(
          pr.allReady
            ? bi('端口已重新检测并预留空闲通道', 'Ports checked and free channels reserved')
            : bi('部分端口受限，请查看占用进程', 'Some ports are occupied — check process list'),
          !pr.allReady,
        );
        await runCheck();
        return;
      }
      await onQuickAction(action);
      if (action !== 'open_adb' && action !== 'fallback_web') {
        await runCheck();
      }
    } catch (err) {
      onToast(String(err), true);
    } finally {
      setBusyAction(null);
    }
  };

  const handleExport = async () => {
    if (!isTauriRuntime() || exporting) return;
    setExporting(true);
    try {
      const path = await api.exportDiagnosticBundle();
      onToast(bi(`已导出脱敏诊断报告：${path}`, `Redacted diagnostics exported: ${path}`));
    } catch (err) {
      onToast(String(err), true);
    } finally {
      setExporting(false);
    }
  };

  return (
    <div
      className="modal-mask"
      ref={maskRef}
      role="dialog"
      aria-label={bi('投屏排查与端口自检', 'Diagnostics & Port Check')}
      onClick={(e) => {
        if (e.target === maskRef.current) onClose();
      }}
    >
      <div className="modal-card diag-card" ref={cardRef}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <strong style={{ fontSize: 15.5 }}>{bi('投屏排查与端口自检', 'Diagnostics & Port Check')}</strong>
          <button type="button" className="circle-btn" onClick={onClose} aria-label={bi('关闭', 'Close')}>
            ✕
          </button>
        </div>

        {report?.lastFailure && (
          <div className="diag-alert">
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
              <strong style={{ fontSize: 13 }}>{report.lastFailure.title}</strong>
              {report.lastFailure.quickAction && report.lastFailure.quickActionLabel && (
                <button
                  type="button"
                  className="diag-mini-btn"
                  disabled={busyAction !== null}
                  onClick={() => void handleAction(report.lastFailure!.quickAction!)}
                >
                  {busyAction === report.lastFailure.quickAction
                    ? bi('处理中…', 'Working…')
                    : report.lastFailure.quickActionLabel}
                </button>
              )}
            </div>
            <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 3 }}>
              {report.lastFailure.cause}
            </div>
            <ul className="diag-tips">
              {report.lastFailure.suggestions.slice(0, 2).map((s, idx) => (
                <li key={idx}>{s}</li>
              ))}
            </ul>
          </div>
        )}

        <div className="diag-list">
          {loading && !report ? (
            <div className="tv-pop-empty">
              {bi(
                '正在检测网卡、防火墙、端口占用、硬编与电视连通性…',
                'Checking NICs, firewall, port usage, hardware encoder & TV connectivity…',
              )}
            </div>
          ) : (
            (report?.checks ?? []).map((item) => {
              const dotClass =
                item.status === 'ok' ? '' : item.status === 'warn' ? 'warn' : 'err-dot';
              const isBusy = item.action !== null && busyAction === item.action;
              return (
                <div key={item.id} className="diag-row">
                  <div style={{ display: 'flex', alignItems: 'flex-start', gap: 9, minWidth: 0, flex: 1 }}>
                    <span className={`pulse-dot ${dotClass}`} style={{ marginTop: 5 }} />
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontSize: 12.5, fontWeight: 600 }}>{item.title}</div>
                      <div className="diag-detail num">{item.detail}</div>
                    </div>
                  </div>
                  {item.action && item.actionLabel && (
                    <button
                      type="button"
                      className="diag-mini-btn"
                      disabled={busyAction !== null}
                      onClick={() => void handleAction(item.action!)}
                    >
                      {isBusy ? bi('处理中…', 'Working…') : item.actionLabel}
                    </button>
                  )}
                </div>
              );
            })
          )}
        </div>

        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10 }}>
          <button
            type="button"
            className="dock-btn"
            disabled={exporting || !report}
            onClick={() => void handleExport()}
            data-tip={bi(
              '自动隐藏本地文件路径与隐私片名，导出至本地诊断日志目录',
              'Redacts local paths & media filenames before exporting JSON report',
            )}
          >
            {exporting ? bi('导出中…', 'Exporting…') : bi('导出脱敏报告', 'Export Report')}
          </button>
          <button
            type="button"
            className="cta-pill"
            style={{ height: 34, padding: '0 18px', fontSize: 12.5 }}
            disabled={loading || busyAction !== null}
            onClick={() => void runCheck()}
          >
            {loading ? bi('体检中…', 'Checking…') : bi('重新体检', 'Re-run Check')}
          </button>
        </div>
      </div>
    </div>
  );
}
