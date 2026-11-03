// Inline SVG line icons (stroke-based, Fluent-ish).
// icon(name,size,cls) -> DOM element; iconHtml(...) -> svg string (for innerHTML).
const P = {
  disks: 'M4 6c0-1.66 3.58-3 8-3s8 1.34 8 3-3.58 3-8 3-8-1.34-8-3Z M4 6v12c0 1.66 3.58 3 8 3s8-1.34 8-3V6 M4 12c0 1.66 3.58 3 8 3s8-1.34 8-3',
  migrate: 'M13 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4 M9 17l-5-5 5-5 M4 12h12',
  move: 'M8 7 4 12l4 5 M16 7l4 5-4 5 M4 12h16',
  resume: 'M14 4a8 8 0 1 0 4 6.9 M18 3v5h-5 M10 9v6l5-3',
  logs: 'M7 3h7l4 4v14H7Z M14 3v4h4 M10 12h6 M10 16h6',
  refresh: 'M20 11A8 8 0 1 0 18.9 15 M20 5v6h-6',
  sun: 'M12 17a5 5 0 1 0 0-10 5 5 0 0 0 0 10Z M12 2v2 M12 20v2 M2 12h2 M20 12h2 M4.9 4.9l1.4 1.4 M17.7 17.7l1.4 1.4 M4.9 19.1l1.4-1.4 M17.7 6.3l1.4-1.4',
  moon: 'M21 12.8A9 9 0 1 1 11.2 3 7 7 0 0 0 21 12.8Z',
  chevL: 'M15 6l-6 6 6 6', chevR: 'M9 6l6 6-6 6', chevD: 'M6 9l6 6 6-6',
  check: 'M4 12.5l5 5L20 6.5',
  warn: 'M12 3 2.5 20h19L12 3Z M12 10v4 M12 17.2v.3',
  error: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z M12 8v5 M12 16.2v.3',
  info: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z M12 11v5 M12 7.8v.3',
  lock: 'M7 11V8a5 5 0 0 1 10 0v3 M6 11h12v9H6Z M12 14.5v2.5',
  shield: 'M12 3 5 5.5V11c0 4.6 3 8.4 7 10 4-1.6 7-5.4 7-10V5.5L12 3Z M9.5 12l2 2 3.5-4',
  copy: 'M8 8V4h12v12h-4 M4 8h12v12H4Z',
  backup: 'M12 3v10 M8 9l4 4 4-4 M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2',
  restore: 'M12 15V5 M8 9l4-4 4 4 M4 19h16',
  arrowR: 'M4 12h15 M13 6l6 6-6 6', arrowL: 'M20 12H5 M11 6l-6 6 6 6',
  folder: 'M3 7h6l2 2h10v10H3Z',
  guide: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z M9.6 9.5A2.5 2.5 0 1 1 13 12c-.8.6-1 1-1 2.2 M12 17v.3',
  plus: 'M4 9a5 5 0 0 1 5-5h6a5 5 0 0 1 5 5v6a5 5 0 0 1-5 5H9a5 5 0 0 1-5-5Z M12 8v8 M8 12h8',
  trash: 'M4 7h16 M9 7V4h6v3 M6 7l1 13h10l1-13 M10 11v5 M14 11v5',
  resize: 'M4 12h16 M4 12l3-3 M4 12l3 3 M20 12l-3-3 M20 12l-3 3',
  tag: 'M3 3h8l10 10-8 8L3 11Z M8 8.5v.3',
  swap: 'M7 4 3 8l4 4 M3 8h14 M17 12l4 4-4 4 M21 16H7',
  merge: 'M4 6h5l3 4-3 4H4 M20 6h-5l-3 4 3 4h5 M12 8V6 M12 18v-2 M12 14v-4',
  split: 'M12 3v7 M12 10 6.5 17.5 M12 10l5.5 7.5 M6 13v5h5 M18 13v5h-5',
  wipe: 'M5 15 15 5l4 4-8.5 8.5a2.8 2.8 0 0 1-4 0L5 15Z M13 7l4 4',
  boot: 'M12 3v8 M8 6a8 8 0 1 0 8 0',
  nvme: 'M6 7h12v10H6Z M9 17v3 M15 17v3 M10 7V4 M14 7V4',
  spinner: 'M12 3a9 9 0 1 0 9 9',
  power: 'M12 3v8 M8 6.3a8 8 0 1 0 8 0',
  cancel: 'M6 6l12 12 M18 6 6 18',
  play: 'M8 5v14l11-7Z',
  sched: 'M5 5h14v14H5Z M5 9h14 M8 3v4 M16 3v4 M9 14l2 2 4-4',
};
export function iconHtml(name, size = 18, cls = '') {
  return `<svg class="ic ${cls}" width="${size}" height="${size}" viewBox="0 0 24 24" fill="none"
    stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d="${P[name] || P.info}"/></svg>`;
}
export function icon(name, size = 18, cls = '') {
  const tpl = document.createElement('template');
  tpl.innerHTML = iconHtml(name, size, cls).trim();
  return tpl.content.firstChild;
}
export function logo(size = 26) {
  const tpl = document.createElement('template');
  tpl.innerHTML = `<svg width="${size}" height="${size}" viewBox="0 0 24 24" aria-hidden="true">
    <rect x="1.5" y="1.5" width="21" height="21" rx="5.5" fill="var(--accent)"/>
    <path d="M6 8.2c0-1.5 2.7-2.7 6-2.7s6 1.2 6 2.7-2.7 2.7-6 2.7-6-1.2-6-2.7Zm0 0v7.6c0 1.5 2.7 2.7 6 2.7s6-1.2 6-2.7V8.2" fill="none" stroke="#fff" stroke-width="1.6" stroke-linecap="round"/>
    <path d="M6 12c0 1.5 2.7 2.7 6 2.7s6-1.2 6-2.7" fill="none" stroke="#fff" stroke-width="1.6" stroke-linecap="round"/>
  </svg>`;
  return tpl.content.firstChild;
}
