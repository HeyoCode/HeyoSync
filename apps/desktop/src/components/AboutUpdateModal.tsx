import { useCallback, useEffect, useState } from 'react';
import {
  api,
  formatBytes,
  isTauriRuntime,
  type AppMetaInfo,
  type UpdateCheckResult,
  type UpdateProgressEvent,
} from '../types/ipc';

interface AboutUpdateModalProps {
  open: boolean;
  initialUpdate: UpdateCheckResult | null;
  onUpdateFound: (info: UpdateCheckResult | null) => void;
  onClose: () => void;
  onToast: (msg: string, err?: boolean) => void;
}

const FALLBACK_META: AppMetaInfo = {
  appName: 'HeyoSync',
  version: '0.1.1',
  embeddedTvVersion: '0.1.4',
  embeddedTvVersionCode: 5,
  author: 'Heyo',
  license: 'MIT License',
  githubRepoUrl: 'https://github.com/HeyoCode/HeyoSync',
  githubAuthorUrl: 'https://github.com/HeyoCode',
  githubReleasesUrl: 'https://github.com/HeyoCode/HeyoSync/releases',
  githubIssuesUrl: 'https://github.com/HeyoCode/HeyoSync/issues',
  mirrorPrefix: '',
  mirrorPresets: [
    {
      id: 'gh-proxy',
      name: 'GH-Proxy 全球',
      prefix: 'https://gh-proxy.com/',
      description: 'Cloudflare 边缘节点，通用稳定',
    },
    {
      id: 'hk-gh-proxy',
      name: 'GH-Proxy 香港',
      prefix: 'https://hk.gh-proxy.com/',
      description: '香港近源节点，国内延迟低',
    },
    {
      id: 'ghproxy-net',
      name: 'GHProxy 备用',
      prefix: 'https://ghproxy.net/',
      description: '备用公共开源加速节点',
    },
  ],
};

export function AboutUpdateModal({
  open,
  initialUpdate,
  onUpdateFound,
  onClose,
  onToast,
}: AboutUpdateModalProps) {
  const [meta, setMeta] = useState<AppMetaInfo>(FALLBACK_META);
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(initialUpdate);
  const [checking, setChecking] = useState(false);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [updating, setUpdating] = useState(false);
  const [progress, setProgress] = useState<UpdateProgressEvent | null>(null);
  const [mirrorOpen, setMirrorOpen] = useState(false);
  const [customMirror, setCustomMirror] = useState('');
  const [savingMirror, setSavingMirror] = useState(false);

  useEffect(() => {
    setUpdateInfo(initialUpdate);
  }, [initialUpdate]);

  useEffect(() => {
    if (!open || !isTauriRuntime()) return;
    api
      .getAppMeta()
      .then((m) => {
        setMeta(m);
        setCustomMirror(m.mirrorPrefix);
      })
      .catch(() => {});
  }, [open]);

  useEffect(() => {
    if (!open || !isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    api
      .onUpdateProgress((p) => {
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

  const handleOpenLink = useCallback(
    async (url: string) => {
      try {
        if (isTauriRuntime()) {
          await api.openExternalUrl(url);
        } else {
          window.open(url, '_blank', 'noopener,noreferrer');
        }
      } catch (e) {
        onToast(String(e), true);
      }
    },
    [onToast],
  );

  const handleCheckUpdate = useCallback(async () => {
    if (checking || updating) return;
    setChecking(true);
    setCheckError(null);
    try {
      if (!isTauriRuntime()) {
        setCheckError('预览模式无法连接在线更新服务');
        return;
      }
      const res = await api.checkForUpdates(false);
      setUpdateInfo(res);
      if (res?.hasUpdate) {
        onUpdateFound(res);
        onToast(`发现新版本 v${res.latestVersion}`);
      } else if (res) {
        onUpdateFound(null);
        onToast(`当前已是最新版本 v${res.currentVersion}`);
      }
    } catch (e) {
      setCheckError(String(e));
    } finally {
      setChecking(false);
    }
  }, [checking, updating, onToast, onUpdateFound]);

  const handleSelectMirror = useCallback(
    async (prefix: string) => {
      setSavingMirror(true);
      try {
        const saved = isTauriRuntime() ? await api.setUpdateMirror(prefix) : prefix.trim();
        setMeta((prev) => ({ ...prev, mirrorPrefix: saved }));
        setCustomMirror(saved);
        onToast(saved ? `已切换下载加速镜像` : '已恢复 GitHub 官方直连');
      } catch (e) {
        onToast(String(e), true);
      } finally {
        setSavingMirror(false);
      }
    },
    [onToast],
  );

  const handleInstallUpdate = useCallback(async () => {
    if (!updateInfo || updating) return;
    setUpdating(true);
    setCheckError(null);
    setProgress({
      stage: 'downloading',
      downloadedBytes: 0,
      totalBytes: updateInfo.assetSize ?? 0,
      percent: 0,
      message: '正在准备下载更新包…',
    });
    try {
      await api.downloadAndInstallUpdate(updateInfo, meta.mirrorPrefix || null);
      onToast('校验通过，正在自动替换并重启 HeyoSync…');
    } catch (e) {
      setCheckError(String(e));
      setProgress(null);
      setUpdating(false);
    }
  }, [updateInfo, updating, meta.mirrorPrefix, onToast]);

  if (!open) return null;

  const activeMirrorLabel =
    meta.mirrorPresets.find((p) => p.prefix === meta.mirrorPrefix)?.name ||
    (meta.mirrorPrefix ? '自定义镜像' : 'GitHub 官方直连');

  return (
    <div
      className="modal-mask"
      role="dialog"
      aria-label="关于 HeyoSync 与在线更新"
      onClick={(e) => {
        if (e.target === e.currentTarget && !updating) onClose();
      }}
    >
      <div className="modal-card about-modal">
        {/* 标题栏 */}
        <div className="about-head">
          <div className="about-brand">
            <div className="brand-dot" style={{ width: 32, height: 32, borderRadius: 10 }}>
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1">
                <rect x="2.5" y="4.5" width="19" height="13" rx="2.5" />
                <path d="M8 20h8" strokeLinecap="round" />
              </svg>
            </div>
            <div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 7 }}>
                <strong style={{ fontSize: 15.5 }}>{meta.appName}</strong>
                <span className="about-ver-badge num">v{meta.version}</span>
                <span className="about-tv-badge num">TV v{meta.embeddedTvVersion}</span>
              </div>
              <div style={{ fontSize: 12, color: 'var(--muted)', marginTop: 2 }}>
                作者 <strong style={{ color: 'var(--text)', fontWeight: 600 }}>{meta.author}</strong> · {meta.license} · 局域网原生超清投屏引擎
              </div>
            </div>
          </div>
          <button
            type="button"
            className="circle-btn"
            disabled={updating}
            onClick={onClose}
            aria-label="关闭"
          >
            ✕
          </button>
        </div>

        {/* GitHub 页面快捷胶囊 */}
        <div className="about-links">
          <button
            type="button"
            className="about-link-pill"
            onClick={() => void handleOpenLink(meta.githubRepoUrl)}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor">
              <path d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.28-.01-1.02-.02-2-3.2.7-3.88-1.54-3.88-1.54-.52-1.33-1.28-1.69-1.28-1.69-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.76 2.7 1.25 3.36.96.1-.75.4-1.25.73-1.54-2.56-.29-5.25-1.28-5.25-5.7 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.08 11.08 0 0 1 5.79 0c2.21-1.49 3.18-1.18 3.18-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.43-2.7 5.4-5.27 5.69.41.36.78 1.07.78 2.15 0 1.55-.01 2.8-.01 3.18 0 .31.21.68.8.56A11.51 11.51 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z" />
            </svg>
            <span>GitHub 主页</span>
          </button>
          <button
            type="button"
            className="about-link-pill"
            onClick={() => void handleOpenLink(meta.githubReleasesUrl)}
          >
            <span>📦 Releases</span>
          </button>
          <button
            type="button"
            className="about-link-pill"
            onClick={() => void handleOpenLink(meta.githubIssuesUrl)}
          >
            <span>💬 问题反馈</span>
          </button>
          <button
            type="button"
            className="about-link-pill"
            onClick={() => void handleOpenLink(meta.githubAuthorUrl)}
          >
            <span>👤 作者主页</span>
          </button>
        </div>

        {/* 在线更新卡片 */}
        <div className="update-box">
          <div className="update-box-head">
            <div>
              <div style={{ fontSize: 13.5, fontWeight: 600 }}>
                {updateInfo?.hasUpdate
                  ? `发现新版本 v${updateInfo.latestVersion}`
                  : updateInfo
                    ? `已是最新版本 v${updateInfo.currentVersion}`
                    : '在线更新'}
              </div>
              <div style={{ fontSize: 11.5, color: 'var(--muted)', marginTop: 2 }}>
                下载路线：{activeMirrorLabel} · 全程强制 SHA-256 校验
              </div>
            </div>
            <button
              type="button"
              className="ghost-pill"
              disabled={checking || updating}
              onClick={() => void handleCheckUpdate()}
            >
              {checking ? '检查中…' : '检查更新'}
            </button>
          </div>

          {updateInfo?.hasUpdate && (
            <div className="update-notes-wrap">
              {updateInfo.releaseNotes && (
                <div className="update-notes">
                  {updateInfo.releaseNotes.slice(0, 420)}
                  {updateInfo.releaseNotes.length > 420 ? '…' : ''}
                </div>
              )}
              <div className="update-actions">
                <button
                  type="button"
                  className="cta-pill"
                  style={{ height: 34, fontSize: 12.5, padding: '0 16px' }}
                  disabled={updating || !updateInfo.downloadUrl}
                  onClick={() => void handleInstallUpdate()}
                >
                  {updating
                    ? '正在更新…'
                    : `立即更新并重启${updateInfo.assetSize ? ` (${formatBytes(updateInfo.assetSize)})` : ''}`}
                </button>
                <button
                  type="button"
                  className="ghost-pill"
                  disabled={updating}
                  onClick={() => void handleOpenLink(updateInfo.releaseUrl)}
                >
                  浏览器下载
                </button>
              </div>
            </div>
          )}

          {progress && (
            <div className="update-progress">
              <div className="update-prog-row">
                <span>{progress.message}</span>
                <span className="num">{progress.percent}%</span>
              </div>
              <div className="update-prog-track">
                <div className="update-prog-bar" style={{ width: `${progress.percent}%` }} />
              </div>
            </div>
          )}

          {checkError && (
            <div className="update-err">
              <span>{checkError}</span>
              <button
                type="button"
                className="ghost-pill"
                style={{ height: 26, fontSize: 11.5, flexShrink: 0 }}
                onClick={() => void handleOpenLink(meta.githubReleasesUrl)}
              >
                手动打开 Releases
              </button>
            </div>
          )}

          {/* 可选 GitHub 镜像加速折叠区 */}
          <div className="mirror-section">
            <button
              type="button"
              className="mirror-toggle"
              onClick={() => setMirrorOpen((v) => !v)}
            >
              <span>自定义 GitHub 镜像加速前缀（可选）</span>
              <span>{mirrorOpen ? '收起 ▲' : '展开 ▼'}</span>
            </button>

            {mirrorOpen && (
              <div className="mirror-panel">
                <div className="mirror-chips">
                  <button
                    type="button"
                    className={`mirror-chip${meta.mirrorPrefix === '' ? ' active' : ''}`}
                    disabled={savingMirror || updating}
                    onClick={() => void handleSelectMirror('')}
                  >
                    直连官方源
                  </button>
                  {meta.mirrorPresets.map((preset) => (
                    <button
                      key={preset.id}
                      type="button"
                      className={`mirror-chip${meta.mirrorPrefix === preset.prefix ? ' active' : ''}`}
                      disabled={savingMirror || updating}
                      onClick={() => void handleSelectMirror(preset.prefix)}
                      data-tip={`${preset.prefix} · ${preset.description}`}
                    >
                      {preset.name}
                    </button>
                  ))}
                </div>
                <div className="mirror-custom-row">
                  <input
                    type="text"
                    className="mini-input"
                    style={{ height: 32, fontSize: 12 }}
                    placeholder="留空直连官方源，或输入 https://你的镜像域名/"
                    value={customMirror}
                    disabled={savingMirror || updating}
                    onChange={(e) => setCustomMirror(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        void handleSelectMirror(customMirror);
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="ghost-pill"
                    style={{ height: 32, flexShrink: 0 }}
                    disabled={savingMirror || updating}
                    onClick={() => void handleSelectMirror(customMirror)}
                  >
                    保存
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
