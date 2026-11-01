// The permanent guide panel: explains whatever is under the cursor or selected.
// Sections are small HTML strings built here; screens call guide.show() on hover
// /select and guide.stick() for the screen's own explanation.
import { S, T } from './strings.js';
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
  efi: T('EFI システムパーティション (ESP) です。Windows を起動するためのブートローダーが入っています。消したり動かしたりすると起動できなくなります。', 'The EFI system partition (ESP). It holds the boot loader that starts Windows. Deleting or moving it leaves the PC unable to boot.'),
  msr: T('Microsoft 予約パーティション (MSR) です。Windows が内部で使う予約領域で、ボリュームがないため移動できません。', 'The Microsoft reserved partition (MSR). Windows uses it internally; it has no volume, so it cannot be moved.'),
  basic: T('データパーティションです。ファイルが入っている通常の領域です。', 'A data partition: a normal area that holds files.'),
  recovery: T('回復パーティションです。Windows が起動しないときの修復環境 (Windows RE) が入っています。消さないでください。C: を広げたいときの「後ろへずらす」対象として使います。', 'The recovery partition. It holds the repair environment (Windows RE) used when Windows does not start. Do not delete it. To extend C:, this is the partition you shift toward the end.'),
  moving: T('移動の途中で止まったパーティションです。Windows からは見えない専用タイプになっています。「中断した移動を再開」から完了させてください。', 'A partition that stopped in the middle of a move. It has a special type that hides it from Windows. Finish it from "Resume interrupted work".'),
  other: T('その他のパーティションです。', 'Another kind of partition.'),
  free: T('パーティションのない空き領域です。パーティションをここへ移動したり、拡張に使ったりできます。', 'Free space with no partition. You can move a partition here or use it to extend one.'),
};

export function forPartition(disk, p) {
  if (p === 'free') {
    return section(T('空き領域', 'Free space'), KIND_GUIDE.free, 'info');
  }
  let h = section(
    T(`${S.kind[p.kind] ?? p.kind}パーティション (#${p.number})`, `${S.kind[p.kind] ?? p.kind} partition (#${p.number})`),
    `${KIND_GUIDE[p.kind] ?? KIND_GUIDE.other}`,
    'info'
  );
  const facts = [];
  if (p.volume) {
    const v = p.volume;
    facts.push(
      T(`ファイルシステム: ${v.fs ?? '—'}`, `File system: ${v.fs ?? '—'}`) +
        (v.letters?.length ? T(` / ドライブ ${v.letters.join(' ')}`, ` / drive ${v.letters.join(' ')}`) : T(' / ドライブ文字なし', ' / no drive letter')) +
        (v.label ? T(` / 「${v.label}」`, ` / "${v.label}"`) : '')
    );
    if (v.capacity) facts.push(T(`${fmtBytes(v.capacity)} 中 ${fmtBytes(v.capacity - (v.free ?? 0))} 使用中`, `${fmtBytes(v.capacity - (v.free ?? 0))} of ${fmtBytes(v.capacity)} used`));
  }
  if (p.bitlocker) facts.push(T('BitLocker で暗号化されています', 'Encrypted with BitLocker'));
  h += list(facts);
  const can = [], why = [];
  if (p.kind === 'moving') {
    why.push(T('移動の途中です。まず「中断した移動を再開」で完了させてください', 'A move is in progress. Finish it first with "Resume interrupted work"'));
  }
  if (disk.system) {
    why.push(T('起動中の Windows があるディスク上のパーティションは、GUI では移動できません', 'Partitions on the disk of the running Windows cannot be moved in the GUI'));
  } else if (!p.volume) {
    why.push(T('ボリュームのないパーティション (MSR など) は移動できません', 'A partition without a volume (such as the MSR) cannot be moved'));
  } else if (p.kind !== 'moving') {
    can.push(T('「パーティションを移動」で別の位置へずらせます', '"Move partition" can shift it to another position'));
  }
  if (p.kind === 'basic' && p.volume?.fs === 'NTFS' && (disk.partitions ?? []).some((q) => q.start >= p.start + p.length && q.kind === 'basic' && q.volume?.fs === 'NTFS')) {
    can.push(T('「C: を広げる」で後ろのボリュームから空きを移して大きくできます', '"Extend C:" can grow it with space taken from a volume after it'));
  }
  if (disk.system && p.volume?.letters?.includes('C:')) {
    can.push(T('「OS を SSD/HDD に移行」で新しいディスクへ丸ごと移せます', '"Migrate OS to SSD/HDD" can move the whole system to a new disk'));
  } else if (disk.source_ok) {
    can.push(T('このディスクは移行の移行元にできます', 'This disk can be the source of a migration'));
  }
  if (can.length) h += section(S.guide.canDo, list(can), 'check');
  if (why.length) h += section(S.guide.whyNot, list(why), 'warn');
  return h;
}

export function forDisk(d) {
  const bits = [];
  if (d.system) bits.push(T('起動中の Windows があるディスクです', 'This disk holds the running Windows'));
  if (d.virtual) bits.push(T('仮想ディスク (VHD/VHDX) です', 'Virtual disk (VHD/VHDX)'));
  if (d.removable) bits.push(T(`リムーバブルディスク (${d.bus}) です`, `Removable disk (${d.bus})`));
  if (!bits.length) bits.push(T(`${d.bus} 接続の内蔵ディスクです`, `Internal ${d.bus} disk`));
  let h = section(T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`), bits.join(T('。', '. ')) + T('。', '.'), 'disks');
  h += list([T(`容量 ${fmtBytes(d.size)} / ${d.style.toUpperCase()} / セクタ ${d.sector_size} B`, `Size ${fmtBytes(d.size)} / ${d.style.toUpperCase()} / sector ${d.sector_size} B`)]);
  const can = [], why = [];
  if (d.error) {
    why.push(d.error);
  }
  if (d.source_ok) can.push(T('「OS を SSD/HDD に移行」の移行元にできます', 'Can be the source of "Migrate OS to SSD/HDD"'));
  else if (d.source_error) why.push(T(`移行元にできません: ${d.source_error}`, `Cannot be the source: ${d.source_error}`));
  if (d.target_ok) can.push(T('「OS を SSD/HDD に移行」の移行先にできます (内容はすべて消えます)', 'Can be the target of "Migrate OS to SSD/HDD" (everything on it is erased)'));
  else if (d.target_error) why.push(T(`移行先にできません: ${d.target_error}`, `Cannot be the target: ${d.target_error}`));
  if (d.system) why.push(T('起動中の Windows があるディスクです。C:・EFI・MSR は動かせませんが、それ以外のボリューム (回復・D: など) は --allow-system-disk で動かせます。典型的な流れ: D: や回復パーティションを後ろへずらして C: の後ろに空きを作り、C: を拡張します (C: の拡張は Windows 標準か CLI の partmove resize で)', 'This disk holds the running Windows. C:, the EFI partition and the MSR cannot be moved, but other volumes (recovery, D: and so on) can be with --allow-system-disk. A typical flow: shift D: or the recovery partition toward the end to make free space after C:, then extend C: (with Windows\' built-in tools or the CLI\'s partmove resize)'));
  if (can.length) h += section(S.guide.canDo, list(can), 'check');
  if (why.length) h += section(S.guide.whyNot, list(why), 'warn');
  return h;
}

export function forNav(key, title, desc, extra = '') {
  return section(title, desc + extra, key === 'planned' ? 'info' : 'info');
}
