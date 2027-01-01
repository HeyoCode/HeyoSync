import type { BrandSlug } from '../assets/tv-brands';
import type { DeployProgress, TvDevice } from '../types/ipc';

export type AdbGuideId =
  | 'xiaomi'
  | 'hisense'
  | 'tcl'
  | 'skyworth'
  | 'huawei'
  | 'sony'
  | 'android-11-tls'
  | 'dangbei'
  | 'xgimi'
  | 'cn-android'
  | 'generic-box';

export interface BiText {
  zh: string;
  en: string;
}

export interface AdbGuideStep {
  title: BiText;
  /** 菜单路径胶囊（前端渲染为 › 连接的视觉路径） */
  path: BiText[];
}

export interface AdbBrandGuide {
  id: AdbGuideId;
  brandSlug: BrandSlug;
  label: BiText;
  shortLabel: BiText;
  systemBadge: BiText;
  recommendedMode: '5555' | 'tls';
  steps: AdbGuideStep[];
  pitfall?: BiText;
}

export interface UnsupportedAdbSystem {
  brand: 'lg' | 'samsung' | 'apple-tv';
  brandLabel: BiText;
  osName: BiText;
  reason: BiText;
}

export type AdbErrorCategory =
  | 'not-enabled'
  | 'unauthorized'
  | 'pairing'
  | 'install-blocked'
  | 'older-sdk'
  | 'storage-full'
  | 'abi-mismatch'
  | 'sig-conflict'
  | 'other';

const UNSUPPORTED_SYSTEMS: Record<'lg' | 'samsung' | 'apple-tv', UnsupportedAdbSystem> = {
  lg: {
    brand: 'lg',
    brandLabel: { zh: 'LG 电视', en: 'LG TV' },
    osName: { zh: 'webOS 封闭系统', en: 'LG webOS' },
    reason: {
      zh: 'LG 电视搭载 webOS 系统，无法安装 Android 接收端 APK，也不支持 ADB 调试。请直接使用免装「推影片 (DLNA)」或「网页码」投屏。',
      en: 'LG TVs run webOS and cannot install Android APKs or use ADB. Use Zero-Install "Push Movie (DLNA)" or "Web Cast" directly.',
    },
  },
  samsung: {
    brand: 'samsung',
    brandLabel: { zh: '三星电视', en: 'Samsung TV' },
    osName: { zh: 'Tizen 封闭系统', en: 'Samsung Tizen' },
    reason: {
      zh: '三星智能电视搭载 Tizen 系统，无法安装 Android 接收端 APK，也不支持 ADB 调试。请直接使用免装「推影片 (DLNA)」或「网页码」投屏。',
      en: 'Samsung Smart TVs run Tizen and cannot install Android APKs or use ADB. Use Zero-Install "Push Movie (DLNA)" or "Web Cast" directly.',
    },
  },
  'apple-tv': {
    brand: 'apple-tv',
    brandLabel: { zh: 'Apple TV', en: 'Apple TV' },
    osName: { zh: 'tvOS 封闭系统', en: 'Apple tvOS' },
    reason: {
      zh: 'Apple TV 搭载 tvOS 系统，不支持 Android APK 或 ADB 推送（且默认未自带原生 DLNA 服务）。推荐使用跨系统免装「网页码」在任意浏览器观看。',
      en: 'Apple TV runs tvOS and does not support Android APKs, ADB, or built-in DLNA. Use Zero-Install "Web Cast" on any browser-capable screen.',
    },
  },
};

export function getUnsupportedSystemInfo(brand?: BrandSlug | null): UnsupportedAdbSystem | null {
  if (brand === 'lg' || brand === 'samsung' || brand === 'apple-tv') {
    return UNSUPPORTED_SYSTEMS[brand];
  }
  return null;
}

export const ADB_BRAND_GUIDES: readonly AdbBrandGuide[] = [
  {
    id: 'xiaomi',
    brandSlug: 'xiaomi',
    label: { zh: '小米 / Redmi 电视', en: 'Xiaomi / Redmi TV' },
    shortLabel: { zh: '小米 / Redmi', en: 'Xiaomi' },
    systemBadge: { zh: 'MIUI TV / 澎湃 OS', en: 'MIUI TV / HyperOS' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '开启开发者模式', en: 'Enable Developer Mode' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '关于', en: 'About' },
          { zh: '产品型号（连按确认键 7 次）', en: 'Product Model (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '开启 ADB 调试', en: 'Turn on ADB Debugging' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '账号与安全', en: 'Account & Security' },
          { zh: 'ADB 调试 → 允许', en: 'ADB Debugging → Allow' },
        ],
      },
      {
        title: { zh: '允许未知来源安装', en: 'Allow Unknown Sources' },
        path: [
          { zh: '账号与安全', en: 'Account & Security' },
          { zh: '安装未知来源的应用 → 允许', en: 'Install Unknown Apps → Allow' },
        ],
      },
    ],
    pitfall: {
      zh: '澎湃 OS / 新版 MIUI TV 若推送后安装被拦截，请在「账号与安全 / 电视管家」暂时关闭应用风险拦截；部分新机型也可点上方「Android 11+ 无线」配对。',
      en: 'On newer HyperOS / MIUI TV, disable app risk blocking in Security if installation is blocked. Newer models can also click "Android 11+" above.',
    },
  },
  {
    id: 'hisense',
    brandSlug: 'hisense',
    label: { zh: '海信 / Vidda / 东芝', en: 'Hisense / Vidda / Toshiba' },
    shortLabel: { zh: '海信 / Vidda', en: 'Hisense' },
    systemBadge: { zh: '聚好看 / VIDAA', en: 'VIDAA / Android TV' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '进入本机信息或关于页', en: 'Open About / System Info' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统 / 本机信息', en: 'System / About' },
          { zh: '软件版本（连按确认键 7 次）', en: 'Build Version (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '打开 ADB / 调试模式', en: 'Enable ADB / Debug Mode' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '通用 / 开发者选项', en: 'General / Developer Options' },
          { zh: '调试模式 / ADB 调试 → 开启', en: 'ADB Debugging → On' },
        ],
      },
      {
        title: { zh: '放行第三方应用安装', en: 'Allow Unknown Sources' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '安全 / 商场模式', en: 'Security / Permissions' },
          { zh: '允许安装未知来源应用', en: 'Allow Unknown Sources' },
        ],
      },
    ],
    pitfall: {
      zh: '海信跨代系统菜单差异较大：若未见调试项，可在设置搜索框搜“ADB / 调试”或点上方「Android 11+ 无线」；海外纯 VIDAA（非安卓）机型请改用免装推影片或网页码。',
      en: 'Menu paths vary across Hisense generations — try searching "ADB" in Settings or click "Android 11+" above. Non-Android global VIDAA TVs should use Zero-Install DLNA or Web Cast.',
    },
  },
  {
    id: 'tcl',
    brandSlug: 'tcl',
    label: { zh: 'TCL / 雷鸟电视', en: 'TCL / FFALCON TV' },
    shortLabel: { zh: 'TCL / 雷鸟', en: 'TCL' },
    systemBadge: { zh: '灵控桌面 / Android TV', en: 'TCL / Android TV' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '解锁开发者选项', en: 'Unlock Developer Options' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统', en: 'System' },
          { zh: '关于本机 → 版本号（连按 7 次）', en: 'About → Build (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '开启网络调试 / ADB', en: 'Enable Network / ADB Debugging' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统', en: 'System' },
          { zh: '开发者选项 → 网络调试 / ADB 调试', en: 'Developer Options → ADB Debugging' },
        ],
      },
      {
        title: { zh: '允许未知来源安装', en: 'Allow Unknown Apps' },
        path: [
          { zh: '电视卫士 / 安全设置', en: 'TV Guard / Security' },
          { zh: '未知来源应用安装 → 允许', en: 'Install Unknown Apps → Allow' },
        ],
      },
    ],
    pitfall: {
      zh: '部分雷鸟机型开启网络调试后需重开一次开关或重启电视，5555 端口才会正式监听。',
      en: 'Some TCL / FFALCON models require toggling ADB off/on or rebooting the TV once before port 5555 begins listening.',
    },
  },
  {
    id: 'skyworth',
    brandSlug: 'skyworth',
    label: { zh: '创维 / 酷开电视', en: 'Skyworth / Coocaa TV' },
    shortLabel: { zh: '创维 / 酷开', en: 'Skyworth' },
    systemBadge: { zh: '酷开 OS / Android TV', en: 'Coocaa OS' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '解锁开发者模式', en: 'Unlock Developer Options' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '本机信息 / 关于', en: 'System Info / About' },
          { zh: '软件版本（连按确认键 7 次）', en: 'Software Version (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '打开 ADB 调试开关', en: 'Enable ADB Debugging' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '通用 / 开发者选项', en: 'General / Developer Options' },
          { zh: 'ADB 调试 → 开启', en: 'ADB Debugging → On' },
        ],
      },
      {
        title: { zh: '开启未知来源应用权限', en: 'Allow Unknown Sources' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '账号与安全', en: 'Account & Security' },
          { zh: '安装未知来源应用 → 允许', en: 'Unknown Sources → Allow' },
        ],
      },
    ],
    pitfall: {
      zh: '部分高版本酷开固件屏蔽了常规菜单中的 ADB 开关；若检测始终未通，可将便携包内 resources\\heyosync-tv.apk 拷入 U 盘安装，或改用免装模式。',
      en: 'Some locked Coocaa firmware disables ADB in regular menus. If port detection stays closed, sideload resources\\heyosync-tv.apk via USB or use Zero-Install casting.',
    },
  },
  {
    id: 'huawei',
    brandSlug: 'huawei',
    label: { zh: '华为 / 荣耀智慧屏', en: 'Huawei / Honor Vision' },
    shortLabel: { zh: '华为 / 荣耀', en: 'Huawei' },
    systemBadge: { zh: 'HarmonyOS', en: 'HarmonyOS' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '关闭纯净模式并解锁开发者选项', en: 'Exit Pure Mode & Unlock Dev Options' },
        path: [
          { zh: '设置 → 系统 → 纯净模式（先退出）', en: 'Settings → System → Exit Pure Mode' },
          { zh: '关于 → 版本号（连按 7 次）', en: 'About → Build Number (7×)' },
        ],
      },
      {
        title: { zh: '开启 USB 与网络/WLAN 调试', en: 'Enable USB & Network/WLAN Debugging' },
        path: [
          { zh: '设置 → 系统', en: 'Settings → System' },
          { zh: '开发者选项 → USB 调试 + 网络/WLAN 调试', en: 'Developer Options → USB + WLAN Debug' },
        ],
      },
      {
        title: { zh: '放行 ADB 安装与外部来源应用', en: 'Allow ADB & External App Installs' },
        path: [
          { zh: '安全与隐私 / 开发者选项', en: 'Security / Developer Options' },
          { zh: '外部来源应用下载 + 允许 ADB 安装', en: 'External Apps + Allow ADB Install' },
        ],
      },
    ],
    pitfall: {
      zh: '部分 HarmonyOS 3/4 智慧屏默认未开放局域网 5555 端口（且无 6 位无线配对码）：如检测不通，直接将便携包内 resources\\heyosync-tv.apk 拷至 U 盘插上智慧屏安装最快。',
      en: 'Some HarmonyOS 3/4 screens block LAN port 5555 without Android 11+ pairing: if port check fails, copy resources\\heyosync-tv.apk to a USB drive to install once.',
    },
  },
  {
    id: 'sony',
    brandSlug: 'sony',
    label: { zh: '索尼 BRAVIA 电视', en: 'Sony BRAVIA TV' },
    shortLabel: { zh: '索尼 BRAVIA', en: 'Sony' },
    systemBadge: { zh: 'Google TV / Android TV', en: 'Google TV / Android TV' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '开启开发者选项', en: 'Enable Developer Options' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统（旧版：设备偏好设置）', en: 'System (or Device Preferences)' },
          { zh: '关于 → 内部版本号（连按 7 次）', en: 'About → OS Build (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '开启网络调试或无线调试', en: 'Enable Network or Wireless Debugging' },
        path: [
          { zh: '开发者选项', en: 'Developer Options' },
          { zh: '老款开「ADB/网络调试」；新款 Google TV 开「无线调试」', en: 'Legacy: Network ADB; Google TV: Wireless Debugging' },
        ],
      },
      {
        title: { zh: '允许未知来源应用', en: 'Allow Unknown Sources' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '应用 → 安全和限制', en: 'Apps → Security & Restrictions' },
          { zh: '未知来源 → 允许', en: 'Unknown Sources → Allow' },
        ],
      },
    ],
    pitfall: {
      zh: '注意：原生 Google TV 仅开「USB 调试」不会监听网络 5555 端口！近几年索尼 XR / X80~X95 系列请直接点右上角「Android 11+ 无线」用 6 位配对码安装。',
      en: 'Note: Turning on "USB Debugging" alone on Google TV does NOT open TCP port 5555! For recent Sony Google TVs, click "Android 11+" at top-right to pair via 6-digit code.',
    },
  },
  {
    id: 'android-11-tls',
    brandSlug: 'google-tv',
    label: { zh: 'Android 11+ / Google TV 无线调试', en: 'Android 11+ / Google TV Wireless' },
    shortLabel: { zh: 'Android 11+ 无线', en: 'Android 11+ TLS' },
    systemBadge: { zh: 'TLS 1.3 + 6 位配对码', en: 'TLS 1.3 + 6-Digit Code' },
    recommendedMode: 'tls',
    steps: [
      {
        title: { zh: '开启开发者选项与无线调试', en: 'Enable Developer Options & Wireless Debugging' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统 → 关于 → 版本号 ×7', en: 'System → About → Build ×7' },
          { zh: '开发者选项 → 开启「无线调试」', en: 'Developer Options → Wireless Debugging' },
        ],
      },
      {
        title: { zh: '记下主界面的连接端口', en: 'Note the Main Connect Port' },
        path: [
          { zh: '点进「无线调试」主页面', en: 'Open "Wireless Debugging" page' },
          { zh: '记下 IP 地址和动态连接端口（如 41823）', en: 'Note IP & Connect Port (e.g. 41823)' },
        ],
      },
      {
        title: { zh: '打开 6 位配对码并保持界面勿关', en: 'Open 6-Digit Code & Keep It Open' },
        path: [
          { zh: '点击「使用配对码配对设备」', en: 'Select "Pair device with pairing code"' },
          { zh: '将弹窗里的配对端口 + 6 位码填入下一步', en: 'Enter Pairing Port + 6-digit code in Step 2' },
        ],
      },
    ],
    pitfall: {
      zh: '千万不要按遥控器返回键关闭电视上的「6 位配对码」弹窗！一旦关闭，配对端口与配对码会立刻失效。已配对过的电脑后续只需填电视 IP 与主界面连接端口。',
      en: 'Do NOT close or press Back on the TV "6-digit pairing code" dialog — closing it immediately invalidates the port and code. Already-paired PCs only need IP + Connect Port.',
    },
  },
  {
    id: 'dangbei',
    brandSlug: 'dangbei',
    label: { zh: '当贝盒子 / 当贝投影', en: 'Dangbei Box / Projector' },
    shortLabel: { zh: '当贝', en: 'Dangbei' },
    systemBadge: { zh: '当贝 OS', en: 'Dangbei OS' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '开启开发者模式', en: 'Enable Developer Mode' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '关于', en: 'About' },
          { zh: '系统版本 / 设备型号（连按 7 次）', en: 'System Version (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '打开 ADB 调试', en: 'Enable ADB Debugging' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '通用 / 开发者选项', en: 'General / Developer Options' },
          { zh: 'ADB 调试 → 开启', en: 'ADB Debugging → On' },
        ],
      },
      {
        title: { zh: '允许未知来源安装', en: 'Allow Unknown Apps' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '安全', en: 'Security' },
          { zh: '安装未知来源应用 → 允许', en: 'Install Unknown Apps → Allow' },
        ],
      },
    ],
  },
  {
    id: 'xgimi',
    brandSlug: 'xgimi',
    label: { zh: '极米投影仪', en: 'XGIMI Projector' },
    shortLabel: { zh: '极米', en: 'XGIMI' },
    systemBadge: { zh: 'GMUI / INUI / Android TV', en: 'GMUI / Android TV' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '开启开发者选项', en: 'Enable Developer Options' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统设置 → 关于', en: 'System → About' },
          { zh: '软件版本号（连按确认键 7 次）', en: 'Build Version (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '开启 ADB / 网络调试', en: 'Enable ADB / Network Debugging' },
        path: [
          { zh: '系统设置', en: 'System Settings' },
          { zh: '开发者选项', en: 'Developer Options' },
          { zh: 'ADB 调试 / 网络调试 → 开启', en: 'ADB Debugging → On' },
        ],
      },
      {
        title: { zh: '开启未知来源应用权限', en: 'Allow Unknown Sources' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '应用与安全', en: 'Apps & Security' },
          { zh: '允许安装未知来源应用', en: 'Allow Unknown Sources' },
        ],
      },
    ],
  },
  {
    id: 'cn-android',
    brandSlug: 'generic',
    label: { zh: '康佳 / 长虹 / 飞利浦 / 松下 / 夏普', en: 'Konka / Changhong / Philips / Panasonic / Sharp' },
    shortLabel: { zh: '康佳/长虹/飞利浦等', en: 'Philips/Sharp/More' },
    systemBadge: { zh: '安卓电视系统', en: 'Android-based TV' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '连续点击版本号开启开发者模式', en: 'Unlock Developer Options' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '系统 / 本机信息 → 关于', en: 'System / About' },
          { zh: '版本号 / 内部版本号（连按 7 次）', en: 'Build Number (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '开启 ADB / USB / 网络调试', en: 'Enable ADB / USB Debugging' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '开发者选项 / 通用', en: 'Developer Options' },
          { zh: 'ADB 调试 / 网络调试 → 开启', en: 'ADB / Network Debugging → On' },
        ],
      },
      {
        title: { zh: '允许未知来源安装', en: 'Allow Unknown Sources' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '安全与隐私', en: 'Security & Privacy' },
          { zh: '允许安装未知来源应用', en: 'Install Unknown Apps → Allow' },
        ],
      },
    ],
    pitfall: {
      zh: '部分海外非安卓系统（如松下 My Home Screen、飞利浦 Saphi）不支持 APK，请直接使用免装「推影片」或「网页码」。',
      en: 'Non-Android firmware (e.g. Panasonic My Home Screen, Philips Saphi) does not support APKs — use Zero-Install DLNA or Web Cast instead.',
    },
  },
  {
    id: 'generic-box',
    brandSlug: 'generic',
    label: { zh: '通用 Android TV / 机顶盒', en: 'Generic Android TV / TV Box' },
    shortLabel: { zh: '通用安卓 / 盒子', en: 'Generic / Box' },
    systemBadge: { zh: 'Android 5.0+ (API 21+)', en: 'Android 5.0+ (API 21+)' },
    recommendedMode: '5555',
    steps: [
      {
        title: { zh: '解锁开发者选项', en: 'Enable Developer Options' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '关于本机 / 设备信息', en: 'About Device' },
          { zh: '版本号（连续按确认键 7 次）', en: 'Build Number (Press OK 7×)' },
        ],
      },
      {
        title: { zh: '开启网络 ADB 调试', en: 'Enable Network ADB Debugging' },
        path: [
          { zh: '开发者选项', en: 'Developer Options' },
          { zh: '开启「ADB 调试 / 网络调试」（Android 11+ 请开「无线调试」）', en: 'Enable ADB / Network Debugging (or Wireless Debugging on Android 11+)' },
        ],
      },
      {
        title: { zh: '放行未知来源安装权限', en: 'Allow Unknown Sources' },
        path: [
          { zh: '设置', en: 'Settings' },
          { zh: '安全 / 应用权限', en: 'Security / Apps' },
          { zh: '允许安装未知来源应用', en: 'Allow Unknown Sources' },
        ],
      },
    ],
    pitfall: {
      zh: '广电/电信/移动/联通运营商机顶盒常锁死 ADB 或静默安装权限。若无法开启，可将便携包内 resources\\heyosync-tv.apk 拷至 U 盘本地安装，或直接使用免装「推影片 / 网页码」。',
      en: 'Carrier IPTV boxes often lock down ADB or silent installs. Sideload resources\\heyosync-tv.apk via USB drive or use Zero-Install "Push Movie / Web Cast".',
    },
  },
];

export function getGuideById(id: AdbGuideId): AdbBrandGuide {
  return ADB_BRAND_GUIDES.find((g) => g.id === id) ?? ADB_BRAND_GUIDES[ADB_BRAND_GUIDES.length - 1];
}

/** 根据已识别的电视品牌与端口状态自动预选最贴切的 ADB 开启教程 */
export function resolveInitialGuideId(device: TvDevice | null): AdbGuideId {
  if (!device) return 'generic-box';
  if (device.adbTlsPair && !device.adbLegacyPort) return 'android-11-tls';
  switch (device.brand) {
    case 'xiaomi':
      return 'xiaomi';
    case 'hisense':
    case 'toshiba':
      return 'hisense';
    case 'tcl':
      return 'tcl';
    case 'skyworth':
      return 'skyworth';
    case 'huawei':
    case 'honor':
      return 'huawei';
    case 'sony':
      return 'sony';
    case 'google-tv':
      return 'android-11-tls';
    case 'dangbei':
      return 'dangbei';
    case 'xgimi':
      return 'xgimi';
    case 'konka':
    case 'changhong':
    case 'philips':
    case 'panasonic':
    case 'sharp':
      return 'cn-android';
    default:
      return 'generic-box';
  }
}

/** 按 heyosync-adb 真实错误输出与当前模式细粒度归类，杜绝错配与误导性自救建议 */
export function classifyAdbError(
  errMsg: string,
  mode: '5555' | 'tls' = '5555',
): AdbErrorCategory {
  const s = errMsg.toLowerCase();

  // 1. 明确的包管理 / 系统兼容类错误（优先于通用连接/安装字样）
  if (s.includes('older_sdk') || s.includes('低于') || s.includes('api 21')) {
    return 'older-sdk';
  }
  if (s.includes('insufficient_storage') || s.includes('存储空间不足')) {
    return 'storage-full';
  }
  if (s.includes('no_matching_abis') || s.includes('cpu 架构')) {
    return 'abi-mismatch';
  }
  if (s.includes('update_incompatible') || s.includes('不同签名的旧版')) {
    return 'sig-conflict';
  }

  // 2. 传统授权弹窗未点「一律允许」或通道拒绝
  if (s.includes('一律允许') || s.includes('unauthorized') || s.includes('拒绝打开通道')) {
    return 'unauthorized';
  }

  // 3. Android 11+ 无线配对 / A_STLS 动态连接端口异常
  const isNetworkConnectFailure =
    s.includes('10061') ||
    s.includes('10060') ||
    s.includes('10065') ||
    s.includes('refused') ||
    s.includes('积极拒绝') ||
    s.includes('没有正确答复') ||
    s.includes('did not properly respond') ||
    s.includes('无法连接的主机') ||
    s.includes('unreachable') ||
    (s.includes('连接') && s.includes('超时')) ||
    s.includes('timed out');

  if (
    s.includes('无线配对') ||
    s.includes('无线调试') ||
    s.includes('a_stls') ||
    s.includes('spake2') ||
    s.includes('配对码') ||
    s.includes('配对端口') ||
    s.includes('pair') ||
    (mode === 'tls' && isNetworkConnectFailure)
  ) {
    return 'pairing';
  }

  // 4. 系统未知来源 / 纯净模式 / USER_RESTRICTED 安全策略拦截
  if (
    s.includes('user_restricted') ||
    s.includes('security') ||
    s.includes('限制静默安装') ||
    s.includes('未知来源') ||
    s.includes('verification') ||
    s.includes('install_failed')
  ) {
    return 'install-blocked';
  }

  // 5. 传统 5555 端口未开启 / 连接超时 / 网络不可达（排除已建连后的命令响应慢超时）
  if (
    !s.includes('等待电视 adb 响应超时') &&
    (isNetworkConnectFailure || s.includes('网络调试'))
  ) {
    return 'not-enabled';
  }

  return 'other';
}

/** 英文界面下将后端实时 ADB 部署进度映射为地道英文文案（保留 IP:端口等动态参数） */
export function localizeAdbProgress(p: DeployProgress, isEn: boolean): string {
  if (!isEn) return p.message;
  const addrMatch = p.message.match(/(\d{1,3}(?:\.\d{1,3}){3}:\d{1,5})/);
  const addr = addrMatch ? addrMatch[1] : '';
  switch (p.stage) {
    case 'init':
      return 'Loading local ADB RSA & TLS credentials…';
    case 'pair':
      return addr
        ? `Pairing with ${addr} via TLS 1.3 + SPAKE2…`
        : 'Pairing via TLS 1.3 + SPAKE2…';
    case 'connect':
      return addr
        ? `Connecting to ${addr} (approve on TV if prompted)…`
        : 'Connecting to TV ADB service…';
    case 'check':
      return 'Checking TV Android version & installed package…';
    case 'push': {
      const pctMatch = p.message.match(/\(([^)]+)\)/);
      return pctMatch
        ? `Pushing HeyoSync TV APK (${pctMatch[1]})…`
        : 'Pushing HeyoSync TV APK…';
    }
    case 'verify':
      return 'Verifying remote APK SHA-256 checksum…';
    case 'install':
      return 'Installing HeyoSync TV (click Allow on TV if prompted)…';
    case 'launch':
      return 'Launching HeyoSync TV receiver…';
    case 'done':
      return p.message.includes('无需重推')
        ? 'Latest HeyoSync TV already installed — woken up'
        : 'SHA-256 verified · HeyoSync TV installed & launched';
    default:
      return p.message;
  }
}

/** 英文界面下将部署成功提示与常见中文异常转译为清晰英文描述 */
export function localizeAdbResultMessage(msg: string, isEn: boolean): string {
  if (!isEn) return msg;
  if (msg.includes('已是最新')) {
    return 'HeyoSync TV is already up to date and has been launched';
  }
  if (msg.includes('SHA-256')) {
    return 'SHA-256 verified · HeyoSync TV installed and launched';
  }
  return 'HeyoSync TV deployed and launched';
}

export function localizeAdbError(
  rawMsg: string,
  category: AdbErrorCategory,
  isEn: boolean,
): string {
  if (!isEn) return rawMsg;
  const addrMatch = rawMsg.match(/(\d{1,3}(?:\.\d{1,3}){3}(?::\d{1,5})?)/);
  const target = addrMatch ? ` (${addrMatch[1]})` : '';
  switch (category) {
    case 'not-enabled':
      return `Could not reach TV ADB port${target}. Ensure Network/ADB Debugging is enabled on the TV and both devices share the same LAN.`;
    case 'unauthorized':
      return 'Waiting for TV authorization: please select "Always allow from this computer" on the TV popup and retry.';
    case 'pairing':
      return `Android 11+ wireless pairing or TLS connection failed${target}. Keep the 6-digit pairing dialog open on TV and check both ports.`;
    case 'install-blocked':
      return 'Remote APK install was blocked by TV security settings. Allow "Install Unknown Apps" (or approve on TV screen) and retry.';
    case 'older-sdk':
      return 'This TV runs an Android version older than Android 5.0 (API 21). Please use Zero-Install Movie Push or Web Cast.';
    case 'storage-full':
      return 'Insufficient internal storage on the TV. Free up space on your TV and retry.';
    case 'abi-mismatch':
      return 'TV CPU architecture is incompatible with the ARM receiver APK. Use Zero-Install Web Cast or Movie Push instead.';
    case 'sig-conflict':
      return 'An older HeyoSync TV build with a different signature is installed. Uninstall the old app on TV first, then push again.';
    default:
      return `ADB deployment failed${target}: ${rawMsg}`;
  }
}
