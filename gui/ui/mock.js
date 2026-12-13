// Mock backend used when window.__TAURI__ is absent (plain browser preview).
// Data: 1 TB NVMe system disk (EFI, MSR, C: BitLocker, recovery, D:),
// 2 TB empty NVMe target, a USB stick (has partitions), a 512 GB SATA SSD
// (non-empty), and an MBR disk. Runs simulate progress in time-lapse.

import { T } from './strings.js';

const MiB = 1 << 20, GiB = 1 << 30;

export const DISKS = {
  version: 1,
  system_disk: 0,
  disks: [
    {
      number: 0, model: 'KIOXIA EXCERIA PLUS G3 SSD 1TB', serial: '51KB3F0A9PKT', bus: 'NVMe',
      size: 1000204886016, sector_size: 512, physical_sector_size: 4096,
      style: 'gpt', system: true, virtual: false, removable: false,
      source_ok: true, source_error: null,
      target_ok: false, target_error: 'disk 0 holds the running Windows; it cannot be the target',
      usable_start: 1048576, usable_end: 1000204869632,
      partitions: [
        { number: 1, kind: 'efi', type_guid: 'C12A7328-F81F-11D2-BA4B-00A0C93EC93B', type_name: 'EFI', name: 'EFI system partition', id: 'B3A5E001-1001-4001-8001-000000000001', start: 1048576, length: 104857600, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{a1}\\', letters: [], label: '', fs: 'FAT32', capacity: 104853504, free: 71434240 } },
        { number: 2, kind: 'msr', type_guid: 'E3C9E316-0B5C-4DB8-817D-F92DF00215AE', type_name: 'MSR', name: '', id: 'B3A5E001-1002-4002-8002-000000000002', start: 105906176, length: 16777216, attrs: '0x0000000000000000', bitlocker: false, volume: null },
        { number: 3, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'B3A5E001-1003-4003-8003-000000000003', start: 122683392, length: 499000000000, attrs: '0x0000000000000000', bitlocker: true, volume: { path: '\\\\?\\Volume{c}\\', letters: ['C:'], label: 'Windows', fs: 'NTFS', capacity: 498999300000, free: 402000000000 } },
        { number: 4, kind: 'recovery', type_guid: 'DE94BBA4-06D1-4D40-A16A-BFD50179D6AC', type_name: 'Windows RE', name: '', id: 'B3A5E001-1004-4004-8004-000000000004', start: 499122683392, length: 817889280, attrs: '0x8000000000000001', bitlocker: false, volume: { path: '\\\\?\\Volume{re}\\', letters: [], label: '', fs: 'NTFS', capacity: 817884160, free: 300000000 } },
        { number: 5, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'B3A5E001-1005-4005-8005-000000000005', start: 499940572672, length: 500264296960, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{d}\\', letters: ['D:'], label: T('データ', 'Data'), fs: 'NTFS', capacity: 500264296960, free: 300000000000 } },
      ],
      error: null,
    },
    {
      number: 1, model: 'Samsung SSD 990 PRO 2TB', serial: 'S7DCNJ0XA12345B', bus: 'NVMe',
      size: 2000398934016, sector_size: 512, physical_sector_size: 4096,
      style: 'gpt', system: false, virtual: false, removable: false,
      source_ok: false, source_error: 'disk 1 has no partitions',
      target_ok: true, target_error: null,
      usable_start: 1048576, usable_end: 2000398917632,
      partitions: [],
      error: null,
    },
    {
      number: 2, model: 'Lexar USB Flash Drive', serial: 'AA00000000001234', bus: 'USB',
      size: 62109253632, sector_size: 512, physical_sector_size: 512,
      style: 'gpt', system: false, virtual: false, removable: true,
      source_ok: true, source_error: null,
      target_ok: false, target_error: 'disk 2 is not empty: it has a partition table (use diskpart clean)',
      usable_start: 1048576, usable_end: 62109237248,
      partitions: [
        { number: 1, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'C7E20000-0001-4000-8000-0000000000AA', start: 1048576, length: 40000000000, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{e}\\', letters: ['E:'], label: T('USBメモリ', 'USB Drive'), fs: 'exFAT', capacity: 39999995904, free: 30000000000 } },
        { number: 2, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'C7E20000-0002-4000-8000-0000000000AB', start: 40000000000, length: 22108131328, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{h}\\', letters: ['H:'], label: 'RESCUE', fs: 'FAT32', capacity: 22108131328, free: 15000000000 } },
      ],
      error: null,
    },
    {
      number: 3, model: 'CT500MX500SSD1', serial: '2028E4AB91C7', bus: 'SATA',
      size: 500107862016, sector_size: 512, physical_sector_size: 4096,
      style: 'gpt', system: false, virtual: false, removable: false,
      source_ok: true, source_error: null,
      target_ok: false, target_error: 'disk 3 is not empty: it has a partition table (use diskpart clean)',
      usable_start: 1048576, usable_end: 500107845632,
      partitions: [
        { number: 1, kind: 'efi', type_guid: 'C12A7328-F81F-11D2-BA4B-00A0C93EC93B', type_name: 'EFI', name: 'EFI system partition', id: 'D11A0000-0001-4000-8000-0000000000BB', start: 1048576, length: 104857600, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{e1}\\', letters: [], label: '', fs: 'FAT32', capacity: 104853504, free: 90000000 } },
        { number: 2, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'D11A0000-0002-4000-8000-0000000000BB', start: 105906176, length: 107374182400, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{f}\\', letters: ['F:'], label: T('バックアップ', 'Backup'), fs: 'NTFS', capacity: 107374182400, free: 60000000000 } },
        { number: 3, kind: 'recovery', type_guid: 'DE94BBA4-06D1-4D40-A16A-BFD50179D6AC', type_name: 'Windows RE', name: '', id: 'D11A0000-0003-4000-8000-0000000000BB', start: 107480088576, length: 817889280, attrs: '0x8000000000000001', bitlocker: false, volume: { path: '\\\\?\\Volume{re2}\\', letters: [], label: '', fs: 'NTFS', capacity: 817884160, free: 300000000 } },
      ],
      error: null,
    },
    {
      number: 4, model: 'WDC WD2500JS-75NCB3', serial: 'WD-WMANKE712345', bus: 'SATA',
      size: 250059350016, sector_size: 512, physical_sector_size: 512,
      style: 'mbr', system: false, virtual: false, removable: false,
      source_ok: false, source_error: 'disk 4 is an MBR disk',
      target_ok: false, target_error: 'disk 4 is an MBR disk (clean it with diskpart first)',
      usable_start: 1048576, usable_end: 250059333632,
      partitions: [
        { number: 1, kind: 'basic', type_guid: null, type_name: 'NTFS', name: '', id: null, start: 1048576, length: 128849018880, attrs: '0x0000000000000000', bitlocker: false, mbr_type: 7, logical: false, active: true, volume: { path: '\\\\?\\Volume{mbr1}\\', letters: ['G:'], label: T('古いデータ', 'Old Data'), fs: 'NTFS', capacity: 128849018880, free: 40000000000 } },
        { number: 2, kind: 'basic', type_guid: null, type_name: 'FAT32', name: '', id: null, start: 128849960960, length: 32170225664, attrs: '0x0000000000000000', bitlocker: false, mbr_type: 12, logical: false, active: false, volume: { path: '\\\\?\\Volume{mbr2}\\', letters: [], label: '', fs: 'FAT32', capacity: 32170225664, free: 1000000000 } },
      ],
      error: null,
    },
    {
      // two adjacent NTFS volumes: the split / merge (#17) previews
      number: 5, model: 'WD Elements 25A3', serial: 'WX12A3456789', bus: 'USB',
      size: 1000170586112, sector_size: 512, physical_sector_size: 4096,
      style: 'gpt', system: false, virtual: false, removable: false,
      source_ok: true, source_error: null,
      target_ok: false, target_error: 'disk 5 is not empty: it has a partition table (use diskpart clean)',
      usable_start: 1048576, usable_end: 1000170569728,
      partitions: [
        { number: 1, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'F1E20000-0001-4000-8000-0000000000CC', start: 1048576, length: 644245094400, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{i}\\', letters: ['I:'], label: T('アーカイブ', 'Archive'), fs: 'NTFS', capacity: 644245090304, free: 450971566080 } },
        { number: 2, kind: 'basic', type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: 'Basic', name: '', id: 'F1E20000-0002-4000-8000-0000000000CD', start: 644246142976, length: 322122547200, attrs: '0x0000000000000000', bitlocker: false, volume: { path: '\\\\?\\Volume{j}\\', letters: ['J:'], label: 'Media', fs: 'NTFS', capacity: 322122543104, free: 128849018880 } },
      ],
      error: null,
    },
  ],
};

let journalState = { version: 1, exists: false };
export function setJournal(j) { journalState = j; }

// The PreOS reservation the `preos_*` commands answer about. The hash mods
// `#…:preos-queued|preos-interrupted|preos-done|preos-failed|preos-failed-flying|preos-missing`
// select each status the way journal/blockers pick theirs.
let preosState = { version: 1, command: 'preos', status: 'idle', armed: null, journal: false };
let staleUpdateChecks = 0;
export function setPreos(status) {
  const q = {
    id: '7c0a1b2c', disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789',
    steps_total: 1, steps_done: status === 'interrupted' ? 0 : status === 'done' || status === 'failed' ? 1 : 0,
    steps: [{ n: 1, op: 'move', partition: 3, part_id: 'B3A5E001-1003-4003-8003-000000000003', from: 122683392, to: 400122683392, length: 499000000000 }],
  };
  const base = { version: 1, command: 'preos', queue: q };
  preosState = {
    idle: { version: 1, command: 'preos', status: 'idle', armed: null, journal: false },
    queued: { ...base, status: 'queued', armed: '{12345678-abcd-ef01-2345-6789abcdef01}', journal: false },
    'queued-disarmed': { ...base, status: 'queued', armed: null, journal: false },
    interrupted: { ...base, status: 'interrupted', armed: null, journal: true },
    done: { ...base, status: 'done', armed: null, journal: false, result: { id: q.id, status: 'ok', time: '2026-10-27T03:14:15Z', steps_done: 1, steps_total: 1, message: '' } },
    failed: { ...base, status: 'failed', armed: null, journal: false, result: { id: q.id, status: 'error', time: '2026-10-27T03:14:15Z', steps_done: 0, steps_total: 1, message: 'the staged image could not mount the queue volume' } },
    // failed mid-move: the journal is left behind (--cancel refused, --rearm allowed)
    'failed-flying': { ...base, status: 'failed', armed: null, journal: true, result: { id: q.id, status: 'error', time: '2026-10-27T03:14:15Z', steps_done: 0, steps_total: 1, message: 'step 1: read error at 123456789' } },
    missing: { version: 1, command: 'preos', status: 'missing', armed: '{12345678-abcd-ef01-2345-6789abcdef01}', journal: false },
  }[status] ?? base;
}

const listeners = { 'run-event': new Set(), 'run-exit': new Set(), 'confirm-close': new Set() };
export function listen(name, cb) {
  (listeners[name] ??= new Set()).add(cb);
  return Promise.resolve(() => listeners[name].delete(cb));
}
function emit(name, payload) {
  if ((name === 'run-event' || name === 'run-exit') && payload.run_id == null) payload = runPayload(payload);
  for (const cb of listeners[name] ?? []) cb({ payload });
}

const P = (v) => Promise.resolve(v);
const disk = (n) => DISKS.disks.find((d) => d.number === n);
const err = (msg) => Promise.reject(msg);

function clonePlan({ source, target, opts = {} }) {
  const s = disk(source), t = disk(target);
  if (!s) return err(`disk ${source} not found`);
  if (!t) return err(`disk ${target} not found`);
  if (!s.source_ok) return err(s.source_error || 'cannot be a source');
  if (!t.target_ok) return err(t.target_error || 'cannot be a target');
  const encrypted = s.partitions.filter((p) => p.bitlocker);
  if (s.system && !opts.decrypt && encrypted.some((p) => p.volume?.letters?.includes('C:'))) {
    return err('partition #3 (C:) is BitLocker-encrypted and in use by the running Windows; add --decrypt or decrypt it first');
  }
  if (opts.decrypt && opts.no_vss) {
    return err('--decrypt reads BitLocker volumes through a VSS snapshot; drop --no-vss');
  }
  const lastEnd = Math.max(...s.partitions.map((p) => p.start + p.length));
  const cEnd = s.partitions.find((p) => p.volume?.letters?.includes('C:'))?.start + 0 || 0;
  const shift = opts.grow_c ? Math.max(0, t.usable_end - lastEnd) : 0;
  const parts = s.partitions.map((p) => {
    const ntfs = p.volume && p.volume.fs === 'NTFS';
    const method_kind = p.bitlocker && !opts.decrypt ? 'raw' : ntfs ? (p.bitlocker ? 'vss_decrypted' : 'vss') : 'raw';
    const moved = opts.grow_c && p.start > cEnd;
    return {
      index: p.number, type_name: p.type_name, kind: p.kind, length: p.length,
      offset: p.start,
      target_offset: moved ? p.start + shift : p.start,
      method: method_kind === 'raw' ? 'raw copy' : method_kind === 'vss_decrypted' ? 'VSS snapshot, decrypted to plain NTFS' : 'VSS snapshot',
      method_kind,
      copy_bytes: ntfs && method_kind !== 'raw' ? p.volume.capacity - p.volume.free : p.length,
      left_out: ntfs && p.volume?.letters?.includes('C:') ? ['pagefile.sys', 'hiberfil.sys'] : [],
      moved,
    };
  });
  return P({
    event: 'plan',
    source: { number: s.number, model: s.model, serial: s.serial, size: s.size, bus: s.bus },
    target: { number: t.number, model: t.model, serial: t.serial, size: t.size, bus: t.bus },
    disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789',
    grow_c: !!opts.grow_c, decrypt: !!opts.decrypt, vss: !opts.no_vss, verify: !opts.no_verify,
    encrypted: encrypted.map((p) => ({ partition: p.number, letters: p.volume?.letters ?? [] })),
    partitions: parts,
    unallocated_after: Math.max(0, t.usable_end - (lastEnd + shift)),
    apply: false,
  });
}

// Mirror of `partmove allocate`'s plan: existing gaps between the target and the
// donor (each floored to a whole MiB) are used first; each partition in the span
// slides right by `size` minus the gaps before it, the donor shrinks by only what
// the gaps could not provide — nothing shrinks when they cover the request — and
// the target extends into the freed gap. WinRE is bracketed when the running
// WinRE image sits on a moved recovery partition (mocked as: any recovery
// partition that actually moves is on the system disk).
function allocPlan({ disk: dnum, from, to, size }) {
  const d = disk(dnum);
  if (!d) return err(`disk ${dnum} not found`);
  const tgt = d.partitions.find((x) => x.number === to);
  const dnr = d.partitions.find((x) => x.number === from);
  if (!tgt) return err(`partition ${to} not found`);
  if (!dnr) return err(`partition ${from} not found`);
  if (!(dnr.start >= tgt.start + tgt.length)) return err('the donor is before the target on the disk');
  // slide(): the span (target.start, donor.start] sorted by start; each entry gets
  // `size` minus the floored gaps accumulated before it (its own gap included)
  const span = d.partitions.filter((p) => p.start > tgt.start && p.start <= dnr.start).sort((a, b) => a.start - b.start);
  let prevEnd = tgt.start + tgt.length, free = 0;
  const shifts = span.map((p) => {
    free += Math.floor(Math.max(0, p.start - prevEnd) / MiB) * MiB;
    prevEnd = p.start + p.length;
    return { p, shift: Math.max(0, size - free) };
  });
  const donorShift = shifts.find((s) => s.p === dnr)?.shift ?? 0;
  const movers = shifts.filter((s) => s.shift > 0).reverse(); // move order: rightmost first
  const moved = movers.map((s) => s.p);
  const winre = moved.find((p) => p.kind === 'recovery' && d.system);
  const steps = [];
  const add = (kind, partition, extra = {}) => steps.push({ n: steps.length + 1, kind, partition, ...extra });
  if (winre) add('winre_disable', winre.number);
  if (donorShift > 0) add('shrink', dnr.number, { from_length: dnr.length, new_length: dnr.length - donorShift });
  for (const { p, shift } of movers)
    add('move', p.number, { kind_name: p.kind, type: p.type_guid, from: p.start, to: p.start + shift, length: p === dnr ? dnr.length - donorShift : p.length });
  if (winre) add('winre_enable', winre.number);
  add('extend', tgt.number, { from_length: tgt.length, new_length: tgt.length + size });
  // deliberately not MiB-aligned: Get-PartitionSupportedSize returns raw bytes and the
  // size screen must cope (the real value on a VHDX was 1495003136).
  const room = Math.floor(((dnr.volume?.free ?? 0) - GiB) / MiB) * MiB + 12345;
  const need = Math.max(0, size - free); // what the gaps cannot provide falls to the donor
  // `#alloc/...:blockers` pretends Windows' online floor was hit even for a
  // small request, so the blocker diagnosis rows (issue #13 stage A) are
  // visible in the preview
  const demoBlockers = window.__MOCK_BLOCKERS__ === true;
  const over = need > room || demoBlockers;
  const locked = moved.filter((p) => p.bitlocker).map((p) => `#${p.number}`);
  const checks = [
    { id: 'size', status: 'ok', name: T('サイズ', 'Size'), detail: `${fmtMiBLocal(size)}`, fix: '' },
    { id: 'parts', status: 'ok', name: T('パーティション', 'Partition'), detail: `#${to} <- #${from}`, fix: '' },
    { id: 'movable', status: 'ok', name: T('移動するパーティション', 'Partitions to move'), detail: moved.length ? moved.map((p) => `#${p.number}`).join(', ') : 'nothing moves', fix: '' },
    ...(need > 0 || demoBlockers
      ? [{ id: 'shrink', status: over ? 'fail' : 'ok', name: T('縮小可能量', 'Shrinkable amount'), detail: over ? T(`${fmtMiBLocal(Math.max(need, room + GiB))} は最大 ${fmtMiBLocal(room)} を超えています`, `${fmtMiBLocal(Math.max(need, room + GiB))} exceeds the maximum of ${fmtMiBLocal(room)}`) : `${fmtMiBLocal(room)} available, ${fmtMiBLocal(need)} requested`, fix: over ? T(`サイズを ${fmtMiBLocal(room + free)} 以下にしてください。${REMEDY_HINT}`, `Make the size ${fmtMiBLocal(room + free)} or less. ${REMEDY_HINT}`) : '' }]
      : []),
    { id: 'bitlocker', status: locked.length ? 'fail' : 'ok', name: 'BitLocker', detail: locked.length ? T(`${locked.join(', ')}: ${locked[0]} は BitLocker で暗号化されているため移動できません (Windows の BitLocker ドライバが、暗号化ボリュームの領域への直接の書き込みを止めます)`, `${locked.join(', ')}: ${locked[0]} is encrypted with BitLocker and cannot be moved (the Windows BitLocker driver blocks direct writes to an encrypted volume's area)`) : 'not present on moved partitions', fix: locked.length ? T('移動するボリュームの BitLocker を解除してください (manage-bde -off)', 'Turn off BitLocker on the volumes to move (manage-bde -off)') : '' },
    { id: 'system', status: 'ok', name: T('実行中の Windows', 'Running Windows'), detail: 'not moved', fix: '' },
    pagefileCheck(d, moved.find((p) => (p.volume?.letters ?? []).length > 0)),
    { id: 'winre', status: 'ok', name: 'WinRE', detail: winre ? T(`#${winre.number} — 実行中は一時的に無効化します`, `#${winre.number} — disabled temporarily during the run`) : 'not on moved partitions', fix: '' },
  ];
  // the CLI appends the blocker diagnosis right after the failed shrink check
  if (over) {
    const at = checks.findIndex((c) => c.id === 'shrink');
    checks.splice(at + 1, 0, ...blockerChecks(dnr));
  }
  // the real CLI emits the plan, then an error event; the backend hands the GUI the
  // plan with that message in `blocked`
  const failed = checks.find((c) => c.status === 'fail');
  return P({
    event: 'plan', disk: dnum, from, to, size, free, steps, checks,
    moves: moved.map((p) => p.number), max_size: room + free,
    target: { number: d.number, model: d.model, serial: d.serial, size: d.size, bus: d.bus },
    apply: false,
    ...(failed ? { blocked: `pre-check failed: ${failed.name} — ${failed.detail}` } : {}),
  });
}

// the pagefile on a moved volume as `partmove allocate` reports it: 'configured'
// (remedy: pagefile_off) → after fix_pagefile 'pending' (remedy: reboot) → after
// reboot 'clear'. `#alloc:pffail` starts in 'configured'.
let pfState = null;
function pagefileState() { return pfState ?? (window.__MOCK_PFFAIL__ ? 'configured' : 'clear'); }
function pagefileCheck(d, mp) {
  // no volume moves → the pagefile cannot block anything (mirrors the CLI)
  if (!mp) return { id: 'pagefile', status: 'ok', name: T('ページファイル', 'Pagefile'), detail: 'not on moved volumes', fix: '', action: null };
  const l = mp.volume?.letters?.[0] ?? 'D:';
  const where = `#${mp.number} (${l})`;
  switch (pagefileState()) {
    case 'configured':
      return { id: 'pagefile', status: 'fail', name: T('ページファイル', 'Pagefile'), detail: T(`${where} に Windows のページファイル (pagefile.sys) が設定されています。使用中のページファイルはボリュームをロックできないため、このパーティションは動かせません`, `A Windows pagefile (pagefile.sys) is configured on ${where}. A pagefile in use keeps the volume from being locked, so this partition cannot be moved`), fix: T(`ページファイルを C: へ移して Windows を再起動してください (GUI では下のボタン、コマンドでは partmove pagefile --off ${l} --apply)`, `Move the pagefile to C: and restart Windows (in the GUI the button below, on the command line partmove pagefile --off ${l} --apply)`), action: { kind: 'pagefile_off', letters: [l] } };
    case 'pending':
      return { id: 'pagefile', status: 'fail', name: T('ページファイル', 'Pagefile'), detail: T(`${where} から外す設定は済んでいますが、再起動するまでは使用中のままです`, `The pagefile has been removed from ${where} in the settings, but it stays in use until a restart`), fix: T('Windows を再起動してから、もう一度チェックしてください', 'Restart Windows, then check again'), action: { kind: 'reboot' } };
    default:
      return { id: 'pagefile', status: 'ok', name: T('ページファイル', 'Pagefile'), detail: 'not on moved volumes', fix: '', action: null };
  }
}
function fmtMiBLocal(b) { return `${Math.round(b / MiB)} MiB`; }

// the fix text the CLI puts on the failed shrink check, shared by allocate/resize
const REMEDY_HINT = T('下の一覧の移動できないものを取り除くと、縮められる量が増えることがあります (取り除いたらもう一度チェックします)', 'Removing the unmovable items listed below may increase how much can be shrunk (check again after removing them)');

// The online-shrink blocker diagnosis the CLI appends to a failed shrink check
// (issue #13 stage A). `#alloc/...:blockers` pretends the donor's volume hosts
// hiberfil + shadow storage so both remedies show; each fix clears its row on
// the next plan fetch, mirroring the real re-measure. In reality the
// hibernate_off button only appears on the running Windows' own volume — the
// mock puts it on the donor so the remedy is visible.
let blockerState = null;
function blockers() {
  blockerState ??= { hiberfil: true, shadows: true };
  const on = window.__MOCK_BLOCKERS__ === true;
  return { hiberfil: on && blockerState.hiberfil, shadows: on && blockerState.shadows };
}
function blockerChecks(dnr) {
  const b = blockers();
  const l = dnr.volume?.letters?.[0] ?? 'D:';
  const vol = (dnr.volume?.path ?? '\\\\?\\Volume{?}\\').replace(/\\+$/, '');
  const rows = [];
  const pf = pagefileState();
  if (pf === 'configured')
    rows.push({ id: 'blocker_pagefile', status: 'fail', name: T('ページファイル', 'Pagefile'),
      detail: T(`${l} にページファイル (次の起動からここに作られます)。開かれているページファイルは移動できず、縮小を止めています`, `Pagefile on ${l} (created here from the next boot). An open pagefile cannot be moved and is blocking the shrink`),
      fix: T(`ページファイルを C: へ移して Windows を再起動してください (GUI では下のボタン、コマンドでは partmove pagefile --off ${l} --apply)`, `Move the pagefile to C: and restart Windows (in the GUI the button below, on the command line partmove pagefile --off ${l} --apply)`),
      action: { kind: 'pagefile_off', letters: [l] } });
  else if (pf === 'pending')
    rows.push({ id: 'blocker_pagefile', status: 'fail', name: T('ページファイル', 'Pagefile'),
      detail: T(`${l} に使用中のページファイルがあります。設定からは外れていますが再起動するまでは残り、移動できないファイルとして縮小を止めています`, `${l} has a pagefile in use. It is no longer configured but stays until a restart, blocking the shrink as an unmovable file`),
      fix: T('Windows を再起動してから、もう一度チェックしてください', 'Restart Windows, then check again'), action: { kind: 'reboot' } });
  if (b.hiberfil)
    rows.push({ id: 'blocker_hibernation', status: 'fail', name: T('休止状態ファイル', 'Hibernation file'),
      detail: T(`${l}\\hiberfil.sys (8.00 GiB) は実行中の Windows の休止状態用ファイルで、縮小を止めています`, `${l}\\hiberfil.sys (8.00 GiB) is the running Windows' hibernation file and is blocking the shrink`),
      fix: T('休止状態を無効にして hiberfil.sys を削除してください (高速スタートアップも無効になります。GUI では下のボタン、コマンドでは partmove hibernate --off --apply)', 'Turn off hibernation to delete hiberfil.sys (this also turns off Fast Startup; in the GUI the button below, on the command line partmove hibernate --off --apply)'),
      action: { kind: 'hibernate_off' } });
  if (b.shadows)
    rows.push({ id: 'blocker_shadow', status: 'fail', name: T('復元ポイント (シャドウ コピー)', 'Restore points (shadow copies)'),
      detail: T('このボリュームにシステムの復元ポイントの記憶域があります (3 個、使用中 5.00 GiB / 上限 16.00 GiB)。記憶域のファイルは移動できません', 'This volume holds the storage for system restore points (3, 5.00 GiB used / 16.00 GiB max). The storage files cannot be moved'),
      fix: T(`このボリュームの復元ポイントをすべて削除してください — 削除した復元ポイントは元に戻せません (GUI では下のボタン、コマンドでは partmove shadows --delete ${l} --apply)`, `Delete all restore points on this volume — deleted restore points cannot be brought back (in the GUI the button below, on the command line partmove shadows --delete ${l} --apply)`),
      action: { kind: 'shadows_delete', volume: vol } });
  if (!rows.length)
    rows.push({ id: 'blocker_other', status: 'warn', name: T('移動できないファイル', 'Unmovable files'),
      detail: T('ページファイル・休止状態・復元ポイントのどれも見つかりませんでした。NTFS のメタデータ (MFT・$LogFile など) やそのほかの移動できないファイルが縮小を止めています', 'No pagefile, hibernation file or restore points were found. NTFS metadata (the MFT, $LogFile and so on) or other unmovable files are blocking the shrink'),
      fix: T('どのファイルが残っているかは特定できません。要求サイズを上げて試してください (オフラインでのさらなる縮小は今後対応予定です)', 'Which files remain cannot be determined. Try a larger requested size (shrinking further offline is planned)') });
  rows.push({ id: 'shrink_offline', status: 'warn', name: T('オフラインでの縮小', 'Offline shrink'),
    detail: T('移動できないファイルの先まで縮めるには NTFS を直接操作するオフライン処理が要ります。今後対応予定です (issue #13 後半)', 'Shrinking past unmovable files needs offline processing that works on NTFS directly. Planned (second half of issue #13)'), fix: '' });
  return rows;
}

function allocEvents(plan) {
  const evs = [{ event: 'plan', ...plan, apply: true }];
  const overallTotal = plan.steps.filter((s) => s.kind === 'move').reduce((a, s) => a + s.length, 0);
  let overall = 0;
  for (const s of plan.steps) {
    evs.push({ event: 'step', n: s.n, of: plan.steps.length, kind: s.kind, partition: s.partition, state: 'start' });
    if (s.kind === 'move') {
      for (let i = 0; i <= 4; i++) {
        const done = Math.round((s.length * i) / 4);
        evs.push({ event: 'progress', step: s.n, done, total: s.length, overall_done: overall + done, overall_total: overallTotal, rate: 700 * MiB });
      }
      overall += s.length;
    }
    evs.push({ event: 'step', n: s.n, of: plan.steps.length, kind: s.kind, partition: s.partition, state: 'done' });
  }
  evs.push({ event: 'done', seconds: 11.7 });
  return evs;
}

function movePlan({ disk: dnum, partition, to, allowSystem, preos }) {
  const d = disk(dnum);
  if (!d) return err(`disk ${dnum} not found`);
  const p = d.partitions.find((x) => x.number === partition);
  if (!p) return err(`partition ${partition} not found`);
  if (d.system && !allowSystem) return err(`disk ${dnum} holds the running Windows; refusing without --allow-system-disk`);
  if (d.system && (p.volume?.letters ?? []).includes('C:') && !preos) return err(`cannot lock or dismount volume C:\\ (it holds the running Windows)`);
  if (p.bitlocker && !preos) return err(T(`#${p.number} は BitLocker で暗号化されているため、Windows の実行中は移動できません。パーティションの移動を起動時実行で行えば (--preos、GUI では「再起動して実行」)、暗号化したまま移動できます`, `#${p.number} is encrypted with BitLocker and cannot be moved while Windows is running. As a boot-time run (--preos; in the GUI "Restart and run") the partition can be moved while it stays encrypted`));
  const distance = Math.abs(to - p.start);
  return P({
    event: 'plan', disk: dnum, partition, part_id: p.id, type_name: p.kind,
    length: p.length, from: p.start, to, direction: to > p.start ? 'right' : 'left',
    distance, chunk: Math.min(distance, 256 * MiB), aligned: to % MiB === 0,
    target: { number: d.number, model: d.model, serial: d.serial, size: d.size, bus: d.bus },
  });
}

// --- simulated runs -------------------------------------------------------

let timers = [];
let mockRunId = null;

export function cancelTimers() { timers.forEach(clearTimeout); timers = []; }
function at(ms, fn) { timers.push(setTimeout(fn, ms)); }
const FROZEN = () => window.__MOCK_FROZEN__;

function runPayload(payload, runId = mockRunId) {
  return runId == null ? payload : { ...payload, run_id: runId };
}

function simulate(kind, events, spanMs = 9000, code = 0, stderr = '') {
  if (FROZEN()) { return; } // frozen previews inject their own state
  const runId = mockRunId;
  let t = 300;
  const step = spanMs / events.length;
  for (const ev of events) { at(t, () => emit('run-event', runPayload(ev, runId))); t += step; }
  at(t, () => emit('run-exit', runPayload({ code, stderr }, runId)));
}

function cloneEvents(plan) {
  const evs = [
    { event: 'plan', ...plan, apply: true },
    { event: 'vss', set_id: '{12345678-1234-1234-1234-1234567890AB}', volumes: 3, writers: 10, failed: 0, failed_writers: [] },
  ];
  const total = plan.partitions.reduce((a, p) => a + (p.copy_bytes ?? p.length), 0);
  let overall = 0;
  for (const p of plan.partitions) {
    const pt = p.copy_bytes ?? p.length;
    for (let i = 0; i <= 4; i++) {
      const done = Math.round((pt * i) / 4);
      evs.push({ event: 'progress', partition: p.index, done, total: pt, overall_done: overall + done, overall_total: total, rate: 900 * MiB });
    }
    overall += pt;
    evs.push({ event: 'partition_done', partition: p.index, verified: true });
  }
  evs.push({
    event: 'done', seconds: 9.4, moved: plan.grow_c,
    extend_c: plan.grow_c ? 'Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax' : null,
    online_cmd: `Set-Disk -Number ${plan.target?.number ?? 1} -IsOffline $false`,
    bitlocker_reenable: !!plan.decrypt,
  });
  return evs;
}

function moveEvents(plan, resume = false) {
  const evs = [{ event: 'plan', ...plan, resume, phase: resume ? 'copy' : undefined, done: resume ? Math.round(plan.length * 0.35) : undefined }];
  const from = resume ? Math.round(plan.length * 0.35) : 0;
  for (let i = 0; i <= 5; i++) {
    const done = Math.round(from + ((plan.length - from) * i) / 5);
    evs.push({ event: 'progress', phase: 'copy', done, total: plan.length, rate: 650 * MiB });
  }
  evs.push({ event: 'done', start: plan.to, seconds: 6.2 });
  return evs;
}

// ---------- mock plans for the op flows (#11-#18) --------------------------

const chk = (id, status, name, detail = '', fix = '', action = null) => ({ id, status, name, detail, fix, action });
const tgt = (d) => ({ number: d.number, model: d.model, serial: d.serial, size: d.size, bus: d.bus });
const findPart = (dn, pn) => (disk(dn)?.partitions ?? []).find((p) => p.number === pn);
const freeOf = (d) => {
  // mock equivalent of freeExtents(): usable area minus partition ranges
  const ex = [];
  let cur = d.usable_start ?? 1048576;
  for (const p of [...(d.partitions ?? [])].sort((x, y) => x.start - y.start)) {
    if (p.start > cur) ex.push({ start: cur, length: p.start - cur });
    cur = Math.max(cur, p.start + p.length);
  }
  if ((d.usable_end ?? d.size) > cur) ex.push({ start: cur, length: d.usable_end - cur });
  return ex;
};
const firstFit = (d, len) => freeOf(d).find((e) => e.length >= len);

function protectChecks(d, p, op) {
  // mirrors partops::protect_checks: hard fails on windows/boot_esp/moving,
  // warn-or-fail on esp/msr/recovery/bitlocker/pagefile, ok on volume
  const sys = disk(0);
  const winPart = (sys?.partitions ?? []).find((q) => q.volume?.letters?.includes('C:'));
  const checks = [];
  if (d.system && winPart && p.number === winPart.number) {
    checks.push(chk('windows', 'fail', 'Windows', T('実行中の Windows があるパーティションは操作できません', 'The partition of the running Windows cannot be changed')));
  }
  if (p.kind === 'moving') checks.push(chk('moving', 'fail', T('移動の中断', 'Interrupted move'), T('partmove の移動が途中で止まっています。先に再開してください', 'A partmove move stopped halfway. Resume it first')));
  if (p.kind === 'efi') checks.push(chk('esp', 'warn', T('EFI システム', 'EFI system'), T('ESP です。削除・消去すると起動できなくなる恐れがあります', 'This is the ESP. Deleting or wiping it may leave the PC unable to boot')));
  if (p.kind === 'msr') checks.push(chk('msr', 'fail', 'MSR', T('Microsoft 予約パーティションは操作できません', 'The Microsoft reserved partition cannot be changed')));
  if (p.kind === 'recovery') checks.push(chk('recovery', 'warn', T('回復パーティション', 'Recovery partition'), T('Windows 回復環境が入っています', 'Holds the Windows recovery environment')));
  if (p.bitlocker) checks.push(chk('bitlocker', 'warn', 'BitLocker', T('暗号化されたボリュームです', 'Encrypted volume')));
  if (p.volume) checks.push(chk('volume', 'ok', T('ボリューム', 'Volume'), T('マウント中のボリュームをロックして dismount します', 'The mounted volume is locked and dismounted')));
  else if (op === 'format') checks.push(chk('volume', 'fail', T('ボリューム', 'Volume'), T('フォーマットできるボリュームがありません', 'No volume to format')));
  return checks;
}

function createPlanMock({ disk: dn, opts = {}, allowSystem }) {
  const d = disk(dn);
  if (!d) return err(`disk ${dn} not found`);
  const size = Math.ceil((opts.size ?? 0) / MiB) * MiB;
  const checks = [chk('size', size > 0 ? 'ok' : 'fail', T('サイズ', 'Size'), `${(size / MiB).toFixed(1)} MiB`, size > 0 ? '' : T('--size を指定してください', 'Specify --size'))];
  const fit = firstFit(d, size);
  checks.push(chk('fit', fit ? 'ok' : 'fail', T('空き領域', 'Free space'), fit ? T(`先頭 ${(fit.length / MiB).toFixed(0)} MiB の空き領域に収まります`, `Fits in the first free extent (${(fit.length / MiB).toFixed(0)} MiB)`) : T('このサイズが入る空き領域がありません', 'No free space large enough for this size')));
  checks.push(chk('slot', 'ok', T('スロット', 'Slot'), T('GPT エントリに空きがあります', 'A GPT entry is free')));
  if (opts.fs === 'ntfs' && opts.type === 'esp') checks.push(chk('type', 'warn', T('種類とファイルシステム', 'Type and file system'), T('ESP は通常 FAT32 です', 'An ESP is normally FAT32')));
  return P({
    event: 'plan', op: 'create', disk: dn, partition: (d.partitions ?? []).length + 1, kind: 'basic',
    type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7', type_name: opts.type ?? 'data',
    part_id: 'E5F60000-0000-4000-8000-0000000000C1', start: fit?.start ?? null, length: size,
    requested: opts.size ?? 0, offset_fixed: !!opts.offset,
    fs: opts.fs ?? 'ntfs', label: opts.label || null, letter: opts.letter ?? 'auto',
    checks, apply: false, target: tgt(d),
  });
}

function deletePlanMock({ disk: dn, partition }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return err(`partition ${partition} not found on disk ${dn}`);
  return P({
    event: 'plan', op: 'delete', disk: dn, partition, part_id: p.id ?? 'C7E20000',
    kind: p.kind, type_name: p.type_name, start: p.start, length: p.length,
    checks: protectChecks(d, p, 'delete'), apply: false, target: tgt(d),
  });
}

function formatPlanMock({ disk: dn, partition, opts = {} }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return err(`partition ${partition} not found on disk ${dn}`);
  return P({
    event: 'plan', op: 'format', disk: dn, partition, part_id: p.id, kind: p.kind,
    start: p.start, length: p.length, fs: opts.fs ?? 'ntfs', label: opts.label || null, quick: !opts.full,
    checks: protectChecks(d, p, 'format'), apply: false, target: tgt(d),
  });
}

function resizePlanMock({ disk: dn, partition, size, allowSystem }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return err(`partition ${partition} not found on disk ${dn}`);
  const after = (d.partitions ?? []).filter((q) => q.start >= p.start + p.length).map((q) => q.start).concat([d.usable_end ?? d.size]);
  const freeAfter = Math.min(...after) - (p.start + p.length);
  const used = p.volume ? p.volume.capacity - p.volume.free : Math.round(p.length * 0.6);
  const minLen = Math.ceil(used / MiB) * MiB;
  const maxLen = p.length + Math.max(0, freeAfter);
  if (size == null) {
    // bounds probe only: the GUI asks for min/max before offering the slider
    return P({ event: 'plan', op: 'resize', disk: dn, partition, length: p.length, min_length: minLen, max_length: maxLen, free_after: Math.max(0, freeAfter), probe: true });
  }
  const newLen = Math.ceil(size / MiB) * MiB;
  const direction = newLen < p.length ? 'shrink' : newLen > p.length ? 'extend' : null;
  const checks = [
    chk('size', newLen === p.length ? 'fail' : 'ok', T('サイズ', 'Size'), `${(newLen / MiB).toFixed(1)} MiB`, newLen === p.length ? T('すでにそのサイズです', 'Already that size') : ''),
    chk('part', p.kind === 'basic' || p.kind === 'recovery' ? 'ok' : 'fail', T('パーティション', 'Partition'), p.type_name),
    chk('fs', p.volume?.fs === 'NTFS' ? 'ok' : 'fail', T('ファイルシステム', 'File system'), p.volume?.fs ?? T('なし', 'none'), p.volume?.fs === 'NTFS' ? '' : T('NTFS のみ対応しています', 'Only NTFS is supported')),
  ];
  if (direction === 'shrink') {
    checks.push(chk('shrink', newLen >= minLen ? 'ok' : 'fail', T('縮小可能範囲', 'Shrinkable range'), T(`最小 ${(minLen / MiB).toFixed(0)} MiB`, `Minimum ${(minLen / MiB).toFixed(0)} MiB`)));
    if (window.__MOCK_BLOCKERS__) {
      checks.push(chk('blocker_hibernation', 'fail', T('休止ファイル', 'Hibernation file'), T('hiberfil.sys が縮小範囲をふさいでいます', 'hiberfil.sys is blocking the shrink range'), T('休止状態を無効にする', 'Turn off hibernation'), { kind: 'hibernate_off' }));
      checks.push(chk('blocker_shadow', 'fail', T('シャドウコピー', 'Shadow copies'), T('復元ポイントが縮小範囲をふさいでいます', 'Restore points are blocking the shrink range'), T('シャドウコピーを削除する', 'Delete shadow copies'), { kind: 'shadows_delete', volume: p.volume?.path ?? 'D:' }));
    }
  }
  if (direction === 'extend') checks.push(chk('room', 'ok', T('空き領域', 'Free space'), T(`直後に ${(Math.max(0, freeAfter) / MiB).toFixed(0)} MiB の空き`, `${(Math.max(0, freeAfter) / MiB).toFixed(0)} MiB free right after it`)));
  if (p.bitlocker) checks.push(chk('bitlocker', 'warn', 'BitLocker', T('暗号化されたボリュームです', 'Encrypted volume')));
  return P({
    event: 'plan', op: 'resize', disk: dn, partition, part_id: p.id, kind: p.kind, type_name: p.type_name,
    start: p.start, length: p.length, direction, new_length: newLen,
    min_length: minLen, max_length: maxLen, free_after: Math.max(0, freeAfter),
    checks, apply: false, target: tgt(d),
  });
}

function copyPlanMock({ srcDisk, partition, dstDisk, opts = {}, allowSystem }) {
  const s = disk(srcDisk), t = disk(dstDisk), p = findPart(srcDisk, partition);
  if (!s || !t || !p) return err(`copy: bad disk/partition`);
  const len = Math.ceil((opts.size ?? p.length) / MiB) * MiB;
  const fit = firstFit(t, len);
  const checks = [
    chk('source', 'ok', T('コピー元', 'Source'), `${p.type_name} ${(p.length / GiB).toFixed(1)} GiB`),
    chk('fit', fit ? 'ok' : 'fail', T('コピー先の空き', 'Free space on the target'), fit ? T(`先頭 ${(fit.length / MiB).toFixed(0)} MiB の空き領域`, `First free extent (${(fit.length / MiB).toFixed(0)} MiB)`) : T('収まる空き領域がありません', 'No free space large enough')),
    chk('slot', 'ok', T('スロット', 'Slot'), T('GPT エントリに空きがあります', 'A GPT entry is free')),
  ];
  return P({
    event: 'plan', op: 'copy', src_disk: srcDisk, src_partition: partition, src_part_id: p.id,
    kind: p.kind, type_guid: p.type_guid, type_name: p.type_name,
    src_start: p.start, src_length: p.length,
    disk: dstDisk, partition: (t.partitions ?? []).length + 1, part_id: 'E5F60000-0000-4000-8000-0000000000C2',
    start: fit?.start ?? null, length: len, requested: opts.size ?? null, offset_fixed: false,
    letter: opts.letter ?? 'none', vss: !opts.no_vss, verify: !opts.no_verify,
    method: p.volume?.fs === 'NTFS' ? 'VSS snapshot' : 'raw copy',
    method_kind: p.volume?.fs === 'NTFS' ? 'vss' : 'raw',
    copy_bytes: p.volume ? p.volume.capacity - p.volume.free : p.length,
    left_out: [], checks, apply: false, source: tgt(s), target: tgt(t),
  });
}

function convertPlanMock({ disk: dn, to }) {
  const d = disk(dn);
  if (!d) return err(`disk ${dn} not found`);
  if (d.system) return err(`disk ${dn} holds the running Windows: it cannot be converted`);
  const from = d.style;
  const checks = [chk('style', from === 'mbr' || from === 'gpt' ? 'ok' : 'fail', T('パーティション形式', 'Partition style'), from)];
  if (from === to) checks.push(chk('already', 'warn', T('変換不要', 'No conversion needed'), T(`すでに ${to.toUpperCase()} です`, `Already ${to.toUpperCase()}`)));
  const parts = (d.partitions ?? []).map((p, i) => ({
    number: p.number, start: p.start, length: p.length,
    mbr_type: to === 'mbr' ? 7 : (p.kind === 'basic' ? 7 : 0), kind: p.kind,
    type_guid: p.type_guid ?? 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7',
    logical: from === 'mbr' && i > 3, boot: false,
  }));
  return P({
    event: 'plan', op: 'convert', disk: dn, from, to, already: from === to,
    disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789', signature: 2882191156,
    parts, dropped: [], checks, apply: false, target: tgt(d),
  });
}

function wipePlanMock({ disk: dn, partition, opts = {}, allowSystem }) {
  const d = disk(dn);
  if (!d) return err(`disk ${dn} not found`);
  const p = partition != null ? findPart(dn, partition) : null;
  if (partition != null && !p) return err(`partition ${partition} not found on disk ${dn}`);
  const checks = p ? protectChecks(d, p, 'wipe') : [
    chk('windows', d.system ? 'fail' : 'ok', 'Windows', d.system ? T('実行中の Windows があるディスクは消去できません', 'The disk of the running Windows cannot be wiped') : T('システムディスクではありません', 'Not the system disk')),
    chk('volume', 'ok', T('ボリューム', 'Volume'), T('マウント中のボリュームをロックして dismount します', 'The mounted volume is locked and dismounted')),
  ];
  return P({
    event: 'plan', op: 'wipe', disk: dn,
    ...(p ? { partition, part_id: p.id, kind: p.kind, type_name: p.type_name } : {}),
    start: p ? p.start : 0, length: p ? p.length : d.size,
    verify: !!opts.verify, trim: !!opts.trim,
    checks, apply: false, target: tgt(d),
  });
}

const CANDIDATES = [
  { n: 1, fs: 'ntfs', start: 17825792, length: 734003200, label: 'DATA', via_backup: false, confidence: 'high', notes: ['backup boot sector', '$MFT', '$MFTMirr'] },
  { n: 2, fs: 'exfat', start: 107480088576, length: 32212254720, label: null, via_backup: true, confidence: 'low', notes: ['backup boot sector only'] },
];

function recoverPlanMock({ disk: dn, deep, pick }) {
  const d = disk(dn);
  if (!d) return err(`disk ${dn} not found`);
  const c = CANDIDATES.find((x) => x.n === pick);
  if (!c) return err(`candidate ${pick} not found`);
  return P({
    event: 'plan', op: 'recover', disk: dn, pick, candidate: c,
    partition: (d.partitions ?? []).length + 1, kind: 'basic',
    part_id: 'E5F60000-0000-4000-8000-0000000000C3',
    checks: [
      chk('fit', 'ok', T('範囲', 'Range'), T('使用可能領域の内側でセクタ整列しています', 'Inside the usable area and sector aligned')),
      chk('overlap', 'ok', T('重なり', 'Overlap'), T('既存パーティションと重なりません', 'Does not overlap existing partitions')),
      chk('slot', 'ok', T('スロット', 'Slot'), T('GPT エントリに空きがあります', 'A GPT entry is free')),
    ],
    apply: false, target: tgt(d),
  });
}

// `partmove media` plan: the same four-file tree the CLI reports, the
// destination's free space, and the refusals the CLI emits after the plan
// (kept in `blocked`, like a failed-check plan). `#…:nooscdimg` pretends the
// ADK is absent; `#…:media-exists` pretends a tree is already on the target.
function mediaPlanMock({ dest, overwrite }) {
  const oscdimg = window.__MOCK_NOOSCDIMG__ ? null : 'C:\\Program Files (x86)\\Windows Kits\\10\\Assessment and Deployment Kit\\Deployment Tools\\amd64\\Oscdimg\\oscdimg.exe';
  const files = [
    { path: 'EFI\\Boot\\bootx64.efi', bytes: 1740808, src: 'C:\\Windows\\Boot\\EFI\\bootmgfw.efi' },
    { path: 'boot\\boot.sdi', bytes: 3170304, src: 'C:\\Windows\\Boot\\DVD\\EFI\\boot.sdi' },
    { path: 'sources\\boot.wim', bytes: 592000000, src: 'C:\\Windows\\System32\\Recovery\\Winre.wim (staged)' },
    { path: 'EFI\\Microsoft\\Boot\\BCD', bytes: 0, src: 'generated (bcdedit /createstore)' },
  ];
  const bytes = files.reduce((a, f) => a + f.bytes, 0);
  let blocked = null, target = 'E:\\', disk_ = disk(2), free = 0;
  if (dest?.kind === 'volume') {
    const letter = (dest.letter ?? '').toUpperCase();
    const found = DISKS.disks.flatMap((d) => (d.partitions ?? []).map((p) => ({ d, p }))).find(({ p }) => (p.volume?.letters ?? []).includes(letter));
    if (!found) return err(`no volume mounted at ${letter}`);
    disk_ = found.d; free = found.p.volume?.free ?? 0; target = `${letter}\\`;
    if (found.d.system) blocked = `volume ${letter} is on the disk that holds the running Windows`;
    else if (found.p.volume?.fs !== 'FAT32') blocked = `volume ${letter} is ${found.p.volume?.fs ?? '?'}, not FAT32`;
  } else if (dest?.kind === 'dir') {
    target = dest.dir; disk_ = disk(3); free = 60000000000;
  } else if (dest?.kind === 'iso') {
    target = dest.file; disk_ = disk(3); free = 60000000000;
    if (!oscdimg) blocked = "--iso needs the ADK's oscdimg.exe: not found in the ADK Deployment Tools dir or on PATH";
  } else {
    return err('no destination given');
  }
  if (window.__MOCK_MEDIA_EXISTS__ && !overwrite && !blocked) {
    blocked = `${target}: files already exist (use --overwrite to replace them)`;
  }
  return P({
    event: 'plan', op: 'media', dest: dest.kind === 'iso' ? 'iso' : dest.kind, target,
    wim_source: 'C:\\Windows\\System32\\Recovery\\Winre.wim', wim_bytes: 587202560,
    files, bytes, free,
    iso: dest.kind === 'iso' ? dest.file : undefined,
    oscdimg: dest.kind === 'iso' ? oscdimg : undefined,
    target_disk: { number: disk_.number, model: disk_.model, serial: disk_.serial, size: disk_.size, bus: disk_.bus },
    apply: false,
    ...(blocked ? { blocked } : {}),
  });
}

function propPlanMock({ disk: dn, partition, op }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return err(`partition ${partition} not found on disk ${dn}`);
  const base = { event: 'plan', op: op.op, disk: dn, partition, part_id: p.id, changed: true, apply: false, target: tgt(d) };
  if (d.style !== 'gpt' && (op.op === 'letter' || op.op === 'label')) return err(`disk ${dn} is an MBR disk: MBR disks are not supported (GPT only)`);
  if (op.op === 'letter') return P({ ...base, action: op.set ? 'set' : 'remove', letter: op.set ?? undefined, letters_before: p.volume?.letters ?? [], volume: p.volume?.path });
  if (op.op === 'label') return P({ ...base, old_label: p.volume?.label ?? '', label: op.label ?? '', fs: p.volume?.fs, volume: p.volume?.path });
  if (op.op === 'set_type') return P({ ...base, old_type: p.type_guid, type_guid: op.ty });
  return P({ ...base, old_attrs: p.attrs, attrs: { hidden: op.hidden, read_only: op.read_only, no_automount: op.no_automount } });
}

// ---------- split / merge (#17) ---------------------------------------------

// The root folders every mock volume shows, with a share of the volume's used
// space and a file count; Projects holds files the scan refuses.
const ROOT_DIRS = [
  { name: 'Documents', share: 0.05, files: 8412 },
  { name: 'Music', share: 0.14, files: 5120 },
  { name: 'Photos', share: 0.24, files: 23904 },
  { name: 'Projects', share: 0.08, files: 61377 },
  { name: 'Videos', share: 0.45, files: 312 },
];
const SM_NEW_ID = 'E5F60000-0000-4000-8000-0000000000C4';
const usedOf = (p) => (p.volume ? p.volume.capacity - (p.volume.free ?? 0) : 0);
const dirBytes = (p, r) => Math.round((usedOf(p) * r.share) / 4096) * 4096;
const wrap = (x) => (typeof x === 'string' ? err(x) : P(x));

function rootDirsMock({ letter }) {
  const l = `${String(letter ?? '').replace(/[:\\]+$/, '').toUpperCase()}:`;
  const found = DISKS.disks.some((d) => (d.partitions ?? []).some((p) => (p.volume?.letters ?? []).includes(l)));
  if (!found) return err(`could not read ${l}\\: The system cannot find the path specified. (os error 3)`);
  return P({ root: `${l}\\`, dirs: ROOT_DIRS.map((r) => ({ name: r.name })) });
}

// splitmerge::new_size: files at 4 KiB clusters + a 1 KiB MFT record each, 64 MiB
// of metadata, then 10% (at least 1 GiB) headroom
function smNewSize(files, bytes) {
  const need = bytes + files * (4096 + 1024) + 64 * MiB;
  return Math.ceil((need + Math.max(Math.floor(need / 10), GiB)) / MiB) * MiB;
}
function firstFreeLetter() {
  const used = new Set(DISKS.disks.flatMap((d) => (d.partitions ?? []).flatMap((p) => p.volume?.letters ?? [])));
  return 'DEFGHIJKLMNOPQRSTUVWXYZ'.split('').map((c) => `${c}:`).find((c) => !used.has(c)) ?? null;
}
function fsCheck(id, p) {
  return p.volume?.fs === 'NTFS'
    ? chk(id, 'ok', T('ファイルシステム', 'File system'), `#${p.number}: NTFS`)
    : chk(id, 'fail', T('ファイルシステム', 'File system'), T(`#${p.number} は ${p.volume?.fs ?? 'RAW'} です`, `#${p.number} is ${p.volume?.fs ?? 'RAW'}`), T('NTFS のパーティションだけを分割・結合できます', 'only NTFS partitions can be split or merged'));
}
function kindCheck(id, p) {
  return p.kind === 'basic'
    ? chk(id, 'ok', T('種類', 'Kind'), `#${p.number}: basic data`)
    : chk(id, 'fail', T('種類', 'Kind'), T(`#${p.number} はデータ パーティションではありません`, `#${p.number} is not a basic data partition`), T('NTFS のデータ パーティションを指定してください', 'pick an NTFS data partition'));
}
function filesCheck(problems) {
  if (!problems.length) return chk('files', 'ok', T('移すファイル', 'Files to move'), T('すべて移せます', 'all can be moved'));
  const head = problems.slice(0, 5).map((x) => `${x.path} (${x.why})`).join('; ');
  return chk('files', 'fail', T('移すファイル', 'Files to move'), T(`移せないファイルが ${problems.length} 個あります: ${head}`, `${problems.length} files cannot be moved: ${head}`),
    T('使用中のファイルは閉じてください。暗号化 (EFS)・ハードリンク・クラウドなどの特殊なファイルは、先に別の場所へ移してください', 'close files that are in use; move special files (EFS-encrypted, hard links, cloud placeholders) elsewhere first'));
}
function blockedBy(checks) {
  const failed = checks.find((c) => c.status === 'fail');
  return failed ? { blocked: `pre-check failed: ${failed.name} — ${failed.detail}` } : {};
}

function splitPlanSync({ disk: dn, partition, opts = {} }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return `partition ${partition} not found`;
  const dirs = opts.dirs ?? [];
  for (const x of dirs) if (!ROOT_DIRS.some((r) => r.name === x)) return `${x}: not a folder on partition #${partition}`;
  const picked = ROOT_DIRS.filter((r) => dirs.includes(r.name));
  const files = picked.reduce((a, r) => a + r.files, 0);
  const bytes = picked.reduce((a, r) => a + dirBytes(p, r), 0);
  const vol = p.volume?.path ?? '\\\\?\\Volume{?}\\';
  const problems = dirs.includes('Projects') ? [
    { path: `${vol}Projects\\build\\app.lock`, why: 'open in another process' },
    { path: `${vol}Projects\\Shared\\Q3 report.xlsx`, why: 'reparse point with tag 0x9000601a (not a symlink or junction)' },
  ] : [];
  const checks = [fsCheck('fs', p), filesCheck(problems), kindCheck('kind', p)];
  checks.push(picked.length
    ? chk('folders', 'ok', T('フォルダ', 'Folders'), T(`${files} 個のファイル、${Math.ceil(bytes / MiB)} MiB`, `${files} files, ${Math.ceil(bytes / MiB)} MiB`))
    : chk('folders', 'fail', T('フォルダ', 'Folders'), T('移すフォルダがありません', 'no folder to move')));
  const steps = [];
  const qNeed = Math.max(smNewSize(files, bytes), 64 * MiB);
  if (qNeed >= p.length) {
    checks.push(chk('size', 'fail', T('サイズ', 'Size'), T(`新しいパーティションに ${qNeed / MiB} MiB 必要ですが、#${partition} 全体が ${Math.floor(p.length / MiB)} MiB です`, `the new partition needs ${qNeed / MiB} MiB but all of #${partition} is ${Math.floor(p.length / MiB)} MiB`)));
  } else {
    const newLen = Math.floor((p.length - qNeed) / MiB) * MiB;
    const qStart = p.start + newLen;
    const minLen = Math.ceil(usedOf(p) / MiB) * MiB;
    checks.push(newLen >= minLen
      ? chk('shrink', 'ok', T('縮小できる量', 'Shrinkable space'), `#${partition}: ${Math.floor(p.length / MiB)} MiB -> ${newLen / MiB} MiB`)
      : chk('shrink', 'fail', T('縮小できる量', 'Shrinkable space'), T(`#${partition} は ${minLen / MiB} MiB までしか縮小できませんが、${newLen / MiB} MiB まで縮める必要があります`, `#${partition} can only shrink to ${minLen / MiB} MiB, it would have to shrink to ${newLen / MiB} MiB`), T(`移すフォルダを減らすか、#${partition} の空きを増やしてください`, `pick fewer folders or free up space on #${partition}`)));
    const letter = opts.noLetter ? null : opts.letter ? `${opts.letter.replace(/:$/, '').toUpperCase()}:` : firstFreeLetter();
    steps.push({ n: 1, kind: 'resize', partition, part_id: p.id, new_length: newLen });
    steps.push({ n: 2, kind: 'create', partition: null, part_id: SM_NEW_ID, start: qStart, length: p.start + p.length - qStart, label: opts.label || dirs[0] || '', letter });
    for (const r of picked) steps.push({ n: steps.length + 1, kind: 'move', partition, part_id: p.id, src: r.name, to_partition: null, to_part_id: SM_NEW_ID, dst: r.name });
  }
  return { event: 'plan', op: 'split', disk: dn, steps, checks, files, bytes, problems, target: tgt(d), apply: false, ...blockedBy(checks) };
}

function mergePlanSync({ disk: dn, a, b }) {
  const d = disk(dn), pa = findPart(dn, a), pb = findPart(dn, b);
  if (!d || !pa || !pb) return `partition ${!pa ? a : b} not found`;
  const checks = [...protectChecks(d, pb, 'delete'), fsCheck('fs_a', pa), fsCheck('fs_b', pb)];
  const files = 48211, bytes = usedOf(pb);
  checks.push(filesCheck([]));
  const label = (pb.volume?.label ?? '').trim();
  const folder = label ? `_merged_${label.replace(/[<>:"/\\|?*]/g, '_')}` : `_merged_${b}`;
  checks.push(chk('folder', 'ok', T('移し先', 'Destination'), T(`#${a} の \\${folder}`, `\\${folder} on #${a}`)));
  checks.push(kindCheck('kind_a', pa), kindCheck('kind_b', pb));
  const between = (d.partitions ?? []).filter((q) => q.start >= pa.start + pa.length && q.start < pb.start);
  if (pb.start < pa.start + pa.length) checks.push(chk('order', 'fail', T('並び', 'Order'), T(`#${b} は #${a} より前にあります`, `#${b} comes before #${a} on the disk`)));
  else if (between.length) checks.push(chk('order', 'fail', T('並び', 'Order'), T(`#${a} と #${b} の間に ${between.map((q) => `#${q.number}`).join(', ')} があります`, `${between.map((q) => `#${q.number}`).join(', ')} lies between #${a} and #${b}`)));
  else checks.push(chk('order', 'ok', T('並び', 'Order'), T(`#${b} は #${a} のすぐ後ろ`, `#${b} follows #${a}`)));
  const need = bytes + files * (4096 + 1024), aFree = pa.volume?.free ?? 0;
  checks.push(need > aFree
    ? chk('space', 'fail', T('A の空き', 'Free space on A'), T(`#${b} のファイルに約 ${Math.ceil(need / MiB)} MiB 必要ですが、#${a} の空きは ${Math.floor(aFree / MiB)} MiB です`, `#${b}'s files need about ${Math.ceil(need / MiB)} MiB but #${a} has ${Math.floor(aFree / MiB)} MiB free`))
    : chk('space', 'ok', T('A の空き', 'Free space on A'), T(`${Math.ceil(need / MiB)} MiB 必要 / 空き ${Math.floor(aFree / MiB)} MiB`, `${Math.ceil(need / MiB)} MiB needed / ${Math.floor(aFree / MiB)} MiB free`)));
  const newLen = Math.floor((pb.start + pb.length - pa.start) / MiB) * MiB;
  const steps = [
    { n: 1, kind: 'move', partition: b, part_id: pb.id, src: '', to_partition: a, to_part_id: pa.id, dst: folder },
    { n: 2, kind: 'delete', partition: b, part_id: pb.id },
    { n: 3, kind: 'resize', partition: a, part_id: pa.id, new_length: newLen },
  ];
  return { event: 'plan', op: 'merge', disk: dn, steps, checks, files, bytes, problems: [], target: tgt(d), apply: false, ...blockedBy(checks) };
}

// the apply stream: a `step` start per step, file progress inside each move
// (`resumeDone` steps are skipped, as `partmove resume` does)
function smEvents(plan, resumeDone = 0, cut = null) {
  const evs = [{ event: 'plan', ...plan, apply: true }];
  const of = plan.steps.length;
  const d = disk(plan.disk);
  for (const s of plan.steps) {
    if (s.n <= resumeDone) continue;
    evs.push({ event: 'step', n: s.n, of, kind: s.kind, state: 'start' });
    if (s.kind !== 'move') continue;
    const r = ROOT_DIRS.find((x) => x.name === s.src);
    const src = findPart(plan.disk, s.partition) ?? (d?.partitions ?? [])[0];
    const total = r ? dirBytes(src, r) : plan.bytes || 180 * GiB;
    const ft = r ? r.files : plan.files || 48211;
    for (let i = 0; i <= 4; i++) {
      evs.push({ event: 'progress', step: s.n, files: Math.round((ft * i) / 4), files_total: ft, done: Math.round((total * i) / 4), total, rate: 410 * MiB });
      if (cut && cut.step === s.n && cut.i === i) return evs;
    }
  }
  evs.push({ event: 'done', seconds: 734 });
  return evs;
}

// what `partmove resume` reports for a split/merge journal: the steps, nothing measured
function smResumePlan(j) {
  return { event: 'plan', op: j.kind, disk: j.disk, steps: j.steps, checks: [], files: 0, bytes: 0, problems: [], target: tgt(disk(j.disk)), apply: true, resume: true, done_steps: j.done_steps };
}

function smRun(kind, plan) {
  if (plan.blocked) return err(plan.blocked);
  setJournal({ version: 1, exists: true, kind, disk: plan.disk, disk_guid: 'C0DE5A11-0005-4005-8005-000000000005', done_steps: 0, total_steps: plan.steps.length, steps: plan.steps });
  simulate(kind, smEvents(plan), 12000);
  at(12600, () => setJournal({ version: 1, exists: false }));
  return P(null);
}

// ---------- check / fsconvert / recluster (#83, #82, #84) ----------

function checkPlanSync({ disk: dn, partition, opts = {} }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return `partition ${partition} not found`;
  if (d.style !== 'gpt') return `disk ${dn} is an MBR disk: MBR disks are not supported (GPT only)`;
  const ntfs = p.volume?.fs === 'NTFS';
  const letter = p.volume?.letters?.[0];
  const checks = [];
  if (!opts.surface) {
    checks.push(chk('volume', p.volume ? 'ok' : 'fail', T('ボリューム', 'Volume'), p.volume ? `${letter ?? '(no letter)'}` : T('chkdsk の対象ボリュームがありません', 'no volume for chkdsk to run on')));
    checks.push(chk('fs', ntfs ? 'ok' : 'fail', T('ファイルシステム', 'File system'), p.volume?.fs ?? T('なし', 'none'), ntfs ? '' : T('chkdsk は NTFS だけを対象にします', 'chkdsk targets NTFS only')));
    checks.push(chk('letter', letter ? 'ok' : 'fail', T('ドライブ文字', 'Drive letter'), letter ?? T('なし', 'none'), letter ? '' : T('chkdsk にはドライブ文字が必要です', 'chkdsk needs a drive letter')));
  } else {
    checks.push(chk('surface', 'ok', T('サーフェステスト', 'Surface test'), T(`#${partition} の全 ${Math.floor(p.length / MiB)} MiB を読みます`, `Reads all ${Math.floor(p.length / MiB)} MiB of #${partition}`)));
  }
  if (d.system && (p.volume?.letters ?? []).includes('C:')) {
    checks.push(chk('windows', opts.repair ? 'fail' : 'warn', 'Windows', opts.repair ? T('実行中の Windows は修復できません (起動時実行が必要です)', 'the running Windows cannot be repaired (a boot-time run is needed)') : T('実行中の Windows は読み取り検査のみです', 'the running Windows can only be inspected read-only')));
  }
  return { event: 'plan', op: 'check', disk: dn, partition, part_id: p.id, kind: p.kind, type_name: p.type_name, start: p.start, length: p.length, volume: p.volume ? (letter ?? p.volume.path) : null, fs: p.volume?.fs ?? null, surface: !!opts.surface, repair: !!opts.repair, checks, apply: !!opts.repair && false, target: tgt(d), ...blockedBy(checks) };
}
function checkPlanMock(a) {
  const plan = checkPlanSync(a);
  return typeof plan === 'string' ? err(plan) : P(plan);
}

// shared stage -> format -> restore step stream for fsconvert(fat32)/recluster
function fsStepEvents(plan, perStepMs = 7000) {
  const evs = [];
  const of = plan.steps.length;
  const ft = plan.files || 48211, total = plan.bytes || 180 * GiB;
  for (const s of plan.steps) {
    evs.push({ event: 'step', n: s.n, of, kind: s.kind, state: 'start' });
    if (s.kind === 'stage' || s.kind === 'restore') {
      for (let i = 0; i <= 3; i++) evs.push({ event: 'progress', step: s.n, files: Math.round((ft * i) / 3), files_total: ft, done: Math.round((total * i) / 3), total, rate: 380 * MiB });
    } else {
      for (let i = 0; i <= 2; i++) evs.push({ event: 'progress', phase: 'format', done: i * 50, total: 100 });
    }
    evs.push({ event: 'step', n: s.n, of, kind: s.kind, state: 'done' });
  }
  return evs;
}

function fcPlanSync({ disk: dn, partition, opts = {} }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return `partition ${partition} not found`;
  const fs = p.volume?.fs;
  const letter = p.volume?.letters?.[0];
  const checks = [fsCheck('fs', p), kindCheck('kind', p)];
  if (!letter) checks.push(chk('letter', 'fail', T('ドライブ文字', 'Drive letter'), T('なし', 'none'), T('変換にはドライブ文字が必要です', 'conversion needs a drive letter')));
  const used = p.volume ? p.volume.capacity - p.volume.free : Math.round(p.length * 0.6);
  if (opts.to === 'fat32') {
    if (fs !== 'NTFS') checks.push(chk('src', 'fail', T('変換元', 'Source'), fs ?? T('なし', 'none'), T('FAT32 への変換は NTFS からだけです', 'conversion to FAT32 is from NTFS only')));
    if (p.length > 32 * GiB) checks.push(chk('size', 'fail', T('サイズ', 'Size'), `${Math.floor(p.length / GiB)} GiB`, T('FAT32 は 32 GiB までです', 'FAT32 supports up to 32 GiB')));
    if (!(opts.stage ?? '').trim()) checks.push(chk('stage', 'fail', T('退避フォルダ', 'Stage folder'), T('未指定', 'not set'), T('別の NTFS ボリューム上のフォルダを指定してください', 'pick a folder on another NTFS volume')));
    const losses = opts.acceptLoss
      ? [{ path: 'Photos\\raw\\img001.EFS', kind: 'efs' }, { path: 'Links\\photo-lnk', kind: 'hardlink' }]
      : [];
    const steps = [
      { n: 1, kind: 'stage', partition, part_id: p.id },
      { n: 2, kind: 'format', partition, part_id: p.id, fs: 'FAT32', label: p.volume?.label ?? '' },
      { n: 3, kind: 'restore', partition, part_id: p.id },
    ];
    checks.push(opts.acceptLoss ? chk('loss', 'warn', T('失われる属性', 'Lost attributes'), T(`${losses.length} 項目の属性が失われます`, `attributes of ${losses.length} items are dropped`)) : chk('loss', 'ok', T('失われる属性', 'Lost attributes'), T('なし', 'none')));
    return { event: 'plan', op: 'fsconvert', to: 'fat32', disk: dn, partition, stage: opts.stage, steps, checks, files: 48211, bytes: used, losses, problems: [], accept_loss: !!opts.acceptLoss, target: tgt(d), apply: false, ...blockedBy(checks) };
  }
  if (fs === 'NTFS') checks.push(chk('src', 'warn', T('変換元', 'Source'), 'NTFS', T('すでに NTFS です', 'already NTFS')));
  else checks.push(chk('src', ['FAT', 'FAT32'].includes(fs) ? 'ok' : 'fail', T('変換元', 'Source'), fs ?? T('なし', 'none'), ['FAT', 'FAT32'].includes(fs) ? '' : T('FAT/FAT32 からのみ変換できます', 'conversion is from FAT/FAT32 only')));
  const need = Math.round(used * 0.01 + 50 * MiB);
  return { event: 'plan', op: 'fsconvert', to: 'ntfs', disk: dn, partition, part_id: p.id, kind: p.kind, type_name: p.type_name, start: p.start, length: p.length, volume: letter ?? null, fs: fs ?? null, used_bytes: used, free_bytes: p.volume?.free ?? null, need_bytes: need, checks, apply: false, target: tgt(d), ...blockedBy(checks) };
}
function fcPlanMock(a) {
  const plan = fcPlanSync(a);
  return typeof plan === 'string' ? err(plan) : P(plan);
}

function rcPlanSync({ disk: dn, partition, cluster, stage }) {
  const d = disk(dn), p = findPart(dn, partition);
  if (!d || !p) return `partition ${partition} not found`;
  const checks = [fsCheck('fs', p), kindCheck('kind', p)];
  if (!(p.volume?.letters ?? []).length) checks.push(chk('letter', 'fail', T('ドライブ文字', 'Drive letter'), T('なし', 'none'), T('ドライブ文字が必要です', 'a drive letter is needed')));
  const cur = 4096;
  checks.push(chk('cluster', cluster !== cur ? 'ok' : 'warn', T('クラスタサイズ', 'Cluster size'), `${cur / 1024} KiB -> ${(cluster ?? 0) / 1024} KiB`, cluster === cur ? T('すでにそのサイズです', 'already that size') : ''));
  if (!(stage ?? '').trim()) checks.push(chk('stage', 'fail', T('退避フォルダ', 'Stage folder'), T('未指定', 'not set'), T('別の NTFS ボリューム上のフォルダを指定してください', 'pick a folder on another NTFS volume')));
  const used = p.volume ? p.volume.capacity - p.volume.free : Math.round(p.length * 0.6);
  const steps = [
    { n: 1, kind: 'stage', partition, part_id: p.id },
    { n: 2, kind: 'format', partition, part_id: p.id, cluster, label: p.volume?.label ?? '' },
    { n: 3, kind: 'restore', partition, part_id: p.id },
  ];
  return { event: 'plan', op: 'recluster', disk: dn, partition, stage, cluster_from: cur, cluster_to: cluster, steps, checks, files: 48211, bytes: used, problems: [], target: tgt(d), apply: false, ...blockedBy(checks) };
}
function rcPlanMock(a) {
  const plan = rcPlanSync(a);
  return typeof plan === 'string' ? err(plan) : P(plan);
}

// ---------- backup / restore / image-info (#85) ----------
// Flags for the refusal paths: __MOCK_BKREFUSE__ (backup plan refuses),
// __MOCK_IMGBAD__ (image-info finds a broken chain), __MOCK_RSTCHAIN__
// (restore's chain check fails inside an otherwise-good plan).

const IMG_DIR = 'D:\\images';

// free extents between usable_start/usable_end for the --new restore target
function freeSegs(d) {
  const parts = [...(d?.partitions ?? [])].sort((x, y) => x.start - y.start);
  const out = [];
  let cur = d?.usable_start ?? 0;
  for (const p of parts) {
    if (p.start > cur) out.push({ start: cur, length: p.start - cur });
    cur = Math.max(cur, p.start + p.length);
  }
  const end = d?.usable_end ?? 0;
  if (end > cur) out.push({ start: cur, length: end - cur });
  return out;
}

function imgMember(name, kind, n, file_len, used, num, verify) {
  const m = {
    file: `${IMG_DIR}\\${name}`, kind, image_version: 2, compressed: kind !== 'full',
    sector_size: 512, bps: 512, cluster: 4096, total_sectors: 10485760,
    disk_guid: 'C0DE5A11-0005-4005-8005-000000000005', part_guid: 'C0DE5A11-0055-4005-8005-000000000005',
    type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7',
    type_name: 'data', part_length: 5 * GiB, data_bytes: file_len - 4096,
    extents: 40 + n, file_len,
    // every v2 member carries its identity and block map; only incrementals link a base
    id: `C0DE5A11-000${n}-4005-8005-000000000005`, created: 1763000000 + n * 3600,
    block_size: 1048576, num_blocks: num, used_blocks: used,
    ...(kind === 'incremental' ? {
      base_name: n === 1 ? 'sys-full.pmimg' : `sys-i${n - 1}.pmimg`,
      base_id: `C0DE5A11-000${n - 1}-4005-8005-000000000005`,
      base_sha256: `${'ab12cd34'.repeat(7)}ab12cd${n}`,
    } : {}),
    ...(verify ? { sha256: `${'ef56'.repeat(15)}${n}`, verified: true } : {}),
  };
  return m;
}

// the source/target doc embedded in backup/restore plans: a compact disk shape —
// `parts` (not `partitions`) with number/start/length/kind/mount
function planDisk(d) {
  return {
    number: d?.number ?? 0, model: d?.model ?? 'MOCK', serial: d?.serial ?? 'MOCK',
    bus: d?.bus ?? 'SATA', size: d?.usable_end ?? 0, system: d?.system === true,
    removable: d?.removable === true, style: (d?.style ?? 'gpt').toUpperCase(),
    parts: (d?.partitions ?? []).map((p) => ({
      number: p.number, start: p.start, length: p.length, kind: p.kind === 'basic' ? 'data' : p.kind,
      mount: p.volume?.letters?.[0] ? `${p.volume.letters[0]}\\` : '',
    })),
  };
}

// ==================== scheduled backups (#85) ==============================
// The list rows cover every state the screen renders: ok, a failed run
// (including a swapped-out destination volume), never run, no task, an
// invalid definition file, and a source disk that is no longer connected.
// Field names mirror `schedule list`/`schedule_plan`/`schedule_decision` in
// docs/json-protocol.md.
const SCHED_GUID = 'D11A0000-DEAD-4000-8000-000000000099'; // a detached disk
function mockScheds() {
  return [
    {
      name: 'data', disk_guid: 'B3A5E001-0000-4000-8000-000000000000',
      part_guid: 'B3A5E001-1005-4005-8005-000000000005',
      dir: 'F:\\disk-manage-backups', dest_volume: '\\\\?\\Volume{f}\\',
      every: 'daily', at: '03:00', full_every: 7, keep_chains: 2, compress: false,
      created: 1793746703, task: true, next_run: '2026-11-05 03:00', valid: true,
      last: { state: 'ok', ended: 1793747092, backup: 'incr', file: 'data-20261104-030004-incr.pmimg', error: '' },
    },
    {
      name: 'media', disk_guid: 'F1E20000-0000-4000-8000-000000000000',
      part_guid: 'F1E20000-0002-4000-8000-0000000000CD',
      dir: 'E:\\sched', dest_volume: '\\\\?\\Volume{vol-media-e4}\\',
      every: 'weekly:mon,fri', at: '22:30', full_every: 4, keep_chains: 1, compress: true,
      created: 1793659800, task: true, next_run: '2026-11-07 22:30', valid: true,
      last: {
        state: 'error', ended: 1793826604, backup: 'none', file: '',
        // the real run-vol refusal text
        error: '--dir E:\\sched: the drive now holds volume \\\\?\\Volume{9f2c7b10-1111-4111-8111-000000000042}, not \\\\?\\Volume{vol-media-e4} that the schedule was added with; refusing to write there (remove the schedule and add it again to use this volume)',
      },
    },
    {
      name: 'archive', disk_guid: 'F1E20000-0000-4000-8000-000000000000',
      part_guid: 'F1E20000-0001-4000-8000-0000000000CC',
      dir: 'F:\\disk-manage-backups', dest_volume: '\\\\?\\Volume{f}\\',
      every: 'weekly:sun', at: '04:15', full_every: 2, keep_chains: 3, compress: false,
      created: 1793830000, task: true, next_run: '2026-11-09 04:15', valid: true,
    },
    {
      name: 'old-pc', disk_guid: '5CA11ED-0000-4000-8000-000000000000',
      part_guid: SCHED_GUID,
      dir: 'D:\\disk-manage-backups', dest_volume: '\\\\?\\Volume{vol-gone}\\',
      every: 'daily', at: '01:00', full_every: 7, keep_chains: 2, compress: false,
      created: 1793000000, task: true, next_run: '2026-11-05 01:00', valid: true,
      last: {
        state: 'error', ended: 1793259600, backup: 'none', file: '',
        error: "no partition matches the schedule's disk/partition GUIDs (5ca11ed-0000-4000-8000-000000000000 / d11a0000-dead-4000-8000-000000000099) — the drive may be detached",
      },
    },
    {
      name: 'broken', valid: false,
      error: 'bad schedule definition: missing at',
    },
    {
      name: 'notask', disk_guid: 'D11A0000-0000-4000-8000-0000000000BB',
      part_guid: 'D11A0000-0002-4000-8000-0000000000BB',
      dir: 'F:\\disk-manage-backups', dest_volume: '\\\\?\\Volume{f}\\',
      every: 'daily', at: '05:00', full_every: 7, keep_chains: 1, compress: false,
      created: 1792600000, task: false, next_run: '2026-11-05 05:00', valid: true,
      last: { state: 'ok', ended: 1793310000, backup: 'full', file: 'notask-20261102-050012-full.pmimg', error: '' },
    },
  ];
}

// `schedule add`'s dry run: a `schedule_plan` event — or the same plan with
// `blocked` when a check fails (the trailing CLI error lands there, like the
// executable-not-installed refusal).
function schedPlanMock({ disk: dnum, partition, opts = {} }) {
  const d = disk(dnum);
  const p = (d?.partitions ?? []).find((x) => x.number === partition);
  if (!d || !p) return err('no such partition');
  const name = (opts.name ?? '').trim() || `d${dnum}p${partition}`;
  const dir = (opts.dir ?? 'D:\\disk-manage-backups').replace(/[\\/]+$/, '');
  const root = dir.split(/[\\/]/)[0] ?? 'D:';
  const fat = /^[EH]:$/i.test(root); // mock FAT/exFAT volumes (E:, H:)
  const exePath = window.__MOCK_ADD_REFUSED__
    ? 'C:\\ssdtest\\partmove.exe is not under C:\\Program Files'
    : 'C:\\Program Files\\disk-manage\\partmove.exe';
  const refused = !!window.__MOCK_ADD_REFUSED__;
  const checks = [
    chk('exe', refused ? 'fail' : 'ok', 'Executable', exePath,
      refused ? 'run the installed partmove.exe (under %ProgramFiles%)' : ''),
    chk('name', 'ok', 'Name', name),
    chk('task', 'ok', 'Task', `\\disk-manage\\backup-${name}`),
    chk('dir', 'ok', 'Folder', `${dir} (created by add, changeable only by SYSTEM/Administrators)`),
    chk('dir-acl', fat ? 'warn' : 'ok', 'Folder ACLs',
      fat ? 'not supported — the image cannot get a SYSTEM/Administrators-only DACL'
          : 'supported (scheduled images get a SYSTEM/Administrators-only DACL)',
      fat ? 'prefer an NTFS destination so images cannot be read by other users' : ''),
    chk('fs', 'ok', 'Filesystem', `#${partition}: NTFS`),
    chk('dest', 'ok', 'Output file', 'the image file is on another volume'),
  ];
  const plan = {
    event: 'schedule_plan', op: 'schedule', action: 'add', name,
    task: `\\disk-manage\\backup-${name}`,
    disk_guid: `${dnum}1sk-0000-4000-8000-0000000000${dnum}0`.toUpperCase(),
    part_guid: p.id ?? 'C0DE5A11-0000-4000-8000-000000000000',
    dir, dest_volume: `\\\\?\\Volume{vol-${root.replace(':', '').toLowerCase()}}\\`,
    every: opts.every ?? 'daily', at: opts.at ?? '03:00',
    full_every: opts.full_every ?? 7, keep_chains: opts.keep_chains ?? 2,
    compress: !!opts.compress, next_run: `2026-11-05 ${opts.at ?? '03:00'}`,
    definition: `C:\\ProgramData\\disk-manage\\schedules\\${name}.txt`,
    checks, apply: false,
  };
  if (refused) plan.blocked = `pre-check failed: Executable — ${exePath}`;
  return P(plan);
}

function schedRow(name) { return mockScheds().find((r) => r.name === name); }

// `schedule run`'s dry run: the `schedule_decision` event. `data` previews an
// incremental (with its base), `notask` a full whose retention deletes the
// older chain. A pre-decision refusal (swapped destination volume, detached
// source) is a bare `error` event — the CLI never emits the decision.
function schedRunPlanMock(name) {
  const row = schedRow(name);
  if (!row) return err(`no schedule ${JSON.stringify(name)} (no definition, no task)`);
  if (row.valid === false) return err(row.error ?? 'invalid schedule definition');
  const now = '20261104-220000';
  const base = { event: 'schedule_decision', op: 'schedule', name, chains: 1, keep_chains: row.keep_chains, delete: [], apply: false };
  if (name === 'media') {
    return err(`--dir ${row.dir}: the drive now holds volume \\\\?\\Volume{9f2c7b10-1111-4111-8111-000000000042}, not \\\\?\\Volume{vol-media-e4} that the schedule was added with; refusing to write there (remove the schedule and add it again to use this volume)`);
  }
  if (name === 'old-pc') {
    return err(`no partition matches the schedule's disk/partition GUIDs (5ca11ed-0000-4000-8000-000000000000 / ${SCHED_GUID.toLowerCase()}) — the drive may be detached`);
  }
  if (name === 'data') {
    return P({
      ...base, action: 'incr', base: 'data-20261104-030004-full.pmimg',
      output: `${row.dir}\\data-${now}-incr.pmimg`, chains: 1,
    });
  }
  // notask / archive: a new chain — keep_chains 1 previews the retention list
  return P({
    ...base, action: 'full', output: `${row.dir}\\${name}-${now}-full.pmimg`,
    chains: 2, keep_chains: 1,
    delete: [`${name}-20261102-050012-full.pmimg`, `${name}-20261103-050009-incr.pmimg`],
  });
}

function schedRemovePlanMock(name) {
  const row = schedRow(name);
  if (!row) return err(`no schedule ${JSON.stringify(name)} (no definition, no task)`);
  return P({
    event: 'schedule_decision', op: 'schedule', action: 'remove', name,
    base: null,
    output: `C:\\ProgramData\\disk-manage\\schedules\\${name}.txt`,
    chains: 0, keep_chains: 0, delete: [], apply: false,
  });
}

function imageDocMock(a) {
  if (window.__MOCK_IMGBAD__) return err(T('チェーンが壊れています: sys-i1.pmimg の SHA-256 が一致しません', 'the chain is broken: sys-i1.pmimg SHA-256 mismatch'));
  const incr = /i2|incr/i.test(a.image ?? '');
  const v = !!a.verify;
  const chain = incr
    ? [imgMember('sys-full.pmimg', 'full', 0, 255853572, 2816, 5120, v), imgMember('sys-i1.pmimg', 'incremental', 1, 80790692, 77, 5120, v), imgMember('sys-i2.pmimg', 'incremental', 2, 44302141, 43, 5120, v)]
    : [imgMember(a.image?.split(/[\\/]/).pop() ?? 'sys-full.pmimg', 'full', 0, 255853572, 2816, 5120, v)];
  const tip = chain[chain.length - 1];
  return P({
    version: 1, file: tip.file, kind: tip.kind, image_version: tip.image_version, compressed: tip.compressed,
    sector_size: tip.sector_size, bps: tip.bps, cluster: tip.cluster, total_sectors: tip.total_sectors,
    disk_guid: tip.disk_guid, part_guid: tip.part_guid, type_guid: 'EBD0A0A2-B9E5-4433-87C0-68B6B72699C7',
    type_name: tip.type_name, part_length: tip.part_length, data_bytes: tip.data_bytes,
    extents: tip.extents, file_len: tip.file_len, chain,
    ...(v ? { sha256: tip.sha256, verified: true, verify_seconds: 3 } : {}),
  });
}

function backupPlanMock({ disk: dnum, partition, opts = {} }) {
  const d = disk(dnum);
  const p = (d?.partitions ?? []).find((x) => x.number === partition);
  if (!d || !p) return err('no such partition');
  const used = Math.round(p.length * 0.55);
  const refuse = window.__MOCK_BKREFUSE__ && opts.base;
  const checks = [
    chk('fs', 'ok', T('ファイルシステム', 'File system'), `#${partition}: NTFS`),
    chk('dest', 'ok', T('出力先', 'Destination'), T('別のボリューム上のファイルです', 'a file on another volume')),
    chk('space', 'ok', T('出力先の空き', 'Destination free space'), T(`空き ${fmtMiBLocal(300 * GiB)} (見積 ${fmtMiBLocal(used)})`, `free ${fmtMiBLocal(300 * GiB)} (est ${fmtMiBLocal(used)})`)),
    ...(opts.base
      ? [chk('base', refuse ? 'fail' : 'ok', T('ベースイメージ', 'Base image'),
          refuse ? T('別のパーティションかジオメトリが違います', 'a different partition or geometry')
                 : T('全量 — 5120 ブロック', 'full — 5120 blocks'),
          refuse ? T('同じパーティションの既存イメージを --base に指定してください', 'use an existing image of the same partition for --base') : '')]
      : []),
  ];
  const plan = {
    event: 'plan', op: 'backup', disk: dnum, partition, part_id: p.id ?? 'C0DE5A11-0000-4000-8000-000000000000', type_name: 'data',
    start: p.start, length: p.length, file: opts.to ?? '', compress: !!opts.compress,
    est_bytes: Math.round(used * (opts.compress ? 0.55 : 1)), used_bytes: used, method: 'NTFS via VSS, allocated clusters',
    left_out: [], checks, apply: false, base: opts.base ?? null,
    source: planDisk(d),
  };
  // a refused plan still reaches the GUI: the failed check is in `checks` and the
  // trailing error lands in `blocked`
  if (refuse) plan.blocked = `pre-check failed: ${T('ベースイメージ — 別のパーティションかジオメトリが違います', 'Base image — a different partition or geometry')}`;
  return P(plan);
}

function restorePlanMock({ image, disk: dnum, opts = {} }) {
  const d = disk(dnum);
  if (!d) return err('no such disk');
  const incr = /i2|incr/i.test(image ?? '');
  const len = 5 * GiB;
  const partMode = opts.partition != null;
  const tp = partMode ? (d.partitions ?? []).find((x) => x.number === opts.partition) : null;
  const seg = freeSegs(d).sort((x, y) => y.length - x.length)[0];
  const chainBad = incr && window.__MOCK_RSTCHAIN__;
  const checks = [
    chk('target', 'ok', T('復元先', 'Destination'), partMode ? `#${opts.partition} (${fmtMiBLocal(tp?.length ?? len)})` : `${fmtMiBLocal(len)} in free space`),
    chk('guids', 'ok', 'GUID', opts.keepGuids ? 'kept from the image' : 'fresh'),
    ...(incr ? [chk('chain', chainBad ? 'fail' : 'ok', T('イメージチェーン', 'Image chain'),
      chainBad ? T('sys-i1.pmimg の SHA-256 が一致しません', 'sys-i1.pmimg SHA-256 mismatch') : T('3 イメージ (最古 D:\\images\\sys-full.pmimg)', '3 images (oldest D:\\images\\sys-full.pmimg)'),
      chainBad ? T('壊れたファイルを修復するか、検証の通る新しい増分からやり直してください', 'Repair the file or restart from a verifiable incremental') : '')] : []),
  ];
  const plan = {
    event: 'plan', op: 'restore', file: image ?? '', compressed: true, incremental: incr,
    image_length: len, image_bytes: len / 2, src_disk_guid: 'C0DE5A11-0005-4005-8005-000000000005', src_part_id: 'C0DE5A11-0055-4005-8005-000000000005',
    type_name: 'data', disk: dnum, mode: partMode ? 'part' : 'new',
    partition: partMode ? opts.partition : 4, part_id: 'C0DE5A11-9000-4005-8005-000000000005',
    start: partMode ? tp?.start : seg?.start, length: opts.size ?? len, keep_guids: !!opts.keepGuids,
    ntfs: true, grow_fs: (opts.size ?? len) > len, checks, apply: false,
    target: planDisk(d),
  };
  if (chainBad) plan.blocked = `pre-check failed: ${T('イメージチェーン — sys-i1.pmimg の SHA-256 が一致しません', 'Image chain — sys-i1.pmimg SHA-256 mismatch')}`;
  return P(plan);
}

function backupRunMock({ disk: dnum, partition, opts = {} }) {
  return backupPlanMock({ disk: dnum, partition, opts }).then((plan) => {
    const total = Math.round(plan.used_bytes);
    const evs = [{ event: 'plan', ...plan, apply: true },
      { event: 'vss', set_id: '{C0DE5A11-0000-4000-8000-0000000000AA}', volumes: 1, writers: 8, failed: 0, failed_writers: [] }];
    for (let i = 0; i <= 6; i++) {
      const done = Math.round((total * i) / 6);
      evs.push({ event: 'progress', partition, done, total, overall_done: done, overall_total: total, rate: 700 * MiB });
    }
    evs.push({ event: 'done', op: 'backup', seconds: 12, bytes: plan.est_bytes, file: plan.file });
    simulate('backup', evs, 9000);
  });
}

function restoreRunMock({ image, disk: dnum, opts = {} }) {
  return restorePlanMock({ image, disk: dnum, opts }).then((plan) => {
    if (plan.blocked) { emit('run-exit', { code: 2, stderr: plan.blocked }); return; }
    const total = plan.length;
    const evs = [{ event: 'plan', ...plan, apply: true }];
    for (let i = 0; i <= 6; i++) {
      const done = Math.round((total * i) / 6);
      evs.push({ event: 'progress', partition: 0, done, total, overall_done: done, overall_total: total, rate: 800 * MiB });
    }
    evs.push({ event: 'done', op: 'restore', seconds: 18 });
    simulate('restore', evs, 9000);
  });
}

export function invoke(cmd, a = {}) {
  if (a.runId != null) mockRunId = a.runId;
  switch (cmd) {
    case 'app_info':
      return P({
        version: '0.2.0', elevated: true, mock: true,
        journal: 'C:\\ProgramData\\disk-manage\\partmove.journal',
        logs: 'C:\\ProgramData\\disk-manage\\logs',
        cli: { partmove: '(mock)', ssdclone: '(mock)' },
      });
    // `index.html?slow` stands in for a spun-down HDD waking up (a query, not a
    // hash mod: the app starts with no hash, and that start draws the loading screen)
    case 'list_disks': return new URLSearchParams(location.search).has('slow')
      ? new Promise((r) => setTimeout(() => r(structuredClone(DISKS)), 6000))
      : P(structuredClone(DISKS));
    case 'journal_status': return P(structuredClone(journalState));
    // `#home:update` a newer release, `#home:update-fail` an unreachable manifest
    case 'check_update': {
      const mods = (location.hash.split(':')[1] ?? '').split(',');
      if (mods.includes('update-fail')) return new Promise((_, rej) => setTimeout(() => rej('HTTP 404'), 400));
      const newer = mods.some((m) => ['update', 'update-portable', 'update-updater', 'update-busy', 'update-failed'].includes(m));
      const stale = mods.includes('update-stale');
      const latest = stale && staleUpdateChecks++ ? '10.0.0' : newer || stale ? '9.9.9' : '0.2.0';
      // #home:update offers the install; update-portable / update-updater do not
      const manual = mods.includes('update-portable') ? 'portable' : mods.includes('update-updater') ? 'updater' : null;
      return new Promise((r) => setTimeout(() => r({ current: '0.2.0', latest, manifest_sha256: latest === '10.0.0' ? 'b'.repeat(64) : 'a'.repeat(64), newer: newer || stale, auto: (newer || stale) && !manual, manual }), 400));
    }
    case 'install_update': {
      const mods = (location.hash.split(':')[1] ?? '').split(',');
      if (mods.includes('update-busy')) return new Promise((_, rej) => setTimeout(() => rej('partmove.exe が実行中です (予約バックアップの可能性もあります)。終わってから更新してください'), 600));
      if (mods.includes('update-stale')) return new Promise((_, rej) => setTimeout(() => rej('UPDATE_CONFIRMATION_STALE'), 600));
      return new Promise((r) => setTimeout(() => r({ version: '9.9.9' }), 1500));
    }
    case 'update_outcome': {
      const mods = (location.hash.split(':')[1] ?? '').split(',');
      if (mods.includes('updated')) return P({ target: '0.2.0', ok: true, log: null });
      if (mods.includes('update-failed')) return P({ target: '9.9.9', ok: false, log: 'C:\\Program Files\\disk-manage\\update\\install.log' });
      return P(null);
    }
    case 'open_release': return P(null);
    case 'plan_clone': return clonePlan(a);
    case 'plan_move': return movePlan(a);
    case 'plan_alloc': return allocPlan(a);
    case 'fix_pagefile':
      if (pagefileState() !== 'configured') return err(`no pagefile is configured on ${(a.letters ?? []).join(', ')}: nothing to change (restart Windows to release the one in use)`);
      pfState = 'pending';
      return P({ version: 1, system: 'C:', active: ['D:\\pagefile.sys'], configured: ['D:\\pagefile.sys 0 0'], after: ['C:\\pagefile.sys 0 0'], applied: true, reboot_required: true });
    case 'fix_hibernation':
      if (!blockers().hiberfil) return err('hibernate: hibernation is already off');
      blockers(); blockerState.hiberfil = false;
      return P({ version: 1, system: 'C:', path: 'C:\\hiberfil.sys', exists: true, size: 8589934592, applied: true });
    case 'delete_shadows':
      if (!blockers().shadows) return err(`no shadow storage found on ${a.volume ?? '?'}`);
      blockers(); blockerState.shadows = false;
      return P({ version: 1, volumes: [{ volume: a.volume, letters: ['D:'], snapshots: 0, used: 0, allocated: 0, maximum: 0 }], applied: true, deleted: 3 });
    case 'reboot':
      // the preview cannot restart anything: pretend Windows came back up
      pfState = 'clear';
      return P(60);
    case 'reboot_preos':
      // never restarts: the preview just reports the delay (the queued banner
      // stays — a real reboot would have run the queue)
      return P(10);
    case 'cancel_reboot':
      return P(null);
    case 'preos_status': return P(structuredClone(preosState));
    case 'preos_cancel':
      if (preosState.status === 'idle') return err('no PreOS queue to cancel');
      // the CLI's preos::cancel_refusal: never delete a half-done move's journal
      if (preosState.journal) return err('a queued move is half done: its partition stays hidden until the PreOS run finishes it, and cancelling would delete the journal that knows where the copy stands. `partmove preos --rearm` and restart to finish it');
      setPreos('idle');
      return P({ event: 'cancelled' });
    case 'preos_rearm':
      if (preosState.status === 'idle') return err('no PreOS queue to rearm');
      if (preosState.status === 'failed' && !preosState.journal) return err('the queued run already wrote a result; nothing to rearm');
      setPreos('queued');
      return P({ event: 'armed', message: 'armed again: the next restart resumes the PreOS run at step 0/1' });
    case 'plan_media': return mediaPlanMock(a);
    case 'run_media':
      return mediaPlanMock({ ...a, overwrite: a.overwrite }).then((plan) => {
        if (plan.blocked) return err(plan.blocked);
        const evs = [{ event: 'plan', ...plan, apply: true }];
        const total = plan.bytes;
        for (let i = 0; i <= 4; i++) evs.push({ event: 'progress', phase: 'write', done: Math.round((total * i) / 4), total });
        evs.push({ event: 'done', seconds: 96.3 });
        simulate('media', evs, 5000);
      });
    case 'run_alloc':
      return allocPlan({ disk: a.disk, from: a.from, to: a.to, size: a.size }).then((plan) => {
        setJournal({ version: 1, exists: true, kind: 'alloc', disk: a.disk, disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789', size: a.size, done_steps: 0, total_steps: plan.steps.length, steps: plan.steps, inner: null });
        simulate('alloc', allocEvents(plan), 14000);
        at(14600, () => setJournal({ version: 1, exists: false }));
      });
    case 'run_clone':
      return clonePlan({ source: a.source, target: a.target, opts: a.opts }).then((plan) => {
        simulate('clone', cloneEvents(plan), 9500);
      });
    case 'run_move':
      return movePlan({ disk: a.disk, partition: a.partition, to: a.to, allowSystem: a.allowSystem, preos: a.preos }).then((plan) => {
        if (a.preos) {
          // move --preos writes the queue instead of running: plan, then the
          // reservation events, then exit — the GUI shows the restart choice
          const q = {
            event: 'queue', id: '7c0a1b2c', disk: a.disk, disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789',
            steps_total: 1, steps_done: 0,
            steps: [{ n: 1, op: 'move', partition: a.partition, part_id: plan.part_id, from: plan.from, to: plan.to, length: plan.length }],
          };
          const queued = { event: 'queued', id: '7c0a1b2c', site: 'recovery', site_disk: a.disk, site_partition: 4, wim: '\\Recovery\\disk-manage\\preos.wim', bcd: '{12345678-abcd-ef01-2345-6789abcdef01}' };
          simulate('move', [{ event: 'plan', ...plan, apply: true }, q, queued], 2600);
          setPreos('queued');
          return;
        }
        setJournal({ version: 1, exists: true, disk: a.disk, part_id: plan.part_id, phase: 'copy', done: Math.round(plan.length * 0.35), length: plan.length, from: plan.from, to: plan.to });
        simulate('move', moveEvents(plan), 7000);
        at(7600, () => setJournal({ version: 1, exists: false }));
      });
    case 'resume_move': {
      const j = journalState;
      if (!j.exists) return err('no journal found');
      if (j.kind === 'alloc') {
        const plan = { event: 'plan', disk: j.disk, size: j.size, free: 0, steps: j.steps, checks: [], moves: [], apply: true, resume: true, done_steps: j.done_steps, target: disk(j.disk) };
        simulate('alloc', allocEvents(plan).map((e) => e.event === 'plan' ? { ...e, resume: true, done_steps: j.done_steps } : e), 10000);
        at(10600, () => setJournal({ version: 1, exists: false }));
        return P(null);
      }
      if (j.kind === 'split' || j.kind === 'merge') {
        simulate('resume', smEvents(smResumePlan(j), j.done_steps), 9000);
        at(9600, () => setJournal({ version: 1, exists: false }));
        return P(null);
      }
      if (j.kind === 'fsconvert' || j.kind === 'recluster') {
        // `partmove resume` replays the journal's plan with done_steps already
        // finished; the stage/format/restore stream picks up at the next step
        const plan = { event: 'plan', op: j.kind, disk: j.disk, partition: 1, stage: j.stage, cluster_from: 4096, cluster_to: j.kind === 'recluster' ? 65536 : undefined, to: j.kind === 'fsconvert' ? 'fat32' : undefined, steps: j.steps, checks: [], files: 0, bytes: 0, problems: [], target: tgt(disk(j.disk)), apply: true, resume: true, done_steps: j.done_steps };
        const evs = [plan, ...fsStepEvents({ ...plan, files: 48211, bytes: 180 * GiB, steps: (j.steps ?? []).filter((s) => s.n > j.done_steps) }), { event: 'done', op: j.kind, seconds: 420 }];
        simulate('resume', evs, 8000);
        at(8600, () => setJournal({ version: 1, exists: false }));
        return P(null);
      }
      const plan = { event: 'plan', disk: j.disk, partition: 2, part_id: j.part_id, type_name: 'basic', length: j.length, from: j.from, to: j.to, direction: j.to > j.from ? 'right' : 'left', distance: Math.abs(j.to - j.from), chunk: 256 * MiB, aligned: true, target: disk(j.disk) };
      simulate('move', moveEvents(plan, true), 7000);
      at(7600, () => setJournal({ version: 1, exists: false }));
      return P(null);
    }
    // ---- op flows (#11-#18) ----
    case 'plan_create': return createPlanMock(a);
    case 'plan_delete': return deletePlanMock(a);
    case 'plan_format': return formatPlanMock(a);
    case 'plan_resize': return resizePlanMock(a);
    case 'plan_copy': return copyPlanMock(a);
    case 'plan_convert': return convertPlanMock(a);
    case 'plan_wipe': return wipePlanMock(a);
    case 'plan_recover': return recoverPlanMock(a);
    case 'plan_prop': return propPlanMock(a);
    case 'list_root_dirs': return rootDirsMock(a);
    case 'plan_split': return wrap(splitPlanSync(a));
    case 'plan_merge': return wrap(mergePlanSync(a));
    case 'run_split': {
      const plan = splitPlanSync(a);
      return typeof plan === 'string' ? err(plan) : smRun('split', plan);
    }
    case 'run_merge': {
      const plan = mergePlanSync(a);
      return typeof plan === 'string' ? err(plan) : smRun('merge', plan);
    }
    case 'schedule_list': return P({ version: 1, schedules: mockScheds() });
    case 'plan_schedule_add': return schedPlanMock(a);
    case 'plan_schedule_run': return schedRunPlanMock(a.name);
    case 'plan_schedule_remove': return schedRemovePlanMock(a.name);
    case 'run_schedule_add':
      return schedPlanMock(a).then((plan) => {
        if (plan.blocked) { emit('run-event', { event: 'schedule_plan', ...plan, apply: true }); emit('run-event', { event: 'error', message: plan.blocked }); emit('run-exit', { code: 2, stderr: plan.blocked }); return; }
        // the real add --apply ends with its plan line and exit 0 (no `done` event)
        simulate('schedule', [{ event: 'schedule_plan', ...plan, apply: true }], 1200);
      });
    case 'run_schedule_run':
      return schedRunPlanMock(a.name).then((dec) => {
        const evs = [{ event: 'schedule_decision', ...dec, apply: true }];
        const total = 40 * GiB;
        evs.push({ event: 'vss', set_id: '{C0DE5A11-0000-4000-8000-0000000000AA}', volumes: 1, writers: 8, failed: 0, failed_writers: [] });
        for (let i = 0; i <= 6; i++) {
          const done = Math.round((total * i) / 6);
          evs.push({ event: 'progress', partition: 0, done, total, overall_done: done, overall_total: total, rate: 700 * MiB });
        }
        evs.push({ event: 'done', op: 'backup', seconds: 34, bytes: Math.round(total * 0.6), file: dec.output });
        simulate('schedrun', evs, 9000);
      }).catch((e) => {
        // a pre-decision refusal is an `error` event then a non-zero exit
        const msg = e?.message ?? String(e);
        const runId = mockRunId;
        at(300, () => emit('run-event', runPayload({ event: 'error', message: msg }, runId)));
        at(600, () => emit('run-exit', runPayload({ code: 1, stderr: msg }, runId)));
      });
    case 'run_schedule_remove':
      return schedRemovePlanMock(a.name).then((dec) => {
        simulate('schedrm', [{ event: 'schedule_decision', ...dec, apply: true }], 1000);
      });
    case 'image_info': return imageDocMock(a);
    case 'plan_backup': return backupPlanMock(a);
    case 'run_backup': return backupRunMock(a);
    case 'plan_restore': return restorePlanMock(a);
    case 'run_restore': return restoreRunMock(a);
    case 'run_prop': {
      // one-shot apply: plan again then done
      return propPlanMock({ ...a, }).then((plan) => ({ ...plan, apply: true, done: true }));
    }
    case 'align_check': {
      const d = disk(a.disk);
      if (!d) return err(`disk ${a.disk} not found`);
      return P({
        version: 1, disk: a.disk, sector_size: d.sector_size,
        misaligned: window.__MOCK_MISALIGN__ ? 1 : 0,
        parts: (d.partitions ?? []).map((p, i) => ({
          number: p.number, start: p.start, length: p.length,
          off_mib: window.__MOCK_MISALIGN__ && i === 0 ? 8388608 : 0,
          off_4k: 0, fix_to: window.__MOCK_MISALIGN__ && i === 0 ? p.start - 8388608 : null,
        })),
      });
    }
    case 'run_create':
      return createPlanMock(a).then((plan) => {
        const evs = [{ event: 'plan', ...plan, apply: true }];
        if (plan.fs && plan.fs !== 'none') {
          for (let i = 0; i <= 5; i++) evs.push({ event: 'progress', phase: 'format', done: Math.round(i * 20), total: 100 });
        }
        evs.push({ event: 'done', seconds: 3.1 });
        simulate('create', evs, 3200);
      });
    case 'run_delete':
      return deletePlanMock(a).then((plan) => {
        simulate('delete', [{ event: 'plan', ...plan, apply: true }, { event: 'done', seconds: 0.4 }], 1200);
      });
    case 'run_format':
      return formatPlanMock(a).then((plan) => {
        const evs = [{ event: 'plan', ...plan, apply: true }];
        const steps = plan.quick ? 4 : 8;
        for (let i = 0; i <= steps; i++) evs.push({ event: 'progress', phase: 'format', done: Math.round((i * 100) / steps), total: 100 });
        evs.push({ event: 'done', seconds: plan.quick ? 2.8 : 41.5 });
        simulate('format', evs, plan.quick ? 2600 : 8000);
      });
    case 'run_resize':
      return resizePlanMock({ ...a }).then((plan) => {
        simulate('resize', [{ event: 'plan', ...plan, apply: true }, { event: 'done', seconds: 2.3 }], 1500);
      });
    case 'run_copy':
      return copyPlanMock(a).then((plan) => {
        const evs = [{ event: 'plan', ...plan, apply: true }];
        const total = plan.copy_bytes ?? plan.length;
        for (let i = 0; i <= 6; i++) evs.push({ event: 'progress', phase: 'copy', done: Math.round((total * i) / 6), total, rate: 620 * MiB });
        evs.push({ event: 'done', op: 'copy', seconds: 18.7 });
        simulate('copy', evs, 7000);
      });
    case 'run_convert':
      return convertPlanMock(a).then((plan) => {
        simulate('convert', [
          { event: 'plan', ...plan, apply: true },
          { event: 'progress', phase: 'write', done: 5, total: 5 },
          { event: 'done', op: 'convert', seconds: 1.1 },
        ], 1500);
      });
    case 'plan_check': return checkPlanMock(a);
    case 'run_check': {
      const plan = checkPlanSync(a);
      if (typeof plan === 'string') return err(plan);
      const evs = [{ event: 'plan', ...plan, apply: !!a.opts?.repair }];
      if (a.opts?.surface) {
        const total = plan.length ?? 100 * GiB;
        for (let i = 0; i <= 5; i++) evs.push({ event: 'progress', phase: 'surface', done: Math.round((total * i) / 5), total, rate: 300 * MiB });
        evs.push({ event: 'surface', scanned: total, bad_count: 0, bad: [] });
        simulate('check', evs, 4200, 0);
      } else {
        evs.push({ event: 'check', repair: !!a.opts?.repair, target: plan.volume ?? 'F:', code: a.opts?.repair ? 1 : 0, verdict: a.opts?.repair ? 'repaired' : 'clean', summary: ['Windows has scanned the file system and found no problems.', 'No further action is required.'] });
        if (a.opts?.repair) evs.push({ event: 'done', op: 'check', seconds: 42 });
        simulate('check', evs, 2600, a.opts?.repair ? 1 : 0);
      }
      return P(null);
    }
    case 'plan_fsconvert': return fcPlanMock(a);
    case 'run_fsconvert': {
      const plan = fcPlanSync(a);
      if (typeof plan === 'string') return err(plan);
      const evs = [{ event: 'plan', ...plan, apply: true }];
      if (a.opts?.to === 'fat32') {
        evs.push(...fsStepEvents(plan, 7000));
        setJournal({ version: 1, exists: true, kind: 'fsconvert', disk: a.disk, disk_guid: 'F1E20000-0000-4000-8000-0000000000CC', stage: plan.stage, moved_files: 0, moved_bytes: 0, done_steps: 1, total_steps: 3, drops: [], steps: plan.steps });
        at(11800, () => setJournal({ version: 1, exists: false }));
      } else {
        evs.push({ event: 'progress', phase: 'convert', done: 0, total: 0, rate: 0 });
        evs.push({ event: 'fsconvert', target: 'H:', code: 0, fs: 'NTFS', seconds: 31, summary: ['Conversion complete'] });
      }
      evs.push({ event: 'done', op: 'fsconvert', seconds: a.opts?.to === 'fat32' ? 731 : 31 });
      simulate('fsconvert', evs, a.opts?.to === 'fat32' ? 11000 : 2600);
      return P(null);
    }
    case 'plan_recluster': return rcPlanMock(a);
    case 'run_recluster': {
      const plan = rcPlanSync(a);
      if (typeof plan === 'string') return err(plan);
      const evs = [{ event: 'plan', ...plan, apply: true }, ...fsStepEvents(plan, 8000)];
      evs.push({ event: 'done', op: 'recluster', seconds: 845 });
      setJournal({ version: 1, exists: true, kind: 'recluster', disk: a.disk, disk_guid: 'F1E20000-0000-4000-8000-0000000000CC', stage: plan.stage, moved_files: 0, moved_bytes: 0, done_steps: 1, total_steps: 3, steps: plan.steps });
      simulate('recluster', evs, 12000);
      at(12600, () => setJournal({ version: 1, exists: false }));
      return P(null);
    }
    case 'run_wipe':
      return wipePlanMock(a).then((plan) => {
        const evs = [{ event: 'plan', ...plan, apply: true }];
        const total = Math.min(plan.length, 50 * GiB);
        for (let i = 0; i <= 5; i++) evs.push({ event: 'progress', phase: 'wipe', done: Math.round((total * i) / 5), total, rate: 500 * MiB });
        if (plan.verify) for (let i = 0; i <= 4; i++) evs.push({ event: 'progress', phase: 'verify', done: Math.round((total * i) / 4), total, rate: 900 * MiB });
        evs.push({ event: 'done', op: 'wipe', seconds: 22.4, verified: !!plan.verify, trim: plan.trim ? 'done' : null });
        simulate('wipe', evs, 8000);
      });
    case 'scan_recover': {
      const d = disk(a.disk);
      if (!d) return err(`disk ${a.disk} not found`);
      const total = freeOf(d).reduce((x, e) => x + e.length, 0) || 3 * GiB;
      const evs = [];
      for (let i = 0; i <= 4; i++) evs.push({ event: 'progress', phase: 'scan', done: Math.round((total * i) / 4), total, rate: 268435456 });
      evs.push({ event: 'candidates', disk: a.disk, deep: !!a.deep, scanned: total, candidates: window.__MOCK_NOCAND__ ? [] : CANDIDATES });
      simulate('recscan', evs, 3500);
      return P(null);
    }
    case 'run_recover':
      return recoverPlanMock(a).then((plan) => {
        simulate('recover', [{ event: 'plan', ...plan, apply: true }, { event: 'done', op: 'recover', seconds: 0.8 }], 1200);
      });
    case 'cancel_run': cancelTimers(); emit('run-exit', { code: 1, stderr: '' }); return P(true);
    case 'open_logs': return P(null);
    case 'make_diag': return P({ event: 'diag', zip: 'C:\\ProgramData\\disk-manage\\diag\\disk-manage-diag-1761670000.zip', files: [{ name: 'disks.txt', what: 'partmove disks', bytes: 1200, error: null }, { name: 'reagentc-info.txt', what: 'reagentc /info', bytes: null, error: 'access denied' }] });
    case 'force_exit': return P(null);
    default: return err(`unknown command ${cmd}`);
  }
}

// A deterministic mid-run event list for frozen screenshots.
export function frozenEvents(kind) {
  const plan = {
    event: 'plan', apply: true,
    source: { number: 0, model: 'KIOXIA EXCERIA PLUS G3 SSD 1TB', serial: '51KB3F0A9PKT', size: 1000204886016, bus: 'NVMe' },
    target: { number: 1, model: 'Samsung SSD 990 PRO 2TB', serial: 'S7DCNJ0XA12345B', size: 2000398934016, bus: 'NVMe' },
    disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789',
    grow_c: true, decrypt: true, vss: true, verify: true,
    encrypted: [{ partition: 3, letters: ['C:'] }],
    partitions: [
      { index: 1, type_name: 'EFI', kind: 'efi', length: 104857600, offset: 1048576, target_offset: 1048576, method: 'raw copy', method_kind: 'raw', copy_bytes: 104857600 },
      { index: 2, type_name: 'MSR', kind: 'msr', length: 16777216, offset: 105906176, target_offset: 105906176, method: 'raw copy', method_kind: 'raw', copy_bytes: 16777216 },
      { index: 3, type_name: 'Basic', kind: 'basic', length: 499000000000, offset: 122683392, target_offset: 122683392, method: 'VSS snapshot, decrypted to plain NTFS', method_kind: 'vss_decrypted', copy_bytes: 97000000000 },
      { index: 4, type_name: 'Windows RE', kind: 'recovery', length: 817889280, offset: 499122683392, target_offset: 1500323000000, method: 'VSS snapshot', method_kind: 'vss', copy_bytes: 517889280 },
      { index: 5, type_name: 'Basic', kind: 'basic', length: 500264296960, offset: 499940572672, target_offset: 1501141000000, method: 'VSS snapshot', method_kind: 'vss', copy_bytes: 200264296960 },
    ],
    unallocated_after: 400000000000,
  };
  if (kind === 'clone') {
    const total = plan.partitions.reduce((a, p) => a + p.copy_bytes, 0);
    const d3 = 97000000000, d4 = 517889280;
    return [
      { event: 'plan', ...plan },
      { event: 'vss', set_id: '{12345678-1234-1234-1234-1234567890AB}', volumes: 3, writers: 10, failed: 0, failed_writers: [] },
      { event: 'progress', partition: 1, done: 104857600, total: 104857600, overall_done: 104857600, overall_total: total, rate: 900 * MiB },
      { event: 'partition_done', partition: 1, verified: true },
      { event: 'progress', partition: 2, done: 16777216, total: 16777216, overall_done: 121634816, overall_total: total, rate: 900 * MiB },
      { event: 'partition_done', partition: 2, verified: true },
      { event: 'progress', partition: 3, done: Math.round(d3 * 0.42), total: d3, overall_done: 121634816 + Math.round(d3 * 0.42), overall_total: total, rate: 870 * MiB },
    ];
  }
  if (kind === 'alloc') {
    const size = 30 * GiB, dnrLen = 500264296960, recLen = 817889280;
    const steps = [
      { n: 1, kind: 'winre_disable', partition: 4 },
      { n: 2, kind: 'shrink', partition: 5, from_length: dnrLen, new_length: dnrLen - size },
      { n: 3, kind: 'move', partition: 5, kind_name: 'basic', from: 499940572672, to: 499940572672 + size, length: dnrLen - size },
      { n: 4, kind: 'move', partition: 4, kind_name: 'recovery', from: 499122683392, to: 499122683392 + size, length: recLen },
      { n: 5, kind: 'winre_enable', partition: 4 },
      { n: 6, kind: 'extend', partition: 3, from_length: 499000000000, new_length: 499000000000 + size },
    ];
    const moveTotal = (dnrLen - size) + recLen;
    const mv3done = Math.round((dnrLen - size) * 0.62);
    return [
      { event: 'plan', disk: 0, from: 5, to: 3, size, free: 0, steps, checks: [], moves: [5, 4], max_size: 300 * GiB, apply: true, target: { number: 0, model: 'KIOXIA EXCERIA PLUS G3 SSD 1TB', serial: '51KB3F0A9PKT', size: 1000204886016, bus: 'NVMe' } },
      { event: 'step', n: 1, of: 6, kind: 'winre_disable', partition: 4, state: 'done' },
      { event: 'step', n: 2, of: 6, kind: 'shrink', partition: 5, state: 'done' },
      { event: 'step', n: 3, of: 6, kind: 'move', partition: 5, state: 'start' },
      { event: 'progress', step: 3, done: mv3done, total: dnrLen - size, overall_done: mv3done, overall_total: moveTotal, rate: 680 * MiB },
    ];
  }
  if (kind === 'create') {
    return [
      { event: 'plan', op: 'create', disk: 3, partition: 4, kind: 'basic', type_name: 'data', start: 108297977856, length: 20 * GiB, fs: 'ntfs', letter: 'auto', apply: true },
      { event: 'progress', phase: 'format', done: 55, total: 100 },
    ];
  }
  if (kind === 'delete' || kind === 'resize' || kind === 'recover' || kind === 'convert') {
    const ops = {
      delete: { op: 'delete', disk: 3, partition: 2, kind: 'basic', type_name: 'data', length: 107374182400 },
      resize: { op: 'resize', disk: 3, partition: 2, kind: 'basic', type_name: 'data', length: 107374182400, direction: 'shrink', new_length: 60 * GiB },
      recover: { op: 'recover', disk: 3, pick: 1, candidate: CANDIDATES[0], kind: 'basic', length: 734003200 },
      convert: { op: 'convert', disk: 4, from: 'mbr', to: 'gpt', length: 250059350016 },
    }[kind];
    return [{ event: 'plan', ...ops, apply: true }];
  }
  if (kind === 'format') {
    return [
      { event: 'plan', op: 'format', disk: 3, partition: 2, kind: 'basic', fs: 'ntfs', quick: true, length: 107374182400, apply: true },
      { event: 'progress', phase: 'format', done: 60, total: 100 },
    ];
  }
  if (kind === 'copy') {
    const total = 200 * GiB;
    return [
      { event: 'plan', op: 'copy', src_disk: 0, src_partition: 5, disk: 3, start: 108297977856, length: 500264296960, copy_bytes: total, method: 'VSS snapshot', apply: true },
      { event: 'progress', phase: 'copy', done: Math.round(total * 0.35), total, rate: 620 * MiB },
    ];
  }
  if (kind === 'wipe') {
    const total = 107374182400;
    return [
      { event: 'plan', op: 'wipe', disk: 3, partition: 2, kind: 'basic', length: total, verify: true, apply: true },
      { event: 'progress', phase: 'wipe', done: Math.round(total * 0.62), total, rate: 500 * MiB },
    ];
  }
  if (kind === 'check') {
    const total = 107374182400;
    return [
      { event: 'plan', op: 'check', disk: 3, partition: 2, kind: 'basic', type_name: 'data', start: 105906176, length: total, volume: 'F:', fs: 'NTFS', surface: true, repair: false, checks: [], apply: false },
      { event: 'progress', phase: 'surface', done: Math.round(total * 0.55), total, rate: 300 * MiB },
    ];
  }
  if (kind === 'fsconvert' || kind === 'recluster') {
    const plan = kind === 'fsconvert'
      ? fcPlanSync({ disk: 2, partition: 2, opts: { to: 'fat32', stage: 'I:\\fc-stage', acceptLoss: true } })
      : rcPlanSync({ disk: 3, partition: 2, cluster: 65536, stage: 'I:\\rc-stage' });
    return [{ event: 'plan', ...plan, apply: true }, ...fsStepEvents(plan).slice(0, 3)];
  }
  if (kind === 'split') {
    // Photos is on the new partition, Music half way
    return smEvents(splitPlanSync({ disk: 5, partition: 1, opts: { dirs: ['Photos', 'Music'] } }), 0, { step: 4, i: 2 });
  }
  if (kind === 'merge') {
    return smEvents(mergePlanSync({ disk: 5, a: 1, b: 2 }), 0, { step: 1, i: 3 });
  }
  if (kind === 'recscan') {
    const total = 3 * GiB;
    return [{ event: 'progress', phase: 'scan', done: Math.round(total * 0.45), total, rate: 268435456 }];
  }
  if (kind === 'media') {
    const total = 597000000;
    return [
      { event: 'plan', op: 'media', dest: 'volume', target: 'H:\\', wim_source: 'C:\\Windows\\System32\\Recovery\\Winre.wim', bytes: total, apply: true },
      { event: 'progress', phase: 'write', done: Math.round(total * 0.55), total },
    ];
  }
  if (kind === 'schedule') {
    return [
      {
        event: 'schedule_plan', op: 'schedule', action: 'add', name: 'd3p2',
        task: '\\disk-manage\\backup-d3p2', disk_guid: 'D11A0000-0000-4000-8000-0000000000BB',
        part_guid: 'D11A0000-0002-4000-8000-0000000000BB', dir: 'F:\\disk-manage-backups',
        dest_volume: '\\\\?\\Volume{f}\\', every: 'daily', at: '03:00', full_every: 7,
        keep_chains: 2, compress: false, next_run: '2026-11-05 03:00',
        definition: 'C:\\ProgramData\\disk-manage\\schedules\\d3p2.txt', checks: [], apply: true,
      },
    ];
  }
  if (kind === 'schedrun') {
    const total = 40 * GiB;
    return [
      {
        event: 'schedule_decision', op: 'schedule', action: 'incr', name: 'data',
        base: 'data-20261104-030004-full.pmimg', output: 'F:\\disk-manage-backups\\data-20261104-220000-incr.pmimg',
        chains: 1, keep_chains: 2, delete: [], apply: true,
      },
      { event: 'progress', partition: 0, done: Math.round(total * 0.42), total, overall_done: Math.round(total * 0.42), overall_total: total, rate: 700 * MiB },
    ];
  }
  if (kind === 'schedrm') {
    return [
      {
        event: 'schedule_decision', op: 'schedule', action: 'remove', name: 'data',
        output: 'C:\\ProgramData\\disk-manage\\schedules\\data.txt',
        chains: 0, keep_chains: 0, delete: [], apply: true,
      },
    ];
  }
  const j = { length: 107374182400, from: 105906176, to: 358615252992 };
  return [
    { event: 'plan', disk: 3, partition: 2, part_id: 'D11A0000-0002-4000-8000-0000000000BB', type_name: 'basic', length: j.length, from: j.from, to: j.to, direction: 'right', distance: j.to - j.from, chunk: 256 * MiB, aligned: true, resume: kind === 'resume', target: { number: 3, model: 'CT500MX500SSD1', serial: '2028E4AB91C7', size: 500107862016, bus: 'SATA' } },
    { event: 'progress', phase: 'copy', done: Math.round(j.length * 0.55), total: j.length, rate: 650 * MiB },
  ];
}

export function frozenDone(kind) {
  if (kind === 'clone') {
    return [
      { event: 'done', seconds: 1140, moved: true, extend_c: 'Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax', online_cmd: 'Set-Disk -Number 1 -IsOffline $false', bitlocker_reenable: true },
      { __exit: true, code: 0 },
    ];
  }
  const short = {
    create: { event: 'done', seconds: 3.1 }, delete: { event: 'done', seconds: 0.4 },
    format: { event: 'done', seconds: 2.8 }, resize: { event: 'done', seconds: 2.3 },
    copy: { event: 'done', op: 'copy', seconds: 18.7 }, convert: { event: 'done', op: 'convert', seconds: 1.1 },
    wipe: { event: 'done', op: 'wipe', seconds: 22.4, verified: true, trim: null },
    recover: { event: 'done', op: 'recover', seconds: 0.8 },
    split: { event: 'done', seconds: 734 }, merge: { event: 'done', seconds: 1260 },
    fsconvert: { event: 'done', op: 'fsconvert', seconds: 731 }, recluster: { event: 'done', op: 'recluster', seconds: 845 },
  }[kind];
  // check ends on its result event + the verdict exit code, not a `done` event
  if (kind === 'check') {
    return [{ event: 'check', repair: false, target: 'F:', code: 0, verdict: 'clean', summary: ['Windows has scanned the file system and found no problems.', 'No further action is required.'] }, { __exit: true, code: 0 }];
  }
  if (short) return [short, { __exit: true, code: 0 }];
  if (kind === 'schedule') return [{ event: 'done', seconds: 0.4 }, { __exit: true, code: 0 }];
  if (kind === 'schedrm') return [{ event: 'done', seconds: 0.3 }, { __exit: true, code: 0 }];
  if (kind === 'schedrun') return [{ event: 'done', op: 'backup', seconds: 34, bytes: 25769803776, file: 'F:\\disk-manage-backups\\data-20261104-220000-incr.pmimg' }, { __exit: true, code: 0 }];
  if (kind === 'media') return [{ event: 'done', seconds: 96.3 }, { __exit: true, code: 0 }];
  return [{ event: 'done', start: 358615252992, seconds: 380 }, { __exit: true, code: 0 }];
}
