// Formatting helpers. Sizes come from the CLIs as integer bytes.

import { T } from './strings.js';
export function fmtBytes(b) {
  if (b == null) return '—';
  b = Number(b);
  const u = [[1e12, 'TB'], [1e9, 'GB'], [1e6, 'MB'], [1e3, 'KB']];
  for (const [m, s] of u) {
    if (b >= m) {
      const v = b / m;
      return `${v >= 100 ? Math.round(v) : v >= 10 ? v.toFixed(1) : v.toFixed(2)} ${s}`;
    }
  }
  return `${b} B`;
}
export function fmtMiB(b) {
  if (b == null) return '—';
  const v = Number(b) / 1048576;
  return v >= 1024 ? `${(v / 1024).toFixed(1)} GiB` : `${v.toFixed(0)} MiB`;
}
export function fmtRate(bps) {
  if (!bps || bps <= 0) return '—';
  return `${fmtBytes(bps)}/s`;
}
export function fmtDuration(sec) {
  if (sec == null || !isFinite(sec)) return '—';
  sec = Math.max(0, Math.round(sec));
  const h = Math.floor(sec / 3600), m = Math.floor((sec % 3600) / 60), s = sec % 60;
  if (h) return T(`${h} 時間 ${m} 分`, `${h} h ${m} min`);
  if (m) return T(`${m} 分 ${s} 秒`, `${m} min ${s} s`);
  return T(`${s} 秒`, `${s} s`);
}
export function eta(rate, left) {
  if (!rate || rate <= 0) return null;
  return fmtDuration(left / rate);
}
export function fmtOffset(b) {
  return fmtMiB(b);
}
export function shortGuid(g) {
  return g ? String(g).slice(0, 8) : '';
}
export function pct(done, total) {
  if (!total) return 0;
  return Math.min(100, Math.max(0, (done / total) * 100));
}
// decimal GB / MB label exactly like confirm.rs label_size (identity "size" line)
export function labelSize(b) {
  b = Number(b);
  if (b >= 1e9) return { n: Math.floor(b / 1e9), unit: 'GB' };
  return { n: Math.floor(b / 1e6), unit: 'MB' };
}
// confirm.rs Token::for_disk, mirrored for the GUI's own confirmation dialog
export function confirmToken(disk) {
  const alnum = [...String(disk.serial ?? '')]
    .filter((c) => /[0-9A-Za-z]/.test(c))
    .map((c) => c.toUpperCase());
  if (alnum.length >= 4) {
    return { kind: 'serial', text: alnum.slice(-4).join('') };
  }
  const { n, unit } = labelSize(disk.size);
  return { kind: 'size', n, unit, text: String(n) };
}
export function tokenMatches(token, input) {
  if (token.kind === 'serial') {
    const s = [...input].filter((c) => /[0-9A-Za-z]/.test(c)).map((c) => c.toUpperCase()).join('');
    return s === token.text;
  }
  const s = input.replace(/\s+/g, '').toUpperCase().replace(new RegExp(`${token.unit}$`), '');
  return /^\d+$/.test(s) && Number(s) === token.n;
}
