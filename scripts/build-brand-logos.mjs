/**
 * 从本地已拉取的官方标准 SVG 源文件提取精简离线单色矢量库，生成
 * apps/desktop/src/assets/tv-brands/index.ts（严格控制总体积 < 15 KB）
 *
 * 使用正规 W3C SVG Path 词法级压缩，严防圆弧标志位或相邻数字粘连损坏路径。
 */
import fs from 'node:fs';
import path from 'node:path';

const SRC_DIR = process.argv[2];
const OUT_FILE = path.resolve('apps/desktop/src/assets/tv-brands/index.ts');

if (!SRC_DIR || !fs.existsSync(SRC_DIR)) {
  console.error('请传入官方 SVG 源目录路径');
  process.exit(1);
}

/** 格式化数字并保留指定小数位，去前导 0 与尾 .0 */
function fmtNum(val, precision) {
  if (!Number.isFinite(val)) return '0';
  if (precision <= 0) {
    const n = Math.round(val);
    return String(n === 0 ? 0 : n);
  }
  const factor = 10 ** precision;
  const n = Math.round(val * factor) / factor;
  if (n === 0) return '0';
  return n.toFixed(precision).replace(/\.0+$/, '').replace(/^(-?)0\./, '$1.');
}

/**
 * 正规 W3C SVG Path 词法级压缩器
 * - 严格按命令解析，特别保护 A/a 圆弧命令第 4、5 位单字符 0/1 标志位
 * - 输出时仅在语法绝对不会粘连的情况下省略空格，杜绝 `4` + `.2` => `4.2` 或 `-.8` + `0` => `-.80`
 */
function compressPathD(rawD, precision) {
  const tokens = [];
  const len = rawD.length;
  let i = 0;
  let cmd = '';
  let argIdx = 0;

  const skipSep = () => {
    while (i < len && (rawD[i] === ' ' || rawD[i] === '\t' || rawD[i] === '\n' || rawD[i] === '\r' || rawD[i] === ',')) {
      i++;
    }
  };

  while (i < len) {
    skipSep();
    if (i >= len) break;
    const ch = rawD[i];
    if (/[MLHVCSQTAZmlhvcsqtaz]/.test(ch)) {
      cmd = ch;
      argIdx = 0;
      tokens.push({ type: 'cmd', val: ch });
      i++;
      continue;
    }

    // 圆弧命令 A/a 的 7 参数循环中，第 3、4（0-based）位是单字符标志位 0 或 1（可能无空格紧连后续数字）
    if ((cmd === 'a' || cmd === 'A') && (argIdx % 7 === 3 || argIdx % 7 === 4)) {
      if (ch === '0' || ch === '1') {
        tokens.push({ type: 'flag', val: ch });
        i++;
        argIdx++;
        continue;
      }
    }

    // 读取标准 SVG 浮点数 Token（支持正负号、无前导零小数、科学计数法）
    const numRe = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?/;
    const m = numRe.exec(rawD.slice(i));
    if (!m) {
      i++;
      continue;
    }
    const rawNum = m[0];
    i += rawNum.length;
    argIdx++;
    tokens.push({ type: 'num', val: fmtNum(parseFloat(rawNum), precision) });
  }

  // 安全序列化：只有在绝对无歧义时才省略空格
  let out = '';
  let prev = null;
  for (const tk of tokens) {
    if (tk.type === 'cmd') {
      out += tk.val;
      prev = tk;
      continue;
    }
    if (!prev || prev.type === 'cmd') {
      out += tk.val;
      prev = tk;
      continue;
    }
    if (tk.type === 'flag') {
      // W3C SVG Path 规范：A/a 命令的第 4、5 个参数是单字符 0/1 标志位，两个 flag 之间及 flag 后均无需空格
      if (prev.type === 'flag') {
        out += tk.val;
      } else {
        out += ' ' + tk.val;
      }
      prev = tk;
      continue;
    }
    // tk.type === 'num'
    if (prev.type === 'flag') {
      out += tk.val;
    } else if (tk.val.startsWith('-')) {
      // 负号本身即是绝对安全的分隔符
      out += tk.val;
    } else if (tk.val.startsWith('.') && prev.type === 'num' && prev.val.includes('.')) {
      // 前一个数已含小数点，当前数以 '.' 开头（例如 `1.2` 后接 `.3` => `1.2.3` 完全符合 W3C 规范且无歧义）
      out += tk.val;
    } else {
      out += ' ' + tk.val;
    }
    prev = tk;
  }
  return out;
}

/** 提取 <svg> 内全部 <path d="..."> 与 viewBox */
function extractPaths(rawSvg, overrideViewBox, precisionOverride) {
  const vbMatch = rawSvg.match(/viewBox=["']([^"']+)["']/i);
  const viewBox = overrideViewBox || (vbMatch ? vbMatch[1].trim() : '0 0 24 24');
  const vbWidth = parseFloat(viewBox.split(/\s+/)[2] || '24');
  const precision = precisionOverride ?? (vbWidth >= 100 ? 0 : 1);
  const paths = [];
  const re = /<path\b[^>]*\bd=["']([^"']+)["'][^>]*>/gi;
  let m;
  while ((m = re.exec(rawSvg)) !== null) {
    const d = compressPathD(m[1], precision);
    if (d) paths.push(d);
  }
  return { viewBox, paths };
}

// 精准裁剪官方 24x24 Simple Icons 的留白，使横版字标与方形标视觉重量一致
const CUSTOM_VIEWBOX = {
  sony: '0 9.4 24 5.2',
  lg: '0 6.2 24 11.6',
  samsung: '0 7.6 24 8.8',
  toshiba: '0 9.6 24 4.8',
  panasonic: '0 9.8 24 4.4',
  honor: '0 9.4 24 5.2',
  googletv: '0 4.5 24 15',
  appletv: '0 5.5 24 13',
};

const SIMPLE_FILES = [
  'xiaomi',
  'sony',
  'lg',
  'samsung',
  'huawei',
  'honor',
  'panasonic',
  'toshiba',
  'googletv',
  'appletv',
];

const entries = {};

for (const slug of SIMPLE_FILES) {
  const p = path.join(SRC_DIR, `${slug}.svg`);
  if (!fs.existsSync(p)) continue;
  const raw = fs.readFileSync(p, 'utf8');
  if (!raw.includes('<svg')) continue;
  const { viewBox, paths } = extractPaths(raw, CUSTOM_VIEWBOX[slug], 1);
  if (!paths.length) continue;
  entries[slug] = [viewBox, paths.length === 1 ? paths[0] : paths];
}

// 海信：来自 Wikimedia File:Hisense.svg（1476x234 大画布整数化坐标，保留独立子路径）
const hisensePath = path.join(SRC_DIR, 'hisense.svg');
if (fs.existsSync(hisensePath)) {
  const raw = fs.readFileSync(hisensePath, 'utf8');
  const { paths } = extractPaths(raw, '0 0 1476 234', 0);
  if (paths.length) {
    entries.hisense = ['0 0 1476 234', paths];
  }
}

// 飞利浦：来自 Wikimedia File:Philips_logo_new.svg，跳过 <clipPath> 矩形仅保留字标 path2859 与 PDF Y轴矩阵
const philipsPath = path.join(SRC_DIR, 'philips.svg');
if (fs.existsSync(philipsPath)) {
  const raw = fs.readFileSync(philipsPath, 'utf8');
  const m = raw.match(/id="path2859"[^>]*\bd="([^"]+)"/i);
  if (m) {
    const d = compressPathD(m[1], 0);
    entries.philips = [
      '0 0 500 92',
      `<path fill="currentColor" transform="matrix(1.25 0 0 -1.25 -281.6 465.8)" d="${d}"/>`,
    ];
  }
}

// 夏普：来自 Wikimedia File:Logo_of_the_Sharp_Corporation.svg，调整 viewBox 省去外层缩放 <g>，保留 5 字母局部旋转
const sharpPath = path.join(SRC_DIR, 'sharp.svg');
if (fs.existsSync(sharpPath)) {
  const raw = fs.readFileSync(sharpPath, 'utf8');
  const gRe = /transform="matrix\(0,1\.5459704,1\.5459704,0,([^,]+),([^)]+)\)"[\s\S]*?<path[^>]*\bd="([^"]+)"/gi;
  const parts = [];
  let gm;
  while ((gm = gRe.exec(raw)) !== null) {
    const tx = fmtNum(parseFloat(gm[1]), 1);
    const ty = fmtNum(parseFloat(gm[2]), 1);
    const d = compressPathD(gm[3], 0);
    parts.push(`<path transform="matrix(0 1.55 1.55 0 ${tx} ${ty})" d="${d}"/>`);
  }
  if (parts.length === 5) {
    entries.sharp = ['313.8 632.8 298 42.5', `<g fill="currentColor">${parts.join('')}</g>`];
  }
}

// TCL：来自 Wikimedia File:Logo_of_the_TCL_Corporation.svg（合并为单条 fill-rule="evenodd" 镂空路径，零 <mask> 动态 ID、100% 静态缓存）
entries.tcl = [
  '0 0 68.9 41.1',
  '<path fill="currentColor" fill-rule="evenodd" d="M68.9 41.1H0V10.2C0 4.6 4.6 0 10.2 0h58.7ZM10.2 17.6h5.4v9.8h4.9V17.6h5.4v-3.9H10.2ZM35.5 24.5c-1.1 0-2-.3-2.7-1-.7-.7-1.2-1.7-1.2-3v-.2c0-1.4.5-2.4 1.2-3 .7-.7 1.6-1 2.7-1 2.7 0 3.2 1.6 3.4 2.6h4.3c-.1-2.1-1.1-3.5-2.5-4.5-1.4-1-3-1.5-5.2-1.5-2.6 0-4.5.6-6.1 1.9-1.5 1.3-2.3 3.4-2.3 5.5v.1c0 2.3.7 4 2.3 5.5 1.5 1.4 3.7 2 6.1 2 2.1 0 4-.5 5.3-1.5 1.4-1.1 2.4-2.6 2.5-4.5H38.9C38.8 22.7 38.3 24.5 35.5 24.5ZM50.5 23.6v-9.9h-4.7V27.3H58.2V23.6Z"/>',
];

// 通用智能电视兜底矢量图标
entries.generic = [
  '0 0 24 20',
  '<rect x="1.5" y="1.5" width="21" height="13.5" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.8"/><path d="M7.5 18.5h9M12 15v3.5" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>',
];

const lines = Object.entries(entries).map(([k, [vb, body]]) => {
  const esc = (s) => s.replace(/\\/g, '\\\\').replace(/'/g, "\\'");
  if (Array.isArray(body)) {
    return `${k}:['${esc(vb)}',[${body.map((d) => `'${esc(d)}'`).join(',')}]]`;
  }
  return `${k}:['${esc(vb)}','${esc(body)}']`;
});

const ts = `/* 离线电视品牌矢量库(Simple Icons CC0/Wikimedia) */
export type BrandSlug='xiaomi'|'sony'|'hisense'|'lg'|'tcl'|'samsung'|'skyworth'|'huawei'|'honor'|'philips'|'panasonic'|'toshiba'|'sharp'|'konka'|'changhong'|'xgimi'|'dangbei'|'google-tv'|'apple-tv'|'generic';
type E=readonly[string,string|readonly string[]];
const D:Record<string,E>={
${lines.join(',\n')}
};
const C=new Map<string,string>();
export function getBrandSvg(s?:string|null):string{
const k=s==='google-tv'?'googletv':s==='apple-tv'?'appletv':(s||'generic');
const t=D[k]?k:'generic';const h=C.get(t);if(h)return h;
const[v,b]=D[t];
const i=typeof b==='string'?(b[0]==='<'?b:\`<path fill="currentColor" d="\${b}"/>\`):b.map(d=>\`<path fill="currentColor" d="\${d}"/>\`).join('');
const o=\`<svg viewBox="\${v}" aria-hidden="true">\${i}</svg>\`;C.set(t,o);return o;
}
`;

fs.mkdirSync(path.dirname(OUT_FILE), { recursive: true });
fs.writeFileSync(OUT_FILE, ts, 'utf8');
const bytes = Buffer.byteLength(ts, 'utf8');
console.log(`Generated ${OUT_FILE}: ${Object.keys(entries).length} brands, ${(bytes / 1024).toFixed(2)} KB (${bytes} B)`);
if (bytes >= 15 * 1024) {
  console.error(`ERROR: brand icon bundle ${(bytes / 1024).toFixed(2)} KB exceeded 15 KB hard budget!`);
  process.exit(1);
}
