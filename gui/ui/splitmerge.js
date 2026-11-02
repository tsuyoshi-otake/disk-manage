// Split / merge wizards (#17). `partmove split` shrinks an NTFS data partition,
// creates a new one in the freed tail and moves top-level folders there;
// `partmove merge` moves all of B into A:\_merged_<label>, deletes B and extends
// A over it. Both share the plan -> checks -> typed confirm -> run -> done
// pattern of ops.js; the GUI mirrors only certain refusals, the CLI's checks
// stay authoritative.
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes } from './fmt.js';
import * as guide from './guide.js';
import { h, btn, callout, diskBar, partTable, radioDiskCard } from './components.js';
import { invoke } from './backend.js';
import { wizFrame, wizNav, runScreen, doneScreen, pseudoDisk } from './wizards.js';
import { opPlan, partLine, freeLetters, disk } from './ops.js';

const MiB = 1 << 20;

function part(d, n) {
  return (d?.partitions ?? []).find((p) => p.number === n);
}
const ntfsData = (p) => p.kind === 'basic' && p.volume?.fs === 'NTFS';
const isSysVol = (d, p) => d.system && (p.volume?.letters ?? []).includes('C:');

export function isSmOp(op) {
  return op === 'split' || op === 'merge';
}

// ---------- GUI mirrors of the CLI's certain refusals (null = selectable) ----

export function splitWhy(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (!ntfsData(p)) return S.op.split.noNtfs;
  if (isSysVol(d, p)) return S.home.noSystemPart;
  if (!(p.volume.letters ?? []).length) return S.op.split.noLetter;
  return null;
}

// the partition right after A; merge accepts it only when free space alone lies between
export function mergeNext(d, a) {
  const end = a.start + a.length;
  return (d.partitions ?? []).filter((q) => q.start >= end).sort((x, y) => x.start - y.start)[0] ?? null;
}
export function mergeWhyB(d, b) {
  if (b.kind === 'moving') return S.home.noMoving;
  if (!ntfsData(b)) return S.op.merge.noNtfs;
  if (isSysVol(d, b)) return S.home.noSystemPart;
  if (b.bitlocker) return S.home.noBitlockerOp;
  return null;
}
export function mergeWhyA(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (!ntfsData(p)) return S.op.merge.noNtfs;
  const b = mergeNext(d, p);
  return !b || mergeWhyB(d, b) ? S.op.merge.noNext : null;
}

// ---------- step rows (plan, run screen, resume) ----------------------------

// a step's partition: by number, else by GUID (a resumed journal may name a
// partition whose number the disk list already shows differently)
function stepPart(d, num, id) {
  const ps = d?.partitions ?? [];
  return (num != null ? ps.find((q) => q.number === num) : null)
    ?? (id ? ps.find((q) => q.id && q.id.toLowerCase() === id.toLowerCase()) : null);
}
function partName(d, num, id) {
  const p = stepPart(d, num, id);
  if (num == null && !p) return S.sm.newPart;
  const letter = p?.volume?.letters?.[0];
  return `#${num ?? p.number}${letter ? ` ${letter}` : ''}`;
}

export function smStepLabel(s, d) {
  switch (s.kind) {
    case 'resize': {
      const p = stepPart(d, s.partition, s.part_id);
      const name = partName(d, s.partition, s.part_id);
      const b = fmtBytes(s.new_length);
      if (!p || p.length === s.new_length) return S.sm.stResize(name, b);
      return s.new_length < p.length ? S.sm.stShrink(name, b) : S.sm.stExtend(name, b);
    }
    case 'create':
      return S.sm.stCreate(s.label || '-', fmtBytes(s.length), s.letter);
    case 'move': {
      const from = partName(d, s.partition, s.part_id);
      const to = partName(d, s.to_partition, s.to_part_id);
      return s.src ? S.sm.stMove(from, s.src, to, s.dst) : S.sm.stMoveAll(from, to, s.dst);
    }
    case 'delete':
      return S.sm.stDelete(partName(d, s.partition, s.part_id));
    default:
      return `${s.kind}`;
  }
}

// the layout after the plan's steps, for the before/after bars
function afterParts(d, plan) {
  let parts = (d.partitions ?? []).map((q) => ({ ...q }));
  for (const s of plan.steps ?? []) {
    const q = s.partition != null ? parts.find((x) => x.number === s.partition) : null;
    if (s.kind === 'resize' && q) Object.assign(q, { length: s.new_length, moved: true });
    else if (s.kind === 'delete' && q) parts = parts.filter((x) => x !== q);
    else if (s.kind === 'create') {
      parts.push({
        number: s.partition ?? 0, kind: 'basic', type_name: 'data', start: s.start, length: s.length, moved: true,
        volume: { letters: s.letter ? [s.letter] : [], label: s.label, fs: 'NTFS' },
      });
    }
  }
  return parts;
}

const PROBLEMS_SHOWN = 20;

function smSummary(d, plan) {
  const before = pseudoDisk(d, d.usable_start, d.usable_end, d.partitions);
  const after = pseudoDisk(d, d.usable_start, d.usable_end, afterParts(d, plan));
  const problems = plan.problems ?? [];
  return h('div', {},
    h('div', { class: 'plan-lbl' }, T(`変更前 — ${S.common.diskN(d.number)}`, `Before — ${S.common.diskN(d.number)}`)), diskBar(before, {}),
    h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
    h('div', { class: 'plan-lbl' }, T('変更後', 'After')), diskBar(after, {}),
    h('ol', { class: 'plan-list', 'data-test': 'sm-steps' }, (plan.steps ?? []).map((s) => h('li', {}, smStepLabel(s, d)))),
    plan.files != null ? h('div', { class: 'pos-now' }, S.sm.files(plan.files, fmtBytes(plan.bytes ?? 0))) : null,
    problems.length ? h('div', { class: 'plan-lbl' }, S.sm.problems(problems.length)) : null,
    problems.length
      ? h('ul', { class: 'sm-probs', 'data-test': 'sm-problems' },
          problems.slice(0, PROBLEMS_SHOWN).map((x) => h('li', {}, h('span', { class: 'mono' }, x.path), h('span', { class: 'sm-why' }, x.why))),
          problems.length > PROBLEMS_SHOWN ? h('li', {}, S.sm.problemsMore(problems.length - PROBLEMS_SHOWN)) : null)
      : null);
}

// ---------- shared pickers ---------------------------------------------------

function diskPick(ctx, st, kind, why, onPick) {
  const o = S.op[kind];
  const cards = (ctx.state.disks ?? []).map((d) => {
    const usable = !d.error && d.style === 'gpt' && (d.partitions ?? []).some((p) => !why(d, p));
    const reason = d.error ? d.error : d.style !== 'gpt' ? S.home.noMbr : o.noDisk;
    return radioDiskCard(d, {
      checked: st.disk === d.number,
      disabled: !usable, reason: usable ? null : reason,
      onclick: () => { onPick(d); ctx.rerender(); },
      extra: (d.partitions ?? []).length ? diskBar(d, {}) : null,
    });
  });
  return wizFrame(ctx, o.steps, 0, {
    title: o.diskTitle, why: o.diskWhy,
    content: h('div', { class: 'dcard-list' }, cards),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: () => ctx.go(kind === 'split' ? 'split/part' : 'merge/a'),
      nextDisabled: st.disk == null, nextTitle: T('ディスクを選んでください', 'Choose a disk'),
    }),
  });
}

// the partition table with unselectable rows dimmed and their reasons listed
function partPick(d, selected, why, onPick) {
  const blocked = (d.partitions ?? []).map((p) => [p, why(d, p)]).filter(([, w]) => w);
  return h('div', {},
    h('div', { class: 'disk-mini' },
      h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)),
      diskBar(d, { selected, onPick: (p) => { if (p && p !== 'free' && !why(d, p)) onPick(p); } })),
    partTable(d, { selected, movable: (p) => !why(d, p), onPick: (p) => { if (!why(d, p)) onPick(p); } }),
    blocked.length
      ? h('ul', { class: 'sm-why-list' }, blocked.map(([p, w]) => h('li', {}, `#${p.number} ${p.volume?.letters?.[0] ?? S.kind[p.kind] ?? p.type_name}: ${w}`)))
      : null);
}

const allowSystem = (d) => d?.system === true;

// ============================ split ==========================================

export function splitScreen(ctx) {
  const st = ctx.state.split;
  const sub = ctx.route.split('/')[1] ?? 'disk';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return splitPlan(ctx, st);
  if (sub === 'options') return splitOptions(ctx, st);
  if (sub === 'folders') return splitFolders(ctx, st);
  if (sub === 'part') return splitPart(ctx, st);
  return splitDisk(ctx, st);
}

function splitGuide() {
  guide.stick(
    guide.section(T('パーティションの分割とは', 'About splitting a partition'), T('1 つのドライブにまとめて置いていたフォルダを、別のドライブ (新しいパーティション) に切り出します。元のパーティションを縮小した分だけが新しいパーティションになります。', 'Moves folders kept on one drive to a separate drive (a new partition). The new partition is made from space the original partition gives up by shrinking.'), 'split') +
    guide.section(T('条件', 'Requirements'), guide.list([
      T('NTFS のデータパーティションで、ドライブ文字があること。', 'An NTFS data partition with a drive letter.'),
      T('移すフォルダの分だけ縮小できること (CLI が確認します)。', 'It must be able to shrink by the size of the folders (the CLI checks).'),
      T('実行中の Windows のパーティション (C:) は分割できません。', 'The running Windows\' partition (C:) cannot be split.'),
    ]), 'check'));
}

function resetSplit(st) {
  st.dirs = []; st.dirList = null; st.dirsKey = null; st.dirsErr = null; st.plan = null; st.planErr = null;
}

function splitDisk(ctx, st) {
  splitGuide();
  return diskPick(ctx, st, 'split', splitWhy, (d) => {
    if (st.disk === d.number) return;
    st.disk = d.number;
    st.partition = (d.partitions ?? []).find((p) => !splitWhy(d, p))?.number ?? null;
    resetSplit(st);
  });
}

function splitPart(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d) return splitDisk(ctx, st);
  splitGuide();
  const o = S.op.split;
  return wizFrame(ctx, o.steps, 1, {
    title: o.partTitle, why: o.partWhy,
    content: partPick(d, st.partition, splitWhy, (p) => {
      if (st.partition !== p.number) { st.partition = p.number; resetSplit(st); }
      ctx.rerender();
    }),
    foot: wizNav(ctx, {
      back: () => ctx.go('split/disk'),
      next: () => ctx.go('split/folders'),
      nextDisabled: st.partition == null || !part(d, st.partition) || !!splitWhy(d, part(d, st.partition)),
      nextTitle: T('パーティションを選んでください', 'Choose a partition'),
    }),
  });
}

function splitFolders(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return splitDisk(ctx, st);
  const o = S.op.split;
  const letter = p.volume?.letters?.[0] ?? '';
  const root = `${letter}\\`;
  guide.stick(
    guide.section(T('移せるフォルダ', 'Folders you can move'), guide.list([
      T('ドライブ直下のフォルダだけを選べます。中のサブフォルダごと移ります。', 'Only folders directly under the drive can be picked. Their subfolders move with them.'),
      T('System Volume Information・ごみ箱・隠しシステムフォルダは一覧に出ません。', 'System Volume Information, the Recycle Bin and hidden system folders are not listed.'),
      T('使用中のファイルや暗号化 (EFS) ファイルがあると、計画の確認で一覧されます。', 'Files that are in use or EFS-encrypted are listed when the plan is reviewed.'),
    ]), 'folder'));
  st.dirs ??= [];
  const key = `${st.disk}:${st.partition}:${letter}`;
  if (st.dirsKey !== key) {
    st.dirsKey = key; st.dirList = null; st.dirsErr = null;
    invoke('list_root_dirs', { letter })
      .then((doc) => { if (st.dirsKey !== key) return; st.dirList = doc.dirs ?? []; st.dirs = st.dirs.filter((x) => st.dirList.some((y) => y.name === x)); ctx.rerender(); })
      .catch((e) => { if (st.dirsKey !== key) return; st.dirsErr = String(e); ctx.rerender(); });
  }
  const count = h('span', { class: 'pos-unit' }, o.dirsCount(st.dirs.length));
  // toggling a folder edits in place: a full rerender would scroll back to the top
  const nextBtn = btn(S.common.next, {
    kind: 'primary', ic: 'arrowR', test: 'wiz-next', onclick: () => ctx.go('split/options'),
    disabled: !st.dirs.length, title: st.dirs.length ? '' : o.dirsPick,
  });
  const row = (x) => {
    const on = st.dirs.includes(x.name);
    const el = h('label', { class: `sm-dir${on ? ' on' : ''}`, 'data-test': `dir-${x.name}` },
      h('input', {
        type: 'checkbox', checked: on,
        onchange: (e) => {
          st.dirs = e.target.checked ? [...st.dirs, x.name] : st.dirs.filter((n) => n !== x.name);
          st.plan = null; st.planErr = null;
          el.classList.toggle('on', e.target.checked);
          count.textContent = o.dirsCount(st.dirs.length);
          nextBtn.disabled = !st.dirs.length;
          nextBtn.title = st.dirs.length ? '' : o.dirsPick;
        },
      }),
      icon('folder', 15), h('span', {}, x.name));
    return el;
  };
  let list;
  if (st.dirsErr) list = callout('danger', 'error', S.errors.loadFailed, st.dirsErr);
  else if (!st.dirList) list = h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading);
  else if (!st.dirList.length) list = callout('warn', 'warn', o.dirsNone, o.dirsNoneWhy);
  else list = h('div', {}, h('div', { class: 'plan-lbl' }, root, ' ', count), h('div', { class: 'sm-dirs' }, st.dirList.map(row)));
  return wizFrame(ctx, o.steps, 2, {
    title: o.dirsTitle, why: o.dirsWhy(root),
    content: h('div', {}, partLine(d, p), list),
    foot: [btn(S.common.back, { ic: 'arrowL', test: 'wiz-back', onclick: () => ctx.go('split/part') }), nextBtn],
  });
}

function splitOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p || !st.dirs?.length) return splitFolders(ctx, st);
  const o = S.op.split;
  guide.stick(
    guide.section(T('新しいパーティション', 'The new partition'), guide.list([
      T('大きさは「移すファイル + NTFS の管理領域 + 余裕 (10%、最低 1 GiB)」で決まります。', 'Its size is the files to move plus NTFS overhead plus headroom (10%, at least 1 GiB).'),
      T('ラベルを省略すると、最初に選んだフォルダの名前になります。', 'Without a label, it takes the name of the first folder you picked.'),
    ]), 'info'));
  st.letter ??= 'auto';
  const free = freeLetters(ctx.state);
  const labelIn = h('input', { class: 'pos-input', 'data-test': 'split-label', placeholder: o.labelPh(st.dirs[0]), value: st.label ?? '', maxlength: 32 });
  labelIn.addEventListener('input', () => { st.label = labelIn.value; st.plan = null; st.planErr = null; });
  const letterSel = h('select', { class: 'pos-input', 'data-test': 'split-letter' },
    h('option', { value: 'auto', selected: st.letter === 'auto' }, o.letterAuto),
    h('option', { value: 'none', selected: st.letter === 'none' }, o.letterNone),
    free.map((l) => h('option', { value: l, selected: st.letter === l }, `${l}:`)));
  letterSel.addEventListener('change', () => { st.letter = letterSel.value; st.plan = null; st.planErr = null; });
  return wizFrame(ctx, o.steps, 3, {
    title: o.optTitle, why: o.optWhy,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'pos-now' }, st.dirs.map((x) => `${p.volume?.letters?.[0] ?? ''}\\${x}`).join(', ')),
      h('div', { class: 'plan-lbl' }, o.label), labelIn,
      h('div', { class: 'plan-lbl' }, o.letter), letterSel),
    foot: wizNav(ctx, {
      back: () => ctx.go('split/folders'),
      next: () => ctx.go('split/plan'),
    }),
  });
}

function splitPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p || !st.dirs?.length) return splitFolders(ctx, st);
  const o = S.op.split;
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('縮小 → 作成 → フォルダごとの移動、の順に実行します。', 'Runs in order: shrink, create, then one move per folder.'),
      T('移せないファイルがあると、赤いチェックとその一覧が出ます。閉じるか別の場所へ移してから、もう一度確認してください。', 'Files that cannot be moved show as a red check and a list. Close or move them elsewhere, then check again.'),
    ]), 'info') +
    guide.note(T('各ステップはジャーナルに記録され、止まっても「中断した作業を再開」から続けられます。', 'Each step is recorded in the journal; if it stops, continue from "Resume interrupted work".')));
  const opts = () => ({
    dirs: st.dirs,
    label: st.label?.trim() || null,
    letter: st.letter && st.letter !== 'auto' && st.letter !== 'none' ? st.letter : null,
    noLetter: st.letter === 'none',
  });
  const args = () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) });
  return opPlan(ctx, 'split', {
    title: o.planTitle, stepIdx: 4, disk: d,
    back: () => ctx.go('split/options'),
    summary: (plan) => smSummary(d, plan),
    cmd: 'plan_split', args, runCmd: 'run_split', runArgs: args,
    runDesc: () => `partmove split ${st.disk} ${st.partition} ${st.dirs.map((x) => `--dir "${x}"`).join(' ')}`,
  });
}

// ============================ merge ==========================================

export function mergeScreen(ctx) {
  const st = ctx.state.merge;
  const sub = ctx.route.split('/')[1] ?? 'disk';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return mergePlan(ctx, st);
  if (sub === 'b') return mergeB(ctx, st);
  if (sub === 'a') return mergeA(ctx, st);
  return mergeDisk(ctx, st);
}

function mergeGuide() {
  guide.stick(
    guide.section(T('パーティションの結合とは', 'About merging partitions'), T('隣り合う 2 つのパーティションを 1 つにします。後ろ (B) のファイルは前 (A) の「_merged_<B のラベル>」フォルダへ移り、B を削除して A を広げます。', 'Turns two adjacent partitions into one. The files of the later one (B) move into a "_merged_<B\'s label>" folder on the earlier one (A); B is deleted and A extended.'), 'merge') +
    guide.section(T('条件', 'Requirements'), guide.list([
      T('A も B も NTFS のデータパーティションであること。', 'Both A and B are NTFS data partitions.'),
      T('B は A のすぐ後ろにあること (間は空き領域だけ)。', 'B lies right after A (only free space between).'),
      T('B のファイルが A の今の空きに収まること。', 'B\'s files fit in A\'s current free space.'),
    ]), 'check'));
}

function setA(d, st, p) {
  st.a = p.number;
  st.b = mergeNext(d, p)?.number ?? null;
  st.plan = null; st.planErr = null;
}

function mergeDisk(ctx, st) {
  mergeGuide();
  return diskPick(ctx, st, 'merge', mergeWhyA, (d) => {
    if (st.disk === d.number) return;
    st.disk = d.number;
    const a = (d.partitions ?? []).find((p) => !mergeWhyA(d, p));
    if (a) setA(d, st, a); else { st.a = null; st.b = null; st.plan = null; st.planErr = null; }
  });
}

function mergeA(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d) return mergeDisk(ctx, st);
  mergeGuide();
  const o = S.op.merge;
  const a = part(d, st.a);
  return wizFrame(ctx, o.steps, 1, {
    title: o.aTitle, why: o.aWhy,
    content: partPick(d, st.a, mergeWhyA, (p) => { setA(d, st, p); ctx.rerender(); }),
    foot: wizNav(ctx, {
      back: () => ctx.go('merge/disk'),
      next: () => ctx.go('merge/b'),
      nextDisabled: !a || !!mergeWhyA(d, a), nextTitle: T('パーティションを選んでください', 'Choose a partition'),
    }),
  });
}

function mergeB(ctx, st) {
  const d = disk(ctx, st.disk);
  const a = part(d, st.a);
  if (!d || !a) return mergeDisk(ctx, st);
  mergeGuide();
  const o = S.op.merge;
  const b = mergeNext(d, a);
  const why = b ? mergeWhyB(d, b) : o.noNext;
  if (b && !why) st.b = b.number;
  const folder = `_merged_${(b?.volume?.label ?? '').trim() || b?.number}`;
  const grown = b ? Math.floor((b.start + b.length - a.start) / MiB) * MiB : 0;
  return wizFrame(ctx, o.steps, 2, {
    title: o.bTitle, why: o.bWhy,
    content: h('div', {},
      partLine(d, a, T(' — 残す側 (A)', ' — keep (A)')),
      b ? h('div', { class: 'pos-now' }, `#${b.number} ${b.volume?.letters?.[0] ?? S.kind[b.kind] ?? b.type_name} (${fmtBytes(b.length)}${b.volume?.fs ? ` · ${b.volume.fs}` : ''}${b.volume?.label ? ` · ${b.volume.label}` : ''})${T(' — 結合する側 (B)', ' — merge in (B)')}`) : null,
      why
        ? callout('danger', 'error', why)
        : h('div', {},
            callout('warn', 'warn', o.bWhat(b.number, a.number, `${a.volume?.letters?.[0] ?? `#${a.number}`}\\${folder}`), `${o.bGrow(a.number, fmtBytes(grown))} ${o.bExact}`))),
    foot: wizNav(ctx, {
      back: () => ctx.go('merge/a'),
      next: () => ctx.go('merge/plan'),
      nextDisabled: !!why, nextTitle: why ?? '',
    }),
  });
}

function mergePlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const a = part(d, st.a);
  const b = part(d, st.b);
  if (!d || !a || !b) return mergeDisk(ctx, st);
  const o = S.op.merge;
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('ファイルの移動 → B の削除 → A の拡張、の順に実行します。', 'Runs in order: move the files, delete B, extend A.'),
      T('B を削除するのは、すべてのファイルを移し終えてからです。', 'B is deleted only after every file has moved.'),
    ]), 'info') +
    guide.note(T('各ステップはジャーナルに記録され、止まっても「中断した作業を再開」から続けられます。', 'Each step is recorded in the journal; if it stops, continue from "Resume interrupted work".')));
  const args = () => ({ disk: st.disk, a: st.a, b: st.b, allowSystem: allowSystem(d) });
  return opPlan(ctx, 'merge', {
    title: o.planTitle, stepIdx: 3, disk: d,
    back: () => ctx.go('merge/b'),
    summary: (plan) => smSummary(d, plan),
    cmd: 'plan_merge', args, runCmd: 'run_merge', runArgs: args,
    runDesc: () => `partmove merge ${st.disk} ${st.a} ${st.b}`,
  });
}
