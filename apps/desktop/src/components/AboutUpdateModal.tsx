import { useCallback, useEffect, useState } from 'react';
import { useI18n } from '../i18n';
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
  version: '0.3.2',
  embeddedTvVersion: '0.1.9',
  embeddedTvVersionCode: 10,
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
  const { bi, lang, setLang } = useI18n();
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
    if (!open) return;
    setCheckError(null);
    if (!isTauriRuntime()) return;
    api
      .getAppMeta()
      .then((m) => {
        setMeta(m);
        setCustomMirror(m.mirrorPrefix);
      })
      .catch(() => {});
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !updating) onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [open, updating, onClose]);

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
        setCheckError(bi('预览模式无法连接在线更新服务', 'Online update check is unavailable in preview mode'));
        return;
      }
      const res = await api.checkForUpdates(false);
      setUpdateInfo(res);
      if (res?.hasUpdate) {
        onUpdateFound(res);
        onToast(bi(`发现新版本 v${res.latestVersion}`, `New version v${res.latestVersion} available`));
      } else if (res) {
        onUpdateFound(null);
        onToast(bi(`当前已是最新版本 v${res.currentVersion}`, `Already up to date (v${res.currentVersion})`));
      }
    } catch (e) {
      setCheckError(String(e));
    } finally {
      setChecking(false);
    }
  }, [checking, updating, onToast, onUpdateFound, bi]);

  const handleSelectMirror = useCallback(
    async (prefix: string) => {
      setSavingMirror(true);
      try {
        const saved = isTauriRuntime() ? await api.setUpdateMirror(prefix) : prefix.trim();
        setMeta((prev) => ({ ...prev, mirrorPrefix: saved }));
        setCustomMirror(saved);
        onToast(
          saved
            ? bi('已切换下载加速镜像', 'Download mirror saved')
            : bi('已恢复 GitHub 官方直连', 'Restored direct GitHub connection'),
        );
      } catch (e) {
        onToast(String(e), true);
      } finally {
        setSavingMirror(false);
      }
    },
    [onToast, bi],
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
      message: bi('正在准备下载更新包…', 'Preparing update download…'),
    });
    try {
      await api.downloadAndInstallUpdate(meta.mirrorPrefix || null);
      onToast(bi('校验通过，正在自动替换并重启 HeyoSync…', 'SHA-256 verified, restarting HeyoSync…'));
    } catch (e) {
      setCheckError(String(e));
      setProgress(null);
      setUpdating(false);
    }
  }, [updateInfo, updating, meta.mirrorPrefix, onToast, bi]);

  if (!open) return null;

  const getMirrorName = (id: string, fallback: string) => {
    if (id === 'gh-proxy') return bi('GH-Proxy 全球', 'GH-Proxy Global');
    if (id === 'hk-gh-proxy') return bi('GH-Proxy 香港', 'GH-Proxy Hong Kong');
    if (id === 'ghproxy-net') return bi('GHProxy 备用', 'GHProxy Backup');
    return fallback;
  };
  const getMirrorDesc = (id: string, fallback: string) => {
    if (id === 'gh-proxy') return bi('Cloudflare 边缘节点，通用稳定', 'Cloudflare edge node, globally stable');
    if (id === 'hk-gh-proxy') return bi('香港近源节点，国内延迟低', 'Hong Kong edge node, low latency in CN');
    if (id === 'ghproxy-net') return bi('备用公共开源加速节点', 'Backup public open-source mirror');
    return fallback;
  };

  const matchedPreset = meta.mirrorPresets.find((p) => p.prefix === meta.mirrorPrefix);
  const activeMirrorLabel = matchedPreset
    ? getMirrorName(matchedPreset.id, matchedPreset.name)
    : meta.mirrorPrefix
      ? bi('自定义镜像', 'Custom Mirror')
      : bi('GitHub 官方直连', 'Direct GitHub');

  return (
    <div
      className="modal-mask"
      role="dialog"
      aria-label={bi('关于 HeyoSync 与在线更新', 'About HeyoSync & Updates')}
      onClick={(e) => {
        if (e.target === e.currentTarget && !updating) onClose();
      }}
    >
      <div className="modal-card about-modal">
        {/* 标题栏 */}
        <div className="about-head">
          <div className="about-brand">
            <div className="brand-icon" style={{ width: 32, height: 32, borderRadius: 10 }}>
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
                {bi('作者', 'By')}{' '}
                <strong style={{ color: 'var(--text)', fontWeight: 600 }}>{meta.author}</strong> · {meta.license} ·{' '}
                {bi('局域网原生超清投屏引擎', 'LAN Native 2K/4K Casting Engine')}
              </div>
            </div>
          </div>
          <button
            type="button"
            className="circle-btn"
            disabled={updating}
            onClick={onClose}
            aria-label={bi('关闭', 'Close')}
          >
            ✕
          </button>
        </div>

        {/* GitHub 页面快捷胶囊 + 语言同步切换 */}
        <div className="about-links">
          <button
            type="button"
            className="about-link-pill"
            onClick={() => void handleOpenLink(meta.githubRepoUrl)}
          >
            <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor">
              <path d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.28-.01-1.02-.02-2-3.2.7-3.88-1.54-3.88-1.54-.52-1.33-1.28-1.69-1.28-1.69-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.76 2.7 1.25 3.36.96.1-.75.4-1.25.73-1.54-2.56-.29-5.25-1.28-5.25-5.7 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.08 11.08 0 0 1 5.79 0c2.21-1.49 3.18-1.18 3.18-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.43-2.7 5.4-5.27 5.69.41.36.78 1.07.78 2.15 0 1.55-.01 2.8-.01 3.18 0 .31.21.68.8.56A11.51 11.51 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5Z" />
            </svg>
            <span>{bi('GitHub 主页', 'GitHub Repo')}</span>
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
            <span>{bi('💬 问题反馈', '💬 Issues')}</span>
          </button>
          <button
            type="button"
            className="about-link-pill"
            onClick={() => void handleOpenLink(meta.githubAuthorUrl)}
          >
            <span>{bi('👤 作者主页', '👤 Author')}</span>
          </button>
          <button
            type="button"
            className="about-link-pill"
            onClick={() => setLang(lang === 'en' ? 'zh-CN' : 'en')}
            data-tip={bi(
              '切换界面语言，已连接的电视端将自动同步切换',
              'Switch UI language; connected HeyoSync TV updates automatically',
            )}
          >
            <span>🌐 {lang === 'en' ? '简体中文' : 'English'}</span>
          </button>
        </div>

        {/* 在线更新卡片 */}
        <div className="update-box">
          <div className="update-box-head">
            <div>
              <div style={{ fontSize: 13.5, fontWeight: 600 }}>
                {updateInfo?.hasUpdate
                  ? bi(`发现新版本 v${updateInfo.latestVersion}`, `Update Available: v${updateInfo.latestVersion}`)
                  : updateInfo
                    ? bi(`已是最新版本 v${updateInfo.currentVersion}`, `Up to Date (v${updateInfo.currentVersion})`)
                    : bi('在线更新', 'Online Updates')}
              </div>
              <div style={{ fontSize: 11.5, color: 'var(--muted)', marginTop: 2 }}>
                {bi(
                  `下载路线：${activeMirrorLabel} · 全程强制 SHA-256 校验`,
                  `Route: ${activeMirrorLabel} · SHA-256 Verified`,
                )}
              </div>
            </div>
            <button
              type="button"
              className="ghost-pill"
              disabled={checking || updating}
              onClick={() => void handleCheckUpdate()}
            >
              {checking ? bi('检查中…', 'Checking…') : bi('检查更新', 'Check Now')}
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
                    ? bi('正在更新…', 'Updating…')
                    : `${bi('立即更新并重启', 'Update & Restart')}${updateInfo.assetSize ? ` (${formatBytes(updateInfo.assetSize)})` : ''}`}
                </button>
                <button
                  type="button"
                  className="ghost-pill"
                  disabled={updating}
                  onClick={() => void handleOpenLink(updateInfo.releaseUrl)}
                >
                  {bi('浏览器下载', 'Download in Browser')}
                </button>
              </div>
            </div>
          )}

          {progress && (
            <div className="update-progress">
              <div className="update-prog-row">
                <span>{progress.message}</span>
                <span className="num">{Math.min(100, Math.max(0, Math.round(progress.percent)))}%</span>
              </div>
              <div className="update-prog-track">
                <div
                  className="update-prog-bar"
                  style={{ width: `${Math.min(100, Math.max(0, progress.percent))}%` }}
                />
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
                {bi('手动打开 Releases', 'Open Releases')}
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
              <span>{bi('自定义 GitHub 镜像加速前缀（可选）', 'Custom GitHub Mirror Prefix (Optional)')}</span>
              <span>{mirrorOpen ? bi('收起 ▲', 'Hide ▲') : bi('展开 ▼', 'Show ▼')}</span>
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
                    {bi('直连官方源', 'Direct GitHub')}
                  </button>
                  {meta.mirrorPresets.map((preset) => (
                    <button
                      key={preset.id}
                      type="button"
                      className={`mirror-chip${meta.mirrorPrefix === preset.prefix ? ' active' : ''}`}
                      disabled={savingMirror || updating}
                      onClick={() => void handleSelectMirror(preset.prefix)}
                      data-tip={`${preset.prefix} · ${getMirrorDesc(preset.id, preset.description)}`}
                    >
                      {getMirrorName(preset.id, preset.name)}
                    </button>
                  ))}
                </div>
                <div className="mirror-custom-row">
                  <input
                    type="text"
                    className="mini-input"
                    style={{ height: 32, fontSize: 12 }}
                    placeholder={bi(
                      '留空直连官方源，或输入 https://你的镜像域名/',
                      'Leave empty for direct, or enter https://your-mirror/',
                    )}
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
                    {bi('保存', 'Save')}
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
