interface FirewallBannerProps {
  visible: boolean;
  fixing: boolean;
  onFix: () => void;
}

/**
 * 紧凑单行防火墙提示：仅在未放行局域网入站规则时渲染
 */
export function FirewallBanner({ visible, fixing, onFix }: FirewallBannerProps) {
  if (!visible) return null;

  return (
    <div className="fw-banner" role="status">
      <span
        style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}
        data-tip="仅通过单次 UAC 为 HeyoSync 放行专用/域网络入站，不扩大公网暴露"
      >
        <span className="pulse-dot warn" />
        <span>尚未放行局域网入站，电视可能无法拉取媒体流</span>
      </span>
      <button
        type="button"
        className="fw-banner-btn"
        disabled={fixing}
        onClick={onFix}
      >
        {fixing ? '正在放行…' : '一键放行'}
      </button>
    </div>
  );
}
