// Small DOM helpers and shared widgets (no framework).
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes, fmtMiB, pct, confirmToken, tokenMatches } from './fmt.js';
import * as guide from './guide.js';

export function h(tag, attrs, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs ?? {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'html') el.innerHTML = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'value') el.value = v;
    else if (k === 'checked' || k === 'disabled' || k === 'selected') el[k] = !!v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of kids.flat(9)) {
    if (c == null || c === false) continue;
    el.append(c.nodeType ? c : document.createTextNode(c));
  }
  return el;
}

export function chip(text, cls = '') {
  return h('span', { class: `chip ${cls}` }, text);
}

export function btn(label, { ic, kind = '', onclick, disabled, title, cls = '', test } = {}) {
  const b = h('button', {
    class: `btn ${kind} ${cls}`, onclick, disabled, title,
    'data-test': test,
  }, ic ? icon(ic, 16) : null, h('span', {}, label));
  if (disabled && title) b.classList.add('is-disabled');
  return b;
}

export function callout(kind, ic, title, body) {
  return h('div', { class: `callout ${kind}` },
    icon(ic, 16),
    h('div', {}, h('div', { class: 'co-t' }, title), body ? h('div', { class: 'co-b' }, body) : null));
}

// Proportional partition bar. segments: [{kind,start,length,part?,label,sub}]
export function diskBar(disk, { selected, selFree, onPick, after = false } = {}) {
  const segs = segmentsOf(disk);
  const bar = h('div', { class: 'pbar', role: 'list' });
  for (const s of segs) {
    const w = Math.max(3, (s.length / (disk.usable_end - disk.usable_start)) * 100);
    const sel = s.part ? selected === s.part.number : s.kind === 'free' && selFree === s.start;
    const seg = h('div', {
      class: `seg k-${s.kind}${sel ? ' sel' : ''}${s.moved ? ' moved' : ''}${w < 5 ? ' tiny' : ''}`,
      style: `flex-grow:${Math.round(w * 1000)}`,
      role: 'listitem', tabindex: s.part ? '0' : '-1',
      'data-test': s.part ? `seg-part-${s.part.number}` : 'seg-free',
    },
      h('div', { class: 'seg-t' }, s.label),
      h('div', { class: 'seg-s' }, s.sub));
    if (onPick) {
      seg.addEventListener('click', () => onPick(s.part ?? 'free', seg, s));
      seg.addEventListener('mouseenter', () => guide.show(s.part ? guide.forPartition(disk, s.part) : guide.forPartition(disk, 'free')));
      seg.addEventListener('mouseleave', () => guide.show());
      seg.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') onPick(s.part ?? 'free', seg, s); });
    }
    bar.append(seg);
  }
  return bar;
}

// Split a disk's usable range into partition + free segments. Alignment slack
// (< 1 MiB anywhere, < 16 MiB between partitions) is hidden like AOMEI does —
// it is never usable space.
const MiB = 1 << 20;
export function segmentsOf(disk, override) {
  const parts = override ?? disk.partitions ?? [];
  const segs = [];
  let cur = disk.usable_start ?? 0;
  for (const p of [...parts].sort((a, b) => a.start - b.start)) {
    const gap = p.start - cur;
    const inner = cur > (disk.usable_start ?? 0);
    if (gap > 0 && gap >= (inner ? 16 * MiB : MiB)) {
      segs.push({ kind: 'free', start: cur, length: gap, label: T('空き', 'Free'), sub: fmtBytes(gap) });
    }
    const v = p.volume;
    const letter = v?.letters?.[0] ?? '';
    segs.push({
      kind: p.kind, start: p.start, length: p.length, part: p, moved: p.moved,
      label: letter || p.name || S.kind[p.kind] || '#',
      sub: fmtBytes(p.length),
    });
    cur = Math.max(cur, p.start + p.length);
  }
  const tail = (disk.usable_end ?? 0) - cur;
  if (tail >= MiB) segs.push({ kind: 'free', start: cur, length: tail, label: T('空き', 'Free'), sub: fmtBytes(tail) });
  return segs;
}

// The free segments as (start, length) extents — the same gaps create/copy can use.
export function freeExtents(disk) {
  return segmentsOf(disk).filter((s) => s.kind === 'free').map((s) => ({ start: s.start, length: s.length }));
}

export function partTable(disk, { selected, onPick, movable } = {}) {
  const t = h('table', { class: 'ptable' },
    h('thead', {}, h('tr', {},
      h('th', { class: 'c-no' }, S.home.colNo), h('th', {}, S.home.colDrive), h('th', {}, S.home.colLabel),
      h('th', {}, S.home.colKind), h('th', {}, S.home.colFs), h('th', { class: 'c-num' }, S.home.colSize),
      h('th', { class: 'c-use' }, S.home.colUse), h('th', { class: 'c-bl', title: 'BitLocker' }, ''))));
  const tb = h('tbody');
  for (const p of disk.partitions ?? []) {
    const v = p.volume;
    const okMove = movable ? movable(p) : true;
    const row = h('tr', {
      class: `${selected === p.number ? 'sel' : ''}${okMove === false ? ' dim' : ''}`,
      tabindex: '0',
      'data-test': `part-${p.number}`,
      onclick: () => onPick?.(p, row),
      onmouseenter: () => guide.show(guide.forPartition(disk, p)),
      onmouseleave: () => guide.show(),
      onkeydown: (e) => { if (e.key === 'Enter' || e.key === ' ') onPick?.(p, row); },
    },
      h('td', { class: 'c-no' }, String(p.number)),
      h('td', { class: 'c-drive' }, v?.letters?.join(' ') || '—'),
      h('td', { class: 'c-label' }, v?.label || p.name || '—'),
      h('td', {}, h('span', { class: `kind-tag k-${p.kind}` }, S.kind[p.kind] ?? p.type_name)),
      h('td', {}, v?.fs ?? '—'),
      h('td', { class: 'c-num' }, fmtBytes(p.length)),
      h('td', { class: 'c-use' }, v?.capacity ? usageMeter(v) : '—'),
      h('td', { class: 'c-bl' }, p.bitlocker ? icon('lock', 14, 'bl') : ''));
    tb.append(row);
  }
  if (!(disk.partitions ?? []).length) {
    tb.append(h('tr', {}, h('td', { colspan: '8', class: 'empty-row' },
      disk.style === 'gpt' ? T('パーティションはありません (空のディスク)', 'No partitions (empty disk)') : T(`${disk.style.toUpperCase()} ディスク — パーティションを表示できません`, `${disk.style.toUpperCase()} disk — partitions cannot be shown`))));
  }
  t.append(tb);
  return t;
}

function usageMeter(v) {
  const used = Math.max(0, (v.capacity ?? 0) - (v.free ?? 0));
  const p = pct(used, v.capacity);
  return h('div', { class: 'use', title: `${fmtBytes(used)} / ${fmtBytes(v.capacity)}` },
    h('div', { class: 'meter' }, h('div', { class: `meter-f${p > 90 ? ' hi' : ''}`, style: `width:${p}%` })),
    h('span', { class: 'use-t' }, `${Math.round(p)}%`));
}

export function stepper(steps, current) {
  const el = h('div', { class: 'stepper' });
  steps.forEach((s, i) => {
    if (i) el.append(h('div', { class: `st-line${i <= current ? ' on' : ''}` }));
    const st = i < current ? 'done' : i === current ? 'now' : 'next';
    el.append(h('div', { class: `st ${st}` },
      h('div', { class: 'st-dot' }, st === 'done' ? icon('check', 13) : String(i + 1)),
      h('div', { class: 'st-t' }, s)));
  });
  return el;
}

export function toggleCard({ title, desc, badge, badgeCls = 'rec', checked, onchange, disabled, reason, flag }) {
  const t = h('label', {
    class: `tgl${checked ? ' on' : ''}${disabled ? ' dim' : ''}`,
    onmouseenter: () => guide.show(guide.section(title, desc + (reason ? `<p class="g-warnline">${reason}</p>` : ''), 'info')),
    onmouseleave: () => guide.show(),
  },
    h('div', { class: 'tgl-top' },
      h('div', { class: 'tgl-i' },
        h('div', { class: 'tgl-t' }, title, badge ? chip(badge, badgeCls) : null),
        h('div', { class: 'tgl-d' }, desc)),
      h('div', { class: 'sw' },
        h('input', { type: 'checkbox', checked, disabled, onchange: (e) => onchange?.(e.target.checked) }),
        h('span', { class: 'sw-p' }))));
  if (flag) t.dataset.flag = flag;
  return t;
}

export function radioDiskCard(disk, { checked, disabled, reason, onclick, extra }) {
  return h('button', {
    class: `dcard${checked ? ' sel' : ''}${disabled ? ' dim' : ''}`,
    'data-test': `disk-${disk.number}`,
    onclick: disabled ? undefined : onclick,
    onmouseenter: () => guide.show(guide.forDisk(disk) + (reason ? guide.warn(reason) : '')),
    onmouseleave: () => guide.show(),
  },
    h('span', { class: 'radio' }),
    h('span', { class: 'dc-i' },
      h('span', { class: 'dc-t' },
        h('b', {}, T(`ディスク ${disk.number}`, `Disk ${disk.number}`)),
        h('span', { class: 'dc-model' }, disk.model),
        h('span', { class: 'dc-size' }, fmtBytes(disk.size)),
        disk.bus ? chip(disk.bus, 'bus') : null,
        chip((disk.style ?? 'unknown').toUpperCase(), disk.style === 'gpt' ? 'ok' : 'warn'),
        disk.system ? chip(S.badge.system, 'sys') : null,
        disk.virtual ? chip(S.badge.virtual) : null,
        disk.removable ? chip(S.badge.removable, 'warn') : null),
      reason ? h('span', { class: 'dc-why' }, icon('warn', 13), reason) : null,
      extra));
}

export function diskMeta(d) {
  return `${d.model} · ${fmtBytes(d.size)} · ${d.bus}` +
    (d.serial ? ` · S/N …${String(d.serial).slice(-4)}` : T(' · シリアルなし', ' · no serial'));
}

// The typed-confirmation dialog shown before any run.
export function confirmDialog({ disk, warnText, onOk, onCancel }) {
  const token = confirmToken(disk);
  const input = h('input', { class: 'cf-input', autocomplete: 'off', spellcheck: 'false', 'data-test': 'confirm-input', placeholder: token.kind === 'serial' ? T('末尾 4 文字', 'Last 4 characters') : T(`容量 (${token.unit})`, `Size (${token.unit})`) });
  const msg = h('div', { class: 'cf-msg' });
  const okBtn = btn(S.common.run, { kind: 'danger', onclick: tryOk, test: 'confirm-ok' });
  const overlay = h('div', { class: 'overlay' },
    h('div', { class: 'dialog', role: 'dialog' },
      h('div', { class: 'dlg-t' }, icon('shield', 18), S.confirm.title),
      h('div', { class: 'cf-disk' },
        h('div', { class: 'cf-dn' }, T(`ディスク ${disk.number}`, `Disk ${disk.number}`)),
        h('div', { class: 'cf-dm' }, disk.model),
        h('div', { class: 'cf-meta' }, `${fmtBytes(disk.size)} · ${disk.bus} · S/N ${disk.serial?.trim() || T('なし', 'none')}`)),
      callout('danger', 'warn', warnText),
      h('div', { class: 'cf-p' },
        token.kind === 'serial' ? S.confirm.serialPrompt : S.confirm.sizePrompt,
        ' ', h('span', { class: 'cf-hint' }, `${S.confirm.hint} ${token.text}`)),
      input, msg,
      h('div', { class: 'dlg-b' },
        btn(S.common.cancel, { onclick: close, test: 'confirm-cancel' }),
        okBtn)));
  function tryOk() {
    if (tokenMatches(token, input.value)) { close(); onOk(); }
    else { msg.textContent = S.confirm.mismatch; input.classList.add('bad'); }
  }
  input.addEventListener('keydown', (e) => { if (e.key === 'Enter') tryOk(); });
  input.addEventListener('input', () => { msg.textContent = ''; input.classList.remove('bad'); });
  overlay.addEventListener('mousedown', (e) => { if (e.target === overlay) close(); });
  function close() { overlay.remove(); onCancel?.(); }
  document.body.append(overlay);
  setTimeout(() => input.focus(), 30);
}

// Whole-disk wipe needs more than the usual serial token — it destroys the
// partition table itself. Type the disk number AND the serial suffix the CLI's
// confirm gate asks for.
export function confirmDiskDialog({ disk, onOk, onCancel }) {
  const token = confirmToken(disk);
  const numInput = h('input', { class: 'cf-input', autocomplete: 'off', spellcheck: 'false', 'data-test': 'confirm-num', placeholder: String(disk.number) });
  const tokInput = h('input', { class: 'cf-input', autocomplete: 'off', spellcheck: 'false', 'data-test': 'confirm-input', placeholder: token.kind === 'serial' ? T('末尾 4 文字', 'Last 4 characters') : T(`容量 (${token.unit})`, `Size (${token.unit})`) });
  const msg = h('div', { class: 'cf-msg' });
  const overlay = h('div', { class: 'overlay' },
    h('div', { class: 'dialog', role: 'dialog' },
      h('div', { class: 'dlg-t' }, icon('shield', 18), S.confirm.diskWipeTitle),
      h('div', { class: 'cf-disk' },
        h('div', { class: 'cf-dn' }, T(`ディスク ${disk.number}`, `Disk ${disk.number}`)),
        h('div', { class: 'cf-dm' }, disk.model),
        h('div', { class: 'cf-meta' }, `${fmtBytes(disk.size)} · ${disk.bus} · S/N ${disk.serial?.trim() || T('なし', 'none')}`)),
      callout('danger', 'warn', S.confirm.diskWipeBody),
      h('div', { class: 'cf-p' }, S.confirm.diskWipeQ),
      h('div', { class: 'cf-p' }, '1. ', S.confirm.diskNumPrompt(disk.number)),
      numInput,
      h('div', { class: 'cf-p' }, '2. ',
        token.kind === 'serial' ? S.confirm.serialPrompt : S.confirm.sizePrompt,
        ' ', h('span', { class: 'cf-hint' }, `${S.confirm.hint} ${token.text}`)),
      tokInput, msg,
      h('div', { class: 'dlg-b' },
        btn(S.common.cancel, { onclick: close, test: 'confirm-cancel' }),
        btn(S.common.run, { kind: 'danger', onclick: tryOk, test: 'confirm-ok' }))));
  function tryOk() {
    if (numInput.value.trim() !== String(disk.number)) {
      msg.textContent = S.confirm.mismatch; numInput.classList.add('bad'); return;
    }
    if (tokenMatches(token, tokInput.value)) { close(); onOk(); }
    else { msg.textContent = S.confirm.mismatch; tokInput.classList.add('bad'); }
  }
  for (const input of [numInput, tokInput]) {
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter') tryOk(); });
    input.addEventListener('input', () => { msg.textContent = ''; input.classList.remove('bad'); });
  }
  overlay.addEventListener('mousedown', (e) => { if (e.target === overlay) close(); });
  function close() { overlay.remove(); onCancel?.(); }
  document.body.append(overlay);
  setTimeout(() => numInput.focus(), 30);
}

// A plain OK/cancel dialog (no typed token): for remedies that change a Windows
// setting or restart it, not for disk writes.
export function simpleDialog({ title, ic = 'info', body, warn, okLabel, okKind = 'primary', onOk }) {
  const overlay = h('div', { class: 'overlay' },
    h('div', { class: 'dialog', role: 'dialog', 'data-test': 'simple-dialog' },
      h('div', { class: 'dlg-t' }, icon(ic, 18), title),
      h('p', { class: 'dlg-p' }, body),
      warn ? callout('warn', 'warn', warn) : null,
      h('div', { class: 'dlg-b' },
        btn(S.common.cancel, { onclick: close, test: 'dlg-cancel' }),
        btn(okLabel, { kind: okKind, onclick: () => { close(); onOk(); }, test: 'dlg-ok' }))));
  function close() { overlay.remove(); }
  overlay.addEventListener('mousedown', (e) => { if (e.target === overlay) close(); });
  document.body.append(overlay);
}

export function pageHeader(title, why, safe) {
  return h('div', { class: 'phead' },
    h('h1', {}, title),
    why ? h('p', { class: 'pwhy' }, why) : null,
    safe ? callout('safe', 'shield', safe) : null);
}

export { fmtMiB };
