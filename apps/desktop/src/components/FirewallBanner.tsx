import { useI18n } from '../i18n';

interface FirewallBannerProps {
  visible: boolean;
  fixing: boolean;
  onFix: () => void;
}

/**
 * 紧凑单行防火墙提示：仅在未放行局域网入站规则时渲染
 */
export function FirewallBanner({ visible, fixing, onFix }: FirewallBannerProps) {
  const { bi } = useI18n();
  if (!visible) return null;

  return (
    <div className="fw-banner" role="status">
      <span
        style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}
        data-tip={bi(
          '仅通过单次 UAC 为 HeyoSync 放行专用/域网络入站，不扩大公网暴露',
          'Uses a single UAC prompt to allow HeyoSync on Private/Domain LAN only (never Public)',
        )}
      >
        <span className="pulse-dot warn" />
        <span>
          {bi(
            '尚未放行局域网入站，电视可能无法拉取媒体流',
            'LAN firewall inbound rule missing — TV may fail to connect',
          )}
        </span>
      </span>
      <button
        type="button"
        className="fw-banner-btn"
        disabled={fixing}
        onClick={onFix}
      >
        {fixing ? bi('正在放行…', 'Allowing…') : bi('一键放行', 'Allow LAN')}
      </button>
    </div>
  );
}
