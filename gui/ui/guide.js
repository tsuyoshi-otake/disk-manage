// The permanent guide panel: explains whatever is under the cursor or selected.
// Sections are small HTML strings built here; screens call guide.show() on hover
// /select and guide.stick() for the screen's own explanation.
import { S } from './strings.js';
import { iconHtml } from './icons.js';
import { fmtBytes } from './fmt.js';

let elBody = null;
let sticky = '';
let collapsed = false;

export function mount(el) {
  elBody = el;
  render();
}
export function stick(html) {
  sticky = html;
  render();
}
export function show(html) {
  render(html ?? sticky);
}
// Below this window width the guide starts collapsed so the wizard keeps room;
// an explicit open/close by the user wins until the next width-class change.
const NARROW_PX = 1100;
let narrow = null;
export function autoFit() {
  const n = window.innerWidth < NARROW_PX;
  if (n !== narrow) { narrow = n; setCollapsed(n); }
}

export function setCollapsed(v) {
  collapsed = v;
  document.getElementById('guide')?.classList.toggle('collapsed', collapsed);
  document.getElementById('app')?.classList.toggle('guide-collapsed', collapsed);
}
export function isCollapsed() { return collapsed; }

function render(html = sticky) {
  if (elBody) elBody.innerHTML = html || `<div class="g-mute">${S.guide.defaultTitle}</div>`;
}

// ---- content builders -----------------------------------------------------

export function section(title, bodyHtml, ic = 'info') {
  return `<div class="g-sec"><div class="g-h">${iconHtml(ic, 15)}<span>${title}</span></div><div class="g-b">${bodyHtml}</div></div>`;
}
export function list(items) {
  return `<ul class="g-list">${items.map((i) => `<li>${i}</li>`).join('')}</ul>`;
}
export function warn(t) { return `<div class="g-call warn">${iconHtml('warn', 14)}<div>${t}</div></div>`; }
export function ok(t) { return `<div class="g-call ok">${iconHtml('check', 14)}<div>${t}</div></div>`; }
export function note(t) { return `<div class="g-call info">${iconHtml('info', 14)}<div>${t}</div></div>`; }
export function err(t) { return `<div class="g-call err">${iconHtml('error', 14)}<div>${t}</div></div>`; }

const KIND_GUIDE = {
  efi: 'EFI システムパーティション (ESP) です。Windows を起動するためのブートローダーが入っています。消したり動かしたりすると起動できなくなります。',
  msr: 'Microsoft 予約パーティション (MSR) です。Windows が内部で使う予約領域で、ボリュームがないため移動できません。',
  basic: 'データパーティションです。ファイルが入っている通常の領域です。',
  recovery: '回復パーティションです。Windows が起動しないときの修復環境 (Windows RE) が入っています。消さないでください。C: を広げたいときの「後ろへずらす」対象として使います。',
  moving: '移動の途中で止まったパーティションです。Windows からは見えない専用タイプになっています。「中断した移動を再開」から完了させてください。',
  other: 'その他のパーティションです。',
  free: 'パーティションのない空き領域です。パーティションをここへ移動したり、拡張に使ったりできます。',
};

export function forPartition(disk, p) {
  if (p === 'free') {
    return section('空き領域', KIND_GUIDE.free, 'info');
  }
  let h = section(
    `${S.kind[p.kind] ?? p.kind}パーティション (#${p.number})`,
    `${KIND_GUIDE[p.kind] ?? KIND_GUIDE.other}`,
    'info'
  );
  const facts = [];
  if (p.volume) {
    const v = p.volume;
    facts.push(
      `ファイルシステム: ${v.fs ?? '—'}` +
        (v.letters?.length ? ` / ドライブ ${v.letters.join(' ')}` : ' / ドライブ文字なし') +
        (v.label ? ` / 「${v.label}」` : '')
    );
    if (v.capacity) facts.push(`${fmtBytes(v.capacity)} 中 ${fmtBytes(v.capacity - (v.free ?? 0))} 使用中`);
  }
  if (p.bitlocker) facts.push('BitLocker で暗号化されています');
  h += list(facts);
  const can = [], why = [];
  if (p.kind === 'moving') {
    why.push('移動の途中です。まず「中断した移動を再開」で完了させてください');
  }
  if (disk.system) {
    why.push('起動中の Windows があるディスク上のパーティションは、GUI では移動できません');
  } else if (!p.volume) {
    why.push('ボリュームのないパーティション (MSR など) は移動できません');
  } else if (p.kind !== 'moving') {
    can.push('「パーティションを移動」で別の位置へずらせます');
  }
  if (p.kind === 'basic' && p.volume?.fs === 'NTFS' && (disk.partitions ?? []).some((q) => q.start >= p.start + p.length && q.kind === 'basic' && q.volume?.fs === 'NTFS')) {
    can.push('「C: を広げる」で後ろのボリュームから空きを移して大きくできます');
  }
  if (disk.system && p.volume?.letters?.includes('C:')) {
    can.push('「OS を SSD/HDD に移行」で新しいディスクへ丸ごと移せます');
  } else if (disk.source_ok) {
    can.push('このディスクは移行の移行元にできます');
  }
  if (can.length) h += section(S.guide.canDo, list(can), 'check');
  if (why.length) h += section(S.guide.whyNot, list(why), 'warn');
  return h;
}

export function forDisk(d) {
  const bits = [];
  if (d.system) bits.push('起動中の Windows があるディスクです');
  if (d.virtual) bits.push('仮想ディスク (VHD/VHDX) です');
  if (d.removable) bits.push(`リムーバブルディスク (${d.bus}) です`);
  if (!bits.length) bits.push(`${d.bus} 接続の内蔵ディスクです`);
  let h = section(`ディスク ${d.number} — ${d.model}`, bits.join('。') + '。', 'disks');
  h += list([`容量 ${fmtBytes(d.size)} / ${d.style.toUpperCase()} / セクタ ${d.sector_size} B`]);
  const can = [], why = [];
  if (d.error) {
    why.push(d.error);
  }
  if (d.source_ok) can.push('「OS を SSD/HDD に移行」の移行元にできます');
  else if (d.source_error) why.push(`移行元にできません: ${d.source_error}`);
  if (d.target_ok) can.push('「OS を SSD/HDD に移行」の移行先にできます (内容はすべて消えます)');
  else if (d.target_error) why.push(`移行先にできません: ${d.target_error}`);
  if (d.system) why.push('起動中の Windows があるディスクです。C:・EFI・MSR は動かせませんが、それ以外のボリューム (回復・D: など) は --allow-system-disk で動かせます。典型的な流れ: D: や回復パーティションを後ろへずらして C: の後ろに空きを作り、C: を拡張します (C: の拡張は Windows 標準か CLI の partmove resize で)');
  if (can.length) h += section(S.guide.canDo, list(can), 'check');
  if (why.length) h += section(S.guide.whyNot, list(why), 'warn');
  return h;
}

export function forNav(key, title, desc, extra = '') {
  return section(title, desc + extra, key === 'planned' ? 'info' : 'info');
}
