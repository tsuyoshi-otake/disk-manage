// Per-partition / per-disk operation flows wired to the home action bar
// (#11 create/delete/format, #12 resize, #15 properties, #16 convert,
// #17 copy, #18 wipe/recover). All share the plan -> checks -> typed confirm
// -> run -> done pattern of wizards.js; the CLI's checks stay authoritative.
import { S, T } from './strings.js';
import { icon, iconHtml } from './icons.js';
import { fmtBytes, fmtMiB, pct } from './fmt.js';
import * as guide from './guide.js';
import {
  h, chip, btn, callout, diskBar, partTable, toggleCard, radioDiskCard,
  confirmDialog, confirmDiskDialog, simpleDialog, pageHeader, diskMeta,
  segmentsOf, freeExtents,
} from './components.js';
import { invoke, isMock } from './backend.js';
import { wizFrame, wizNav, runScreen, doneScreen, askConfirm, movable, pseudoDisk } from './wizards.js';
import { checkRows } from './alloc.js';

const MiB = 1 << 20;

export function disk(ctx, n) {
  return (ctx.state.disks ?? []).find((d) => d.number === n);
}
function part(d, n) {
  return (d?.partitions ?? []).find((p) => p.number === n);
}
function allowSystem(d) {
  return d?.system === true;
}
// letters already taken anywhere, and the ones still free
export function usedLetters(state) {
  const s = new Set();
  for (const d of state.disks ?? []) {
    for (const p of d.partitions ?? []) for (const l of p.volume?.letters ?? []) s.add(l[0].toUpperCase());
  }
  return s;
}
export function freeLetters(state) {
  const used = usedLetters(state);
  return 'DEFGHIJKLMNOPQRSTUVWXYZAB'.split('').filter((c) => !used.has(c));
}

// ---------- shared plan stage ---------------------------------------------

// One cached dry-run per key; render() paints the caller's summary plus the
// CLI's check list (remedy buttons come from checkRows), and the foot advances
// through the typed-confirmation gate into the run.
export function opPlan(ctx, kind, { title, stepIdx, summary, cmd, args, runCmd, runArgs, runDesc, disk, strongConfirm, confirm, back }) {
  const st = ctx.state[kind];
  guide.stick(
    guide.section(T('計画の確認', 'Review the plan'), T('ここまではまだ何も書き込んでいません。下の内容は実行するコマンドの「試し実行」の結果です。', 'Nothing has been written yet. What follows is the result of a dry run of the command that will run.'), 'info') +
    guide.section(T('チェックの見方', 'Reading the checks'), guide.list([
      T('緑は問題なし、黄は注意、赤は実行できない理由です。', 'Green means OK, yellow is a caution, red is a reason it cannot run.'),
      T('赤い項目にボタンがあれば、そこから直してもう一度確認できます。', 'If a red item has a button, you can fix it there and check again.'),
      T('「確認へ進む」の後、確認の入力をしてから実行されます。', 'After "Continue to confirm", it runs once you type the confirmation.'),
    ]), 'shield'));
  const body = h('div', {}, h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading));
  const foot = h('div', { class: 'wiz-foot' });
  const recheck = () => { st.plan = null; st.planErr = null; ctx.rerender(); };
  const startRun = () => {
    ctx.beginRun(kind, runDesc());
    ctx.go(`${kind === 'recover' ? 'recover' : kind}/run`);
    invoke(runCmd, runArgs()).catch((e) => ctx.runError(String(e)));
  };
  const render = () => {
    if (st.planErr) {
      body.replaceChildren(
        callout('danger', 'error', S.errors.loadFailed, st.planErr),
        h('div', { class: 'mt' }, btn(S.common.back, { ic: 'arrowL', onclick: back })));
      return;
    }
    const plan = st.plan;
    if (!plan) return;
    const checks = plan.checks ?? [];
    const ok = !plan.blocked && !checks.some((c) => c.status === 'fail');
    // replaceChildren does not skip nulls (it would print "null"): filter first
    body.replaceChildren(...[
      summary(plan),
      checks.length ? h('div', { class: 'plan-lbl' }, T('実行前のチェック', 'Pre-run checks')) : null,
      checks.length ? h('div', { class: 'ck-list' }, checkRows(ctx, checks, recheck)) : null,
      checks.length
        ? (ok ? callout('safe', 'shield', S.alloc.chkOkAll)
              : callout('danger', 'error', S.alloc.blockedTitle, S.alloc.blockedBody))
        // a blocked plan with no check list (schedule decisions): show the
        // CLI's own refusal text so the reason still reaches the user
        : plan.blocked ? callout('danger', 'error', S.alloc.blockedTitle, plan.blocked) : null].filter(Boolean));
    foot.replaceChildren(...wizNav(ctx, {
      back, nextLabel: T('確認へ進む', 'Continue to confirm'),
      next: () => (confirm
        ? confirm(startRun)
        : strongConfirm
          ? confirmDiskDialog({ disk, onOk: startRun })
          : askConfirm(ctx, disk, S.op[kind].confirm, startRun)),
      nextDisabled: !ok, nextTitle: ok ? '' : T('赤い項目を直してから進んでください', 'Fix the red items before continuing'),
    }));
  };
  const curGen = (st._gen = (st._gen ?? 0) + 1);
  if (st.plan || st.planErr) render();
  else {
    invoke(cmd, args())
      .then((plan) => { st.plan = plan; st.planErr = null; if (st._gen === curGen) render(); })
      .catch((e) => { st.planErr = String(e); if (st._gen === curGen) render(); });
  }
  return wizFrame(ctx, S.op[kind].steps, stepIdx, { title, content: body, foot });
}

// a small "this is the partition we touch" card used by the plan summaries
export function partLine(d, p, extra = '') {
  const v = p.volume ?? {};
  return h('div', { class: 'disk-mini' },
    h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)),
    diskBar(d, { selected: p.number }),
    h('div', { class: 'pos-now' },
      `#${p.number} ${v.letters?.[0] ?? p.type_name} (${fmtBytes(p.length)}${v.fs ? ` · ${v.fs}` : ''}${v.label ? ` · ${v.label}` : ''})${extra}`));
}

// ============================ #11 作成 ======================================

export function createScreen(ctx) {
  const st = ctx.state.create;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return createPlan(ctx, st);
  return createOptions(ctx, st);
}

function createOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d || !st.seg) return h('span');
  const o = S.op.create;
  guide.stick(
    guide.section(T('パーティションの作成', 'Create a partition'), T('空き領域に新しいパーティションを作ります。種類・ファイルシステム・ドライブ文字は CLI のチェックが最終判断します。', 'Creates a new partition in free space. The CLI checks have the final say on the type, file system and drive letter.'), 'plus') +
    guide.note(T('「自動」のドライブ文字は Windows が割り当てます。MSR にはファイルシステムとドライブ文字を付けられません。', 'With "Automatic", Windows assigns the drive letter. An MSR partition cannot have a file system or a drive letter.'))
  );
  const free = freeLetters(ctx.state);
  const sizeNum = h('input', { class: 'pos-input', type: 'number', min: 1, max: Math.floor(st.seg.length / MiB), step: 1, value: Math.floor((st.size ?? st.seg.length) / MiB), 'data-test': 'create-size' });
  const slider = h('input', { class: 'pos-slider', type: 'range', min: MiB, max: st.seg.length - (st.seg.length % MiB), step: MiB, value: st.size ?? st.seg.length - (st.seg.length % MiB) });
  const fsSel = h('select', { class: 'pos-input', 'data-test': 'create-fs' },
    ['ntfs', 'fat32', 'exfat', 'none'].map((f) => h('option', { value: f, selected: st.fs === f }, f === 'none' ? o.fsNone : f.toUpperCase())));
  const labelIn = h('input', { class: 'pos-input', 'data-test': 'create-label', placeholder: o.labelPh, value: st.label ?? '' });
  const letterSel = h('select', { class: 'pos-input', 'data-test': 'create-letter' },
    h('option', { value: 'auto', selected: !st.letter || st.letter === 'auto' }, o.letterAuto),
    h('option', { value: 'none', selected: st.letter === 'none' }, o.letterNone),
    free.map((l) => h('option', { value: l, selected: st.letter === l }, `${l}:`)));
  const typeCards = ['data', 'recovery', 'esp', 'msr'].map((t) => toggleCard({
    title: o[`type${t[0].toUpperCase() + t.slice(1)}`],
    desc: o[`type${t[0].toUpperCase() + t.slice(1)}Desc`],
    checked: st.ptype === t, flag: `type-${t}`,
    onchange: () => { st.ptype = t; if (t === 'msr') { st.fs = 'none'; st.letter = 'none'; } else if (st.fs === 'none') st.fs = 'ntfs'; ctx.rerender(); },
  }));
  const sync = () => {
    const maxMiB = Math.floor(st.seg.length / MiB);
    let v = Math.max(1, Math.min(maxMiB, Math.round(Number(sizeNum.value) || 1)));
    st.size = v * MiB; st.plan = null;
    sizeNum.value = v; slider.value = st.size;
  };
  sizeNum.addEventListener('change', sync);
  slider.addEventListener('input', () => { st.size = Number(slider.value); st.plan = null; sizeNum.value = Math.round(st.size / MiB); });
  fsSel.addEventListener('change', () => { st.fs = fsSel.value; st.plan = null; ctx.rerender(); });
  labelIn.addEventListener('input', () => { st.label = labelIn.value; st.plan = null; });
  letterSel.addEventListener('change', () => { st.letter = letterSel.value; st.plan = null; ctx.rerender(); });
  const noFs = st.ptype === 'msr' || st.fs === 'none';
  fsSel.disabled = st.ptype === 'msr';
  letterSel.disabled = st.ptype === 'msr';
  if (st.size == null) st.size = st.seg.length - (st.seg.length % MiB);
  return wizFrame(ctx, o.steps, 0, {
    title: o.title, why: o.why,
    content: h('div', {},
      h('div', { class: 'pos-now' }, T(`ディスク ${d.number} (${d.model}) の空き領域 ${fmtBytes(st.seg.length)} (${fmtMiB(st.seg.start)} から)`, `${fmtBytes(st.seg.length)} of free space on Disk ${d.number} (${d.model}), starting at ${fmtMiB(st.seg.start)}`)),
      h('div', { class: 'pos-row' }, h('span', { class: 'pos-lab' }, o.sizeHint), sizeNum, h('span', { class: 'pos-unit' }, 'MiB')),
      slider,
      h('div', { class: 'plan-lbl' }, o.type),
      h('div', { class: 'tgl-list' }, typeCards),
      h('div', { class: 'plan-lbl' }, o.fs), fsSel,
      noFs ? null : h('div', {},
        h('div', { class: 'plan-lbl' }, o.label), labelIn,
        h('div', { class: 'plan-lbl' }, o.letter), letterSel)),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: () => ctx.go('create/plan'),
      nextDisabled: !(st.size >= MiB), nextTitle: T('サイズを決めてください', 'Choose a size'),
    }),
  });
}

function createPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d || !st.seg) return createOptions(ctx, st);
  const o = S.op.create;
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('新しい一意 GUID のパーティションを書き込み、フォーマットしてドライブ文字を割り当てます。', 'Writes a partition with a new unique GUID, formats it and assigns a drive letter.'),
      T('「実行する」を押すと、書き込み先の確認があります。', 'When you press "Run", you are asked to confirm the target.'),
    ]), 'info')
  );
  const opts = () => ({
    size: st.size, offset: st.seg.start, ptype: st.ptype, fs: st.fs,
    label: st.label?.trim() || null,
    letter: st.letter && st.letter !== 'auto' && st.letter !== 'none' ? st.letter : null,
    noLetter: st.letter === 'none',
  });
  return opPlan(ctx, 'create', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('create/options'),
    summary: (plan) => {
      const before = pseudoDisk(d, d.usable_start, d.usable_end, d.partitions);
      const after = pseudoDisk(d, d.usable_start, d.usable_end,
        [...(d.partitions ?? []), { number: plan.partition ?? 0, kind: st.ptype === 'data' ? 'basic' : st.ptype, start: plan.start ?? st.seg.start, length: plan.length ?? st.size, type_name: plan.type_name, moved: false }]);
      const items = [
        T(`#${plan.partition ?? '?'} (${plan.type_name ?? st.ptype}) を ${fmtMiB(plan.start ?? st.seg.start)} に ${fmtBytes(plan.length ?? st.size)} で作成します。`, `Creates #${plan.partition ?? '?'} (${plan.type_name ?? st.ptype}) at ${fmtMiB(plan.start ?? st.seg.start)} with a size of ${fmtBytes(plan.length ?? st.size)}.`),
        st.fs !== 'none' ? T(`${st.fs.toUpperCase()} でフォーマットします${st.label ? ` (ラベル: ${st.label})` : ''}。`, `Formats it as ${st.fs.toUpperCase()}${st.label ? ` (label: ${st.label})` : ''}.`) : T('フォーマットはしません。', 'Does not format it.'),
        plan.letter && plan.letter !== 'none' ? T(`ドライブ文字: ${plan.letter}`, `Drive letter: ${plan.letter}`) : T('ドライブ文字は割り当てません。', 'Does not assign a drive letter.'),
      ];
      return h('div', {},
        h('div', { class: 'plan-lbl' }, T(`変更前 — ${S.common.diskN(d.number)}`, `Before — ${S.common.diskN(d.number)}`)), diskBar(before, {}),
        h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
        h('div', { class: 'plan-lbl' }, T('変更後', 'After')), diskBar(after, {}),
        h('ol', { class: 'plan-list' }, items.map((t) => h('li', {}, t))));
    },
    cmd: 'plan_create', args: () => ({ disk: st.disk, opts: opts(), allowSystem: allowSystem(d) }),
    runCmd: 'run_create', runArgs: () => ({ disk: st.disk, opts: opts(), allowSystem: allowSystem(d) }),
    runDesc: () => `partmove create ${st.disk} --size ${st.size}`,
  });
}

// ============================ #11 削除 / フォーマット =======================

export function deleteScreen(ctx) {
  const st = ctx.state.delete;
  const sub = ctx.route.split('/')[1] ?? 'plan';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.delete;
  guide.stick(
    guide.section(T('削除するとどうなるか', 'What deleting does'), T('構成情報から消えるだけで、データ本体は残ります。間違えたときは「削除パーティションの復元」で戻せることがあります。', 'Only the partition table entry is removed; the data itself stays. If it was a mistake, "Recover deleted partitions" may bring it back.'), 'info') +
    guide.warn(T('削除したあとは、その領域は新しいパーティションや拡張に使えます。', 'After deleting, the space can be used for a new partition or to extend another one.'))
  );
  return opPlan(ctx, 'delete', {
    title: o.planTitle, stepIdx: 0, disk: d,
    back: () => ctx.go('home'),
    summary: (plan) => h('div', {},
      partLine(d, p),
      callout('warn', 'warn', T(`#${p.number} ${p.volume?.letters?.[0] ?? ''} を削除します`, `#${p.number} ${p.volume?.letters?.[0] ?? ''} will be deleted`), T('パーティションとそのファイルシステムの登録が消え、領域は未割り当てになります。', 'The partition and its file system are removed from the table, and the space becomes unallocated.'))),
    cmd: 'plan_delete', args: () => ({ disk: st.disk, partition: st.partition, allowSystem: allowSystem(d) }),
    runCmd: 'run_delete', runArgs: () => ({ disk: st.disk, partition: st.partition, allowSystem: allowSystem(d) }),
    runDesc: () => `partmove delete ${st.disk} ${st.partition}`,
  });
}

export function formatScreen(ctx) {
  const st = ctx.state.format;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return formatPlan(ctx, st);
  return formatOptions(ctx, st);
}

function formatOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.format;
  guide.stick(
    guide.section(T('フォーマットとは', 'About formatting'), T('ファイルシステムを新しく書き込みます。クイックは管理領域だけ、完全フォーマットは全セクタを走査します。', 'Writes a new file system. A quick format writes only the metadata; a full format scans every sector.'), 'info') +
    guide.warn(T('今あるファイルは新しいファイルシステムからは見えなくなります。', 'Existing files will no longer be visible in the new file system.'))
  );
  if (st.fs == null) st.fs = (p.volume?.fs ?? 'NTFS').toLowerCase();
  const fsSel = h('select', { class: 'pos-input', 'data-test': 'format-fs' },
    ['ntfs', 'fat32', 'exfat'].map((f) => h('option', { value: f, selected: st.fs === f }, f.toUpperCase())));
  const labelIn = h('input', { class: 'pos-input', 'data-test': 'format-label', placeholder: p.volume?.label || o.labelPh, value: st.label ?? '' });
  fsSel.addEventListener('change', () => { st.fs = fsSel.value; st.plan = null; });
  labelIn.addEventListener('input', () => { st.label = labelIn.value; st.plan = null; });
  return wizFrame(ctx, o.steps, 0, {
    title: o.title, why: o.why,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'plan-lbl' }, o.fs), fsSel,
      h('div', { class: 'plan-lbl' }, o.label), labelIn,
      h('div', { class: 'tgl-list', style: 'margin-top:12px' },
        toggleCard({ title: o.full, desc: o.fullDesc, checked: !!st.full, flag: 'full', onchange: (v) => { st.full = v; ctx.rerender(); } }))),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: () => ctx.go('format/plan'),
    }),
  });
}

function formatPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return formatOptions(ctx, st);
  const o = S.op.format;
  const opts = () => ({ fs: st.fs ?? 'ntfs', label: st.label?.trim() || null, full: !!st.full });
  return opPlan(ctx, 'format', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('format/options'),
    summary: (plan) => h('div', {},
      partLine(d, p),
      h('ol', { class: 'plan-list' }, [
        T(`#${p.number} を ${opts().fs.toUpperCase()} でフォーマットします${opts().full ? ' (完全) ' : ' (クイック) '}。`, `Formats #${p.number} as ${opts().fs.toUpperCase()}${opts().full ? ' (full)' : ' (quick)'}.`),
        opts().label ? T(`ラベル: ${opts().label}`, `Label: ${opts().label}`) : null,
        T('今あるファイルは見えなくなります。', 'Existing files will no longer be visible.'),
      ].filter(Boolean).map((t) => h('li', {}, t)))),
    cmd: 'plan_format', args: () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) }),
    runCmd: 'run_format', runArgs: () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) }),
    runDesc: () => `partmove format ${st.disk} ${st.partition} --fs ${opts().fs}`,
  });
}

// ============================ #12 縮小・拡張 ================================

export function resizeScreen(ctx) {
  const st = ctx.state.resize;
  const sub = ctx.route.split('/')[1] ?? 'size';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return resizePlan(ctx, st);
  return resizeSize(ctx, st);
}

// a --size-less dry-run returns the bounds (min_length/max_length) in the plan
function resizeSize(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.resize;
  guide.stick(
    guide.section(T('縮小・拡張の範囲', 'Shrink and extend limits'), guide.list([
      T('「最小」はファイルが置かれている末尾まで (これより小さくはできません)。', '"Min" ends where the last file sits (it cannot get any smaller).'),
      T('「最大」は直後の空き領域の末尾までです。', '"Max" reaches the end of the free space right after it.'),
      T('NTFS のボリュームだけが対象です。', 'Only NTFS volumes are supported.'),
    ]), 'info') +
    guide.note(T('直後に空きがない場合は、「パーティションを移動」で空きを作ってから拡張してください。', 'If there is no free space right after it, make some with "Move partition" first, then extend.'))
  );
  const num = h('input', { class: 'pos-input', type: 'number', step: 1, 'data-test': 'resize-num' });
  const slider = h('input', { class: 'pos-slider', type: 'range', step: MiB, 'data-test': 'resize-slider' });
  const sum = h('div', { class: 'pos-sum' });
  const rangeLine = h('div', { class: 'pos-ranges' });
  const blockedBox = h('div', {});
  const nextBtn = btn(S.common.next, { kind: 'primary', ic: 'arrowR', test: 'wiz-next', onclick: () => ctx.go('resize/plan') });
  const paint = () => {
    const min = st.bounds?.min ?? null;
    const max = st.bounds?.max ?? null;
    blockedBox.replaceChildren(...(st.probeErr ? [callout('danger', 'error', S.errors.loadFailed, st.probeErr)] : []));
    if (min == null || max == null) {
      num.disabled = slider.disabled = nextBtn.disabled = true;
      rangeLine.replaceChildren(h('span', { class: 'pos-range' },
        st.probeErr ? '' : st.bounds ? S.op.resize.noShrink : o.probe));
      return;
    }
    num.disabled = slider.disabled = false;
    num.min = Math.ceil(min / MiB); num.max = Math.floor(max / MiB);
    slider.min = Math.floor(min / MiB) * MiB; slider.max = Math.floor(max / MiB) * MiB;
    if (st.size == null || st.size < min || st.size > max || st.size % MiB !== 0) st.size = p.length >= min && p.length <= max ? p.length : min;
    num.value = Math.round(st.size / MiB); slider.value = st.size;
    const diff = st.size - p.length;
    sum.innerHTML = diff === 0
      ? T(`<b>${fmtBytes(st.size)}</b> — 現在と同じサイズです`, `<b>${fmtBytes(st.size)}</b> — same as the current size`)
      : `<b>${fmtBytes(st.size)}</b> — ${diff > 0 ? T(`${fmtBytes(diff)} 拡張します`, `extends by ${fmtBytes(diff)}`) : T(`${fmtBytes(-diff)} 縮小します`, `shrinks by ${fmtBytes(-diff)}`)}`;
    rangeLine.replaceChildren(
      h('span', { class: 'pos-range' }, `${o.sizeMin}: ${fmtBytes(min)}`),
      h('span', { class: 'pos-range' }, `${o.sizeMax}: ${fmtBytes(max)}`),
      max <= p.length ? h('span', { class: 'pos-range', style: 'color:var(--warn);background:var(--warn-soft)' }, o.noExtend) : null);
    nextBtn.disabled = diff === 0;
    nextBtn.title = nextBtn.disabled ? T('現在と違うサイズを選んでください', 'Choose a size different from the current one') : '';
  };
  num.addEventListener('change', () => { st.size = Math.round(Number(num.value) * MiB); st.plan = null; paint(); });
  slider.addEventListener('input', () => { st.size = Number(slider.value); st.plan = null; paint(); });
  const key = `${st.disk}:${st.partition}`;
  if (st.boundsKey !== key) {
    st.boundsKey = key; st.bounds = null; st.probeErr = null; st.size = null;
    invoke('plan_resize', { disk: st.disk, partition: st.partition, size: null, allowSystem: allowSystem(d) })
      .then((plan) => {
        const min = plan.min_length ?? null;
        const max = plan.max_length ?? null;
        // the fs check failing means shrink bounds are unavailable entirely
        const fsOk = !(plan.checks ?? []).some((c) => c.id === 'fs' && c.status === 'fail');
        st.bounds = fsOk ? { min: min ?? p.length, max: max ?? p.length } : { min: null, max: null };
        if (!fsOk) st.probeErr = null;
        st.blockedPlan = plan;
        ctx.rerender();
      })
      .catch((e) => { st.probeErr = String(e); ctx.rerender(); });
  }
  if (st.blockedPlan?.blocked && st.bounds && st.bounds.min == null) {
    // shrink is impossible (fs/bitlocker): show the CLI's checks instead of a slider
    blockedBox.replaceChildren(
      callout('danger', 'error', S.alloc.blockedTitle, S.alloc.blockedBody),
      h('div', { class: 'ck-list' }, checkRows(ctx, st.blockedPlan.checks ?? [], () => { st.boundsKey = null; ctx.rerender(); })));
  }
  setTimeout(paint, 0);
  return wizFrame(ctx, o.steps, 0, {
    title: o.sizeTitle, why: o.sizeWhy,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'pos-row' }, h('span', { class: 'pos-lab' }, o.sizeHint), num, h('span', { class: 'pos-unit' }, 'MiB')),
      slider, rangeLine, sum, blockedBox),
    foot: [btn(S.common.back, { ic: 'arrowL', onclick: () => ctx.go('home') }), nextBtn],
  });
}

function resizePlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p || st.size == null) return resizeSize(ctx, st);
  const o = S.op.resize;
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('縮小はファイルシステムとパーティションをいっしょに小さくします。', 'Shrinking makes the file system and the partition smaller together.'),
      T('休止ファイルや復元ポイントが邪魔をするときは、対処ボタンが出ます。', 'If the hibernation file or restore points are in the way, a button to deal with them appears.'),
    ]), 'info')
  );
  const dir = st.size < p.length ? T('縮小', 'Shrinks') : T('拡張', 'Extends');
  return opPlan(ctx, 'resize', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('resize/size'),
    summary: (plan) => {
      const before = pseudoDisk(d, d.usable_start, d.usable_end, d.partitions);
      const after = pseudoDisk(d, d.usable_start, d.usable_end,
        (d.partitions ?? []).map((q) => q.number === p.number ? { ...q, length: plan.new_length ?? st.size, moved: true } : q));
      return h('div', {},
        h('div', { class: 'plan-lbl' }, T(`変更前 — ${S.common.diskN(d.number)}`, `Before — ${S.common.diskN(d.number)}`)), diskBar(before, {}),
        h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
        h('div', { class: 'plan-lbl' }, T('変更後', 'After')), diskBar(after, {}),
        h('ol', { class: 'plan-list' }, [
          h('li', {}, T(`#${p.number} ${p.volume?.letters?.[0] ?? ''} を ${fmtBytes(p.length)} から ${fmtBytes(plan.new_length ?? st.size)} へ${dir}します。`, `${dir} #${p.number} ${p.volume?.letters?.[0] ?? ''} from ${fmtBytes(p.length)} to ${fmtBytes(plan.new_length ?? st.size)}.`)),
          plan.free_after ? h('li', {}, T(`直後の空き: ${fmtBytes(plan.free_after)}`, `Free space right after it: ${fmtBytes(plan.free_after)}`)) : null,
        ]));
    },
    cmd: 'plan_resize', args: () => ({ disk: st.disk, partition: st.partition, size: st.size, allowSystem: allowSystem(d) }),
    runCmd: 'run_resize', runArgs: () => ({ disk: st.disk, partition: st.partition, size: st.size, allowSystem: allowSystem(d) }),
    runDesc: () => `partmove resize ${st.disk} ${st.partition} --size ${st.size}`,
  });
}

// ============================ #17 コピー ====================================

export function copyScreen(ctx) {
  const st = ctx.state.copy;
  const sub = ctx.route.split('/')[1] ?? 'target';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'options') return copyOptions(ctx, st);
  if (sub === 'plan') return copyPlan(ctx, st);
  return copyTarget(ctx, st);
}

// free space big enough for the copy (its full length when not growing)
function copyNeed(st, d) {
  return Math.max(st.srcLen ?? 0, st.size ?? st.srcLen ?? 0);
}
export function copyTargets(ctx, st) {
  const src = disk(ctx, st.disk);
  return (ctx.state.disks ?? []).map((d) => {
    if (d.error) return { d, ok: false, why: d.error };
    if (d.number === st.disk) return { d, ok: false, why: S.op.copy.dstSame };
    if (d.style !== 'gpt') return { d, ok: false, why: S.op.copy.dstNoGpt };
    if (src && d.sector_size !== src.sector_size) return { d, ok: false, why: S.op.copy.dstSector };
    const gap = freeExtents(d).some((e) => e.length >= copyNeed(st, d));
    return { d, ok: gap, why: gap ? null : S.op.copy.dstNoSpace };
  });
}

function copyTarget(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.copy;
  guide.stick(
    guide.section(T('パーティションのコピー', 'Copy a partition'), T('中身ごと別のディスクの空き領域へ複製します。新しい GUID の別パーティションになるので、ブート項目はそのままです。', 'Duplicates the partition with its contents into free space on another disk. The copy is a separate partition with a new GUID, so boot entries are unaffected.'), 'copy') +
    guide.section(T('コピー先の条件', 'Destination requirements'), guide.list([
      T('空き領域がコピー元のサイズ以上ある GPT ディスク。', 'A GPT disk with at least as much free space as the source size.'),
      T('コピー元と同じセクターサイズ。', 'The same sector size as the source.'),
      T('コピー先の空き領域だけを使い、既存の内容は触りません。', 'Only free space on the destination is used; existing content is left alone.'),
    ]), 'check')
  );
  st.srcLen = p.length;
  const cards = copyTargets(ctx, st).map(({ d: t, ok, why }) =>
    radioDiskCard(t, {
      checked: st.dst === t.number, disabled: !ok, reason: why,
      onclick: () => { st.dst = t.number; st.plan = null; ctx.rerender(); },
      extra: diskBar(t, {}),
    }));
  return wizFrame(ctx, o.steps, 0, {
    title: o.dstTitle, why: o.dstWhy,
    content: h('div', {},
      partLine(d, p, T(' — コピー元', ' — source')),
      h('div', { class: 'dcard-list' }, cards)),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: () => ctx.go('copy/options'),
      nextDisabled: st.dst == null, nextTitle: T('コピー先を選んでください', 'Choose a destination'),
    }),
  });
}

function copyOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  const dst = disk(ctx, st.dst);
  if (!d || !p || !dst) return copyTarget(ctx, st);
  const o = S.op.copy;
  guide.stick(guide.section(T('オプションについて', 'About the options'), T('VSS スナップショット経由なら開いているファイルも整合してコピーされます。通常は既定のままで大丈夫です。', 'Through a VSS snapshot, open files are copied consistently too. The defaults are usually fine.'), 'info'));
  const maxFree = Math.max(0, ...freeExtents(dst).map((e) => e.length));
  const ntfs = p.volume?.fs === 'NTFS';
  const free = freeLetters(ctx.state);
  const letterSel = h('select', { class: 'pos-input', 'data-test': 'copy-letter' },
    h('option', { value: 'none', selected: !st.letter || st.letter === 'none' }, o.letterNone),
    free.map((l) => h('option', { value: l, selected: st.letter === l }, `${l}:`)));
  letterSel.addEventListener('change', () => { st.letter = letterSel.value; st.plan = null; });
  const sizeNum = h('input', { class: 'pos-input', type: 'number', min: Math.ceil(p.length / MiB), max: Math.floor(maxFree / MiB), step: 1, 'data-test': 'copy-size' });
  const slider = h('input', { class: 'pos-slider', type: 'range', min: p.length - (p.length % MiB), max: maxFree - (maxFree % MiB), step: MiB });
  const grow = h('input', { type: 'checkbox', checked: st.grow, 'data-test': 'copy-grow' });
  const sizeBox = h('div', {});
  const paintSize = () => {
    if (!st.grow) { sizeBox.replaceChildren(); return; }
    if (st.size == null || st.size < p.length || st.size > maxFree) st.size = p.length;
    sizeNum.value = Math.round(st.size / MiB); slider.value = st.size;
    sizeBox.replaceChildren(
      h('div', { class: 'pos-row' }, h('span', { class: 'pos-lab' }, o.sizeHint), sizeNum, h('span', { class: 'pos-unit' }, 'MiB')),
      slider);
  };
  grow.addEventListener('change', () => { st.grow = grow.checked; if (!st.grow) st.size = null; st.plan = null; ctx.rerender(); });
  sizeNum.addEventListener('change', () => { st.size = Math.round(Number(sizeNum.value) * MiB); st.plan = null; paintSize(); });
  slider.addEventListener('input', () => { st.size = Number(slider.value); st.plan = null; paintSize(); });
  return wizFrame(ctx, o.steps, 1, {
    title: o.optTitle, why: o.optWhy,
    content: h('div', {},
      h('div', { class: 'tgl-list' },
        toggleCard({ title: o.sizeGrow, desc: T(`最大 ${fmtBytes(maxFree)} まで (コピー先の空き)`, `Up to ${fmtBytes(maxFree)} (free space on the destination)`), checked: !!st.grow, flag: 'grow', onchange: (v) => { st.grow = v; if (!v) st.size = null; ctx.rerender(); } }),
        ntfs ? toggleCard({ title: o.noVss, desc: o.noVssDesc, badge: S.badge.notRecommended, badgeCls: 'warn', checked: !!st.noVss, flag: 'no-vss', onchange: (v) => { st.noVss = v; ctx.rerender(); } }) : null,
        toggleCard({ title: o.noVerify, desc: o.noVerifyDesc, badge: S.badge.notRecommended, badgeCls: 'warn', checked: !!st.noVerify, flag: 'no-verify', onchange: (v) => { st.noVerify = v; ctx.rerender(); } }),
        toggleCard({ title: o.strictWriters, desc: o.strictWritersDesc, checked: !!st.strictWriters, flag: 'strict-writers', onchange: (v) => { st.strictWriters = v; ctx.rerender(); } })),
      sizeBox,
      h('div', { class: 'plan-lbl' }, o.letter), letterSel),
    foot: wizNav(ctx, {
      back: () => ctx.go('copy/target'),
      next: () => ctx.go('copy/plan'),
    }),
  });
}

function copyPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  const dst = disk(ctx, st.dst);
  if (!d || !p || !dst) return copyTarget(ctx, st);
  const o = S.op.copy;
  const opts = () => ({
    size: st.grow ? st.size : null,
    letter: st.letter && st.letter !== 'none' ? st.letter : null,
    noVss: !!st.noVss, noVerify: !!st.noVerify, strictWriters: !!st.strictWriters,
  });
  return opPlan(ctx, 'copy', {
    title: o.planTitle, stepIdx: 2, disk: dst,
    back: () => ctx.go('copy/options'),
    summary: (plan) => {
      const before = pseudoDisk(dst, dst.usable_start, dst.usable_end, dst.partitions);
      const after = pseudoDisk(dst, dst.usable_start, dst.usable_end,
        [...(dst.partitions ?? []), { number: plan.partition ?? 0, kind: 'basic', start: plan.start ?? 0, length: plan.length ?? st.srcLen, type_name: p.type_name }]);
      const items = [
        T(`#${st.partition} ${p.volume?.letters?.[0] ?? ''} (${fmtBytes(st.srcLen)}) をディスク ${dst.number} の空き領域へコピーします。`, `Copies #${st.partition} ${p.volume?.letters?.[0] ?? ''} (${fmtBytes(st.srcLen)}) into free space on Disk ${dst.number}.`),
        plan.method_kind === 'raw' ? T('内容をそのままコピーします。', 'Copies the contents as is.') : T('スナップショット経由で使用中の領域をコピーします。', 'Copies the used area through a snapshot.'),
        plan.verify === false ? T('読み戻し照合は省略します。', 'Skips the read-back verification.') : T('コピー後に読み戻して照合します。', 'Reads back and verifies after copying.'),
        plan.letter && plan.letter !== 'none' ? T(`ドライブ文字: ${plan.letter}`, `Drive letter: ${plan.letter}`) : T('ドライブ文字は付きません。', 'No drive letter is assigned.'),
      ].filter(Boolean);
      return h('div', {},
        h('div', { class: 'plan-lbl' }, T(`コピー先 — ${S.common.diskN(dst.number)}`, `Destination — ${S.common.diskN(dst.number)}`)), diskBar(after, {}),
        h('ol', { class: 'plan-list' }, items.map((t) => h('li', {}, t))));
    },
    cmd: 'plan_copy', args: () => ({ srcDisk: st.disk, partition: st.partition, dstDisk: st.dst, opts: opts(), allowSystem: allowSystem(dst) }),
    runCmd: 'run_copy', runArgs: () => ({ srcDisk: st.disk, partition: st.partition, dstDisk: st.dst, opts: opts(), allowSystem: allowSystem(dst) }),
    runDesc: () => `partmove copy ${st.disk} ${st.partition} ${st.dst}`,
  });
}

// ============================ #16 MBR ⇔ GPT =================================

export function convertScreen(ctx) {
  const st = ctx.state.convert;
  const sub = ctx.route.split('/')[1] ?? 'plan';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  const d = disk(ctx, st.disk);
  if (!d) return h('span');
  const o = S.op.convert;
  const to = d.style === 'gpt' ? 'mbr' : 'gpt';
  st.to = to;
  guide.stick(
    guide.section(to === 'gpt' ? T('MBR → GPT 変換', 'Convert MBR → GPT') : T('GPT → MBR 変換', 'Convert GPT → MBR'), guide.list([
      to === 'gpt'
        ? T('MBR ディスク (論理ドライブを含む) を、中身を消さずに GPT に変えます。', 'Converts an MBR disk (including logical drives) to GPT without erasing its contents.')
        : T('GPT ディスクを、中身を消さずに MBR に変えます。4 つを超えるパーティションは論理ドライブとして書き戻されます。', 'Converts a GPT disk to MBR without erasing its contents. Partitions beyond the fourth are written back as logical drives.'),
      T('書き込みは構成情報だけで、順番はクラッシュしても読める形です。', 'Only the partition table is written, in an order that stays readable even after a crash.'),
      d.system && to === 'gpt'
        ? T('システムディスクも MBR → GPT へは変換できます (Windows の mbr2gpt を使います)。', 'A system disk can also go MBR → GPT (via Windows\' mbr2gpt).')
        : T('起動用のディスクは対象外です (データディスクのみ)。', 'Boot disks are not supported (data disks only).'),
    ]), 'info')
  );
  const title = to === 'gpt' ? o.titleG : o.titleM;
  return opPlan(ctx, 'convert', {
    title, stepIdx: 0, disk: d,
    back: () => ctx.go('home'),
    confirm: d.system ? (go) => askConfirm(ctx, d, o.confirmSys, go) : undefined,
    summary: (plan) => {
      if (plan.already) return callout('warn', 'warn', o.already);
      // mbr_type is the MBR side, kind/type_guid the GPT side (docs/json-protocol.md, convert)
      const mbrSide = (mp) => `MBR 0x${(mp.mbr_type ?? 0).toString(16).padStart(2, '0').toUpperCase()}${mp.logical ? T(' (論理)', ' (logical)') : ''}${mp.boot ? T(' (ブート)', ' (boot)') : ''}`;
      const gptSide = (mp) => S.kind[mp.kind] ?? mp.kind ?? '';
      const toGpt = to === 'gpt';
      const rows = (plan.parts ?? []).map((mp) => h('tr', {},
        h('td', { class: 'c-no' }, String(mp.number)),
        h('td', {}, toGpt ? mbrSide(mp) : gptSide(mp)),
        h('td', {}, '→'),
        h('td', {}, toGpt ? gptSide(mp) : mbrSide(mp))));
      return h('div', {},
        h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)), diskBar(d, {})),
        rows.length ? h('table', { class: 'ptable' }, h('thead', {}, h('tr', {}, h('th', {}, '#'), h('th', {}, T('いま', 'Now')), h('th', {}, ''), h('th', {}, T('変換後', 'After')))), h('tbody', {}, rows)) : null,
        h('ol', { class: 'plan-list' }, [
          h('li', {}, T(`ディスク ${d.number} のパーティション形式を ${to.toUpperCase()} に変換します (全 ${plan.parts?.length ?? (d.partitions ?? []).length} パーティション、データはそのまま)。`, `Converts the partition style of Disk ${d.number} to ${to.toUpperCase()} (all ${plan.parts?.length ?? (d.partitions ?? []).length} partitions, data unchanged).`)),
        ]),
        d.system ? callout('warn', 'warn', o.sysWarn, o.sysBody) : null);
    },
    cmd: 'plan_convert', args: () => ({ disk: st.disk, to, allowSystem: d.system === true }),
    runCmd: 'run_convert', runArgs: () => ({ disk: st.disk, to, allowSystem: d.system === true }),
    runDesc: () => `partmove convert ${st.disk} --to ${to}${d.system ? ' --allow-system-disk' : ''}`,
  });
}

// ============================ #18 消去 ======================================

export function wipeScreen(ctx) {
  const st = ctx.state.wipe;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return wipePlan(ctx, st);
  return wipeOptions(ctx, st);
}

function wipeOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = st.partition == null ? null : part(d, st.partition);
  if (!d || (st.partition != null && !p)) return h('span');
  const o = S.op.wipe;
  guide.stick(
    guide.section(T('消去とは', 'About wiping'), T('対象の全バイトを 0 で上書きします。専用の復旧ツールでも元に戻せません。', 'Overwrites every byte of the target with zeros. Not even dedicated recovery tools can bring it back.'), 'wipe') +
    guide.warn(T('対象をよく確認してください。システムディスク全体は選べません。', 'Check the target carefully. The whole system disk cannot be selected.'))
  );
  return wizFrame(ctx, o.steps, 0, {
    title: o.title, why: o.why,
    content: h('div', {},
      st.partition == null
        ? h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)), diskBar(d, {}),
            callout('danger', 'warn', T(`ディスク ${d.number} 全体`, `Entire Disk ${d.number}`), T('パーティション構成を含め、全バイトを 0 で上書きします。', 'Overwrites every byte with zeros, including the partition table.')))
        : partLine(d, p),
      h('div', { class: 'tgl-list' },
        toggleCard({ title: o.verify, desc: o.verifyDesc, badge: S.badge.recommended, badgeCls: 'rec', checked: st.verify !== false, flag: 'verify', onchange: (v) => { st.verify = v; st.plan = null; } }),
        toggleCard({ title: o.trim, desc: o.trimDesc, checked: !!st.trim, flag: 'trim', onchange: (v) => { st.trim = v; st.plan = null; } }))),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: () => ctx.go('wipe/plan'),
    }),
  });
}

function wipePlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = st.partition == null ? null : part(d, st.partition);
  if (!d || (st.partition != null && !p)) return wipeOptions(ctx, st);
  const o = S.op.wipe;
  const opts = () => ({ verify: st.verify !== false, trim: !!st.trim });
  const whole = st.partition == null;
  return opPlan(ctx, 'wipe', {
    title: o.planTitle, stepIdx: 1, disk: d, strongConfirm: whole,
    back: () => ctx.go('wipe/options'),
    summary: (plan) => h('div', {},
      whole
        ? h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)), diskBar(d, {}))
        : partLine(d, p),
      callout('danger', 'warn',
        whole ? T(`ディスク ${d.number} 全体 (${fmtBytes(plan.length ?? d.size)}) を消去します`, `Wipes the entire Disk ${d.number} (${fmtBytes(plan.length ?? d.size)})`) : T(`#${st.partition} (${fmtBytes(plan.length ?? p.length)}) を消去します`, `Wipes #${st.partition} (${fmtBytes(plan.length ?? p.length)})`),
        T(`${opts().verify ? '消去後に読み戻して検査します。' : ''}${opts().trim ? ' SSD に TRIM を送ります。' : ''}この操作は取り消せません。`, `${opts().verify ? 'Reads back and verifies after wiping. ' : ''}${opts().trim ? 'Sends TRIM to the SSD. ' : ''}This cannot be undone.`))),
    cmd: 'plan_wipe', args: () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) }),
    runCmd: 'run_wipe', runArgs: () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) }),
    runDesc: () => `partmove wipe ${st.disk}${st.partition != null ? ' ' + st.partition : ''}`,
  });
}

// ============================ #18 復元 ======================================

export function recoverScreen(ctx) {
  const st = ctx.state.recover;
  const sub = ctx.route.split('/')[1] ?? 'scan';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'pick') return recoverPick(ctx, st);
  return recoverScan(ctx, st);
}

function recoverScan(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d) return h('span');
  const o = S.op.recover;
  const run = ctx.state.run;
  const scanning = run?.kind === 'recscan' && run.exit == null && !run.error;
  guide.stick(
    guide.section(T('削除パーティションの復元', 'Recover deleted partitions'), T('未割り当て領域だけを調べ、削除したパーティションの痕跡 (NTFS のブートセクタやバックアップ) を探します。中身のパーティションは読みません。', 'Scans only unallocated space for traces of deleted partitions (NTFS boot sectors and their backups). Existing partitions are not read.'), 'info') +
    guide.note(T('書き込みは選んだ候補を復元するときだけです。スキャン自体は読み取りだけです。', 'Something is written only when you recover the candidate you picked. The scan itself only reads.'))
  );
  const start = () => {
    ctx.state.recover.candidates = null;
    ctx.beginRun('recscan', `partmove recover ${st.disk}${st.deep ? ' --deep' : ''}`);
    ctx.go('recover/scan');
    invoke('scan_recover', { disk: st.disk, deep: !!st.deep, allowSystem: allowSystem(d) })
      .catch((e) => ctx.runError(String(e)));
  };
  if (scanning || (run?.kind === 'recscan' && run.exit == null)) {
    const ov = pct(run.overall.done, run.overall.total);
    return wizFrame(ctx, o.steps, 0, {
      title: o.title, why: o.scanWhy,
      content: h('div', {},
        h('div', { class: 'run-ov' },
          h('div', { class: 'ro-top' }, h('span', { class: 'ro-l' }, o.scanning), h('span', { class: 'ro-pct' }, `${Math.floor(ov)}%`)),
          h('div', { class: 'meter big' }, h('div', { class: 'meter-f', style: `width:${ov}%` })),
          h('div', { class: 'ro-step' }, icon('info', 14), h('span', {}, `${S.run.stepNow}: ${run.stepText}`))),
        run.error ? callout('danger', 'error', S.run.failedTitle, run.error) : null),
      foot: [btn(S.common.back, { ic: 'arrowL', onclick: () => { ctx.cancelRun(); ctx.go('home'); } })],
    });
  }
  return wizFrame(ctx, o.steps, 0, {
    title: o.title, why: o.scanWhy,
    content: h('div', {},
      h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)), diskBar(d, {})),
      st.candidates?.length === 0 || st.scanned
        ? callout('warn', 'warn', o.none, o.noneWhy)
        : callout('info', 'info', T('スキャンは読み取りだけで、何も書き込みません。', 'The scan only reads; it writes nothing.')),
      h('div', { class: 'tgl-list' },
        toggleCard({ title: o.deep, desc: o.deepDesc, checked: !!st.deep, flag: 'deep', onchange: (v) => { st.deep = v; } }))),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: start, nextLabel: o.scanStart, nextTest: 'recover-scan',
    }),
  });
}

function recoverPick(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d) return h('span');
  const o = S.op.recover;
  const cands = st.candidates ?? [];
  if (!cands.length) return recoverScan(ctx, st);
  guide.stick(
    guide.section(T('候補の見方', 'Reading the candidates'), guide.list([
      T('信頼度「高」はブートセクタとバックアップの両方が一致したものです。', 'Confidence "high" means both the boot sector and its backup matched.'),
      T('復元は新しい GUID のパーティションとして書き戻されます (元の GUID ではありません)。', 'A recovered partition is written back with a new GUID (not the original one).'),
      T('候補が重なるときは 1 つだけ選べます。', 'When candidates overlap, only one of them can be picked.'),
    ]), 'check')
  );
  const cards = cands.map((c) => {
    const sel = st.pick === c.n;
    return h('button', {
      class: `dcard${sel ? ' sel' : ''}`, 'data-test': `cand-${c.n}`,
      onclick: () => { st.pick = c.n; st.plan = null; st.planErr = null; ctx.rerender(); },
    },
      h('span', { class: 'radio' }),
      h('span', { class: 'dc-i' },
        h('span', { class: 'dc-t' },
          h('b', {}, `#${c.n} ${c.fs ?? ''}`),
          c.label ? h('span', { class: 'dc-model' }, c.label) : null,
          h('span', { class: 'dc-size' }, fmtBytes(c.length)),
          chip(c.confidence === 'high' ? o.confHigh : o.confLow, c.confidence === 'high' ? 'ok' : 'warn')),
        h('span', { class: 'dc-why', style: 'color:var(--ink-3)' },
          `${o.candStart}: ${fmtMiB(c.start)} / ${o.candSize}: ${fmtBytes(c.length)}`)));
  });
  const picked = cands.find((c) => c.n === st.pick);
  // dry-run the picked restore so its checks (overlap, slot) show before apply
  const planBox = h('div', {});
  const foot = h('div', { class: 'wiz-foot' });
  const renderPlan = () => {
    if (st.planErr) {
      planBox.replaceChildren(callout('danger', 'error', S.errors.loadFailed, st.planErr));
      foot.replaceChildren();
      return;
    }
    const plan = st.plan;
    if (!plan) {
      foot.replaceChildren(...wizNav(ctx, {
        back: () => ctx.go('recover/scan'),
        nextLabel: o.restoreBtn, nextDisabled: true, nextTitle: T('候補を選んでください', 'Choose a candidate'),
      }));
      return;
    }
    const checks = plan.checks ?? [];
    const ok = !plan.blocked && !checks.some((c) => c.status === 'fail');
    planBox.replaceChildren(
      checks.length ? h('div', { class: 'plan-lbl' }, T('実行前のチェック', 'Pre-run checks')) : null,
      checks.length ? h('div', { class: 'ck-list' }, checkRows(ctx, checks, () => { st.plan = null; ctx.rerender(); })) : null,
      ok ? callout('safe', 'shield', T(`候補 #${st.pick} (${picked?.fs ?? ''} ${fmtBytes(picked?.length)}) を復元します`, `Recovers candidate #${st.pick} (${picked?.fs ?? ''} ${fmtBytes(picked?.length)})`)) : null);
    foot.replaceChildren(...wizNav(ctx, {
      back: () => ctx.go('recover/scan'),
      nextLabel: o.restoreBtn,
      next: () => askConfirm(ctx, d, o.confirm, () => {
        ctx.beginRun('recover', `partmove recover ${st.disk} --pick ${st.pick}`);
        ctx.go('recover/run');
        invoke('run_recover', { disk: st.disk, deep: !!st.deep, pick: st.pick, allowSystem: allowSystem(d) })
          .catch((e) => ctx.runError(String(e)));
      }),
      nextDisabled: !ok, nextTitle: ok ? '' : T('赤い項目を直してから進んでください', 'Fix the red items before continuing'),
    }));
  };
  if (st.pick != null && !st.plan && !st.planErr) {
    const key = `${st.disk}:${st.pick}:${st.deep}`;
    if (st.planKey !== key) {
      st.planKey = key;
      invoke('plan_recover', { disk: st.disk, deep: !!st.deep, pick: st.pick, allowSystem: allowSystem(d) })
        .then((plan) => { st.plan = plan; ctx.rerender(); })
        .catch((e) => { st.planErr = String(e); ctx.rerender(); });
    }
  }
  setTimeout(renderPlan, 0);
  return wizFrame(ctx, o.steps, 1, {
    title: o.candTitle, why: o.candWhy,
    content: h('div', {},
      h('div', { class: 'dcard-list' }, cards),
      planBox),
    foot,
  });
}

// ============================ #15 プロパティ ================================

// The single properties dialog per partition: letter, label, GPT type and the
// three writable attribute bits. Each changed aspect is one CLI op, planned
// and applied one at a time.
export function propsDialog(ctx, d, p) {
  const o = S.props;
  const v = p.volume ?? {};
  const isGpt = d.style === 'gpt';
  const moving = p.kind === 'moving';
  const sysLetter = d.system && (v.letters ?? []).includes('C:');
  const used = usedLetters(ctx.state);
  const free = freeLetters(ctx.state);

  // MBR partitions carry their own type byte and the active (boot) flag; the
  // disks JSON reports them as mbr_type / logical / active (null on GPT)
  const isMbr = d.style === 'mbr';

  // edit state: each aspect keeps its current value unless changed
  const edit = {
    letter: 'keep', letterVal: (v.letters ?? [])[0] ?? free[0] ?? 'D',
    label: 'keep', labelVal: v.label ?? '',
    ty: 'keep', tyVal: '',
    attrs: { hidden: false, readOnly: false, noAutomount: false },
    // MBR active flag: null = keep, true/false = --active on|off
    active: null,
  };
  // attrs is a u64 number; bits 60-63 survive the double rounding in the top nibble
  const attrBit = (bit) => !!(Math.floor((Number(p.attrs) || 0) / Math.pow(2, 60)) & Number(bit >> 60n));
  edit.attrs.hidden = attrBit(0x4000000000000000n);
  edit.attrs.readOnly = attrBit(0x1000000000000000n);
  edit.attrs.noAutomount = attrBit(0x8000000000000000n);

  const ops = [];
  const buildOps = () => {
    ops.length = 0;
    if (isGpt) {
      if (edit.letter === 'set') ops.push({ label: o.opLetter, arg: { op: 'letter', set: edit.letterVal + ':' }, desc: `→ ${edit.letterVal}:` });
      else if (edit.letter === 'remove') ops.push({ label: o.opLetter, arg: { op: 'letter', set: null }, desc: T('→ なし', '→ none') });
      if (edit.label === 'set') ops.push({ label: o.opLabel, arg: { op: 'label', label: edit.labelVal }, desc: edit.labelVal ? `→ ${edit.labelVal}` : T('→ (消去)', '→ (clear)') });
    }
    if (edit.ty !== 'keep') {
      const ty = edit.ty === 'custom' ? edit.tyVal.trim() : edit.ty;
      if (ty) ops.push({ label: o.opType, arg: { op: 'set_type', ty }, desc: `→ ${ty}` });
    }
    const a = edit.attrs, cur = { hidden: attrBit(0x4000000000000000n), readOnly: attrBit(0x1000000000000000n), noAutomount: attrBit(0x8000000000000000n) };
    const chg = {};
    if (a.hidden !== cur.hidden) chg.hidden = a.hidden;
    if (a.readOnly !== cur.readOnly) chg.read_only = a.readOnly;
    if (a.noAutomount !== cur.noAutomount) chg.no_automount = a.noAutomount;
    if (isMbr && edit.active !== null && edit.active !== p.active) chg.active = edit.active;
    if (Object.keys(chg).length) ops.push({ label: o.opAttr, arg: { op: 'set_attr', ...chg }, desc: Object.entries(chg).map(([k, x]) => `${k}: ${x ? 'on' : 'off'}`).join(', ') });
    return ops;
  };

  const overlay = h('div', { class: 'overlay' });
  const close = () => { overlay.remove(); };
  const setContent = (el) => overlay.replaceChildren(h('div', { class: 'dialog', role: 'dialog' }, el));

  const radio = (name, val, cur, label, disabled) =>
    h('label', { class: 'prp-r' },
      h('input', { type: 'radio', name, checked: cur === val, disabled, onchange: () => { edit[name] = val; } }),
      h('span', {}, label));

  // ---- edit stage ----
  const letterSel = h('select', { class: 'pos-input', 'data-test': 'prop-letter' },
    [(v.letters ?? [])[0], ...free.filter((l) => l !== (v.letters ?? [])[0])].filter(Boolean)
      .map((l) => h('option', { value: l, selected: edit.letterVal === l }, `${l}:`)));
  letterSel.addEventListener('change', () => { edit.letterVal = letterSel.value; });
  const labelIn = h('input', { class: 'pos-input', 'data-test': 'prop-label', value: v.label ?? '', placeholder: o.labelPh });
  labelIn.addEventListener('input', () => { edit.labelVal = labelIn.value; });
  const typeSel = h('select', { class: 'pos-input', 'data-test': 'prop-type' },
    ['keep', 'data', 'recovery', 'esp', 'msr'].map((t) =>
      h('option', { value: t, selected: edit.ty === t }, t === 'keep' ? o.typeKeep : S.op.create[`type${t[0].toUpperCase() + t.slice(1)}`] ?? t)));
  typeSel.addEventListener('change', () => { edit.ty = typeSel.value; });

  // MBR: the common type bytes plus a free-form 0xHH (the CLI validates it)
  const MBR_TYPE_NAMES = { '0x07': 'NTFS', '0x0b': 'FAT32', '0x0c': 'FAT32 (LBA)', '0x27': T('回復', 'recovery'), '0xef': 'ESP' };
  const mbrHexIn = h('input', { class: 'pos-input', 'data-test': 'prop-type-hex', type: 'text', placeholder: o.typeHexPh, style: 'width:90px' });
  mbrHexIn.addEventListener('input', () => { edit.tyVal = mbrHexIn.value; });
  const mbrTypeSel = h('select', { class: 'pos-input', 'data-test': 'prop-type' },
    ['keep', '0x07', '0x0b', '0x0c', '0x27', '0xef', 'custom'].map((t) =>
      h('option', { value: t, selected: edit.ty === t },
        t === 'keep' ? o.typeKeep : t === 'custom' ? o.typeCustom : `${t} (${MBR_TYPE_NAMES[t]})`)));
  mbrTypeSel.addEventListener('change', () => { edit.ty = mbrTypeSel.value; mbrHexIn.style.display = edit.ty === 'custom' ? '' : 'none'; });
  mbrHexIn.style.display = 'none';
  const mbrCur = p.mbr_type != null ? `0x${p.mbr_type.toString(16).padStart(2, '0')}` : null;

  const attrBoxes = [['hidden', o.attrHidden], ['readOnly', o.attrRo], ['noAutomount', o.attrNoMount]].map(([k, label]) =>
    h('label', { class: 'prp-c' },
      h('input', { type: 'checkbox', checked: edit.attrs[k], disabled: !isGpt || moving, onchange: (e) => { edit.attrs[k] = e.target.checked; } }),
      h('span', {}, label)));

  // MBR active flag: a tri-state (keep / on / off) since the current value can
  // be missing from the JSON; the plan's `changed` still tells the truth
  const actRadio = (val, label) =>
    h('label', { class: 'prp-r' },
      h('input', { type: 'radio', name: 'active', checked: edit.active === val, onchange: () => { edit.active = val; } }),
      h('span', {}, label));
  const mbrAttrSec = h('div', { class: 'prp-sec' },
    actRadio(null, `${o.typeKeep}${p.active != null ? ` (${o.attrCur(p.active)})` : ''}`),
    actRadio(true, o.attrOn),
    actRadio(false, o.attrOff),
    p.active == null ? h('div', { class: 'dim-note' }, o.attrUnknown) : null,
    callout('warn', 'warn', o.attrActive, o.activeWarn));

  const editEl = h('div', {},
    h('div', { class: 'dlg-t' }, icon('tag', 18), `${o.title} — #${p.number} ${v.letters?.[0] ?? p.type_name}`),
    h('div', { class: 'plan-lbl' }, o.secLetter),
    isGpt && (v.fs || (v.letters ?? []).length)
      ? h('div', { class: 'prp-sec' },
          radio('letter', 'keep', edit.letter, `${o.letterKeep} (${(v.letters ?? []).join(' ') || '—'})`),
          h('div', { class: 'prp-row' }, radio('letter', 'set', edit.letter, o.letterSet), letterSel),
          sysLetter ? null : radio('letter', 'remove', edit.letter, o.letterRemove, sysLetter),
          sysLetter ? h('div', { class: 'dim-note' }, o.noWindows) : null)
      : h('div', { class: 'dim-note' }, isGpt ? o.noVol : o.noGpt),
    h('div', { class: 'plan-lbl' }, o.secLabel),
    isGpt && v.fs
      ? h('div', { class: 'prp-sec' },
          radio('label', 'keep', edit.label, `${o.labelKeep} (${v.label || '—'})`),
          h('div', { class: 'prp-row' }, radio('label', 'set', edit.label, o.labelSet), labelIn))
      : h('div', { class: 'dim-note' }, isGpt ? o.noVol : o.noGpt),
    h('div', { class: 'plan-lbl' }, isGpt ? o.secType : o.secTypeM),
    isGpt ? (moving ? h('div', { class: 'dim-note' }, o.noMoving) : typeSel)
      : isMbr ? h('div', { class: 'prp-sec' },
          mbrCur ? h('div', { class: 'dim-note' }, o.mbrTypeCur(mbrCur, p.volume?.fs ?? '')) : null,
          h('div', { class: 'prp-row' }, mbrTypeSel, mbrHexIn),
          p.logical ? h('div', { class: 'dim-note' }, T('論理ドライブ (EBR) です', 'A logical drive (EBR)')) : null)
        : h('div', { class: 'dim-note' }, o.noGpt),
    h('div', { class: 'plan-lbl' }, isGpt ? o.secAttr : o.secAttrM),
    isGpt ? (moving ? h('div', { class: 'dim-note' }, o.noMoving) : h('div', { class: 'prp-sec' }, attrBoxes))
      : isMbr ? (moving ? h('div', { class: 'dim-note' }, o.noMoving) : mbrAttrSec)
        : h('div', { class: 'dim-note' }, o.noGpt),
    h('div', { class: 'dlg-b' },
      btn(S.common.cancel, { onclick: close }),
      btn(o.review, { kind: 'primary', test: 'prop-review', onclick: () => review() })));

  // ---- review stage: one dry-run per op ----
  const review = () => {
    buildOps();
    if (!ops.length) { close(); return; }
    const rows = ops.map((op) => {
      const row = h('div', { class: 'ck ok' },
        icon('check', 16),
        h('div', { class: 'ck-b' }, h('div', { class: 'ck-t' }, `${op.label} ${op.desc}`, h('span', { class: 'ck-d' }, '…'))));
      invoke('plan_prop', { disk: d.number, partition: p.number, op: op.arg, allowSystem: allowSystem(d) })
        .then((plan) => {
          const checks = plan.checks ?? [];
          const fail = checks.find((c) => c.status === 'fail');
          if (plan.changed === false) {
            row.className = 'ck warn';
            row.querySelector('.ck-d').textContent = T('変化はありません', 'No change');
            op.skip = true;
          } else if (fail) {
            row.className = 'ck fail';
            row.querySelector('.ck-d').textContent = fail.detail;
            op.skip = true; op.err = true;
          } else {
            row.querySelector('.ck-d').textContent = checks.find((c) => c.status === 'warn')?.detail ?? '';
          }
          refreshFoot();
        })
        .catch((e) => {
          row.className = 'ck fail';
          row.querySelector('.ck-d').textContent = String(e);
          op.skip = true; op.err = true;
          refreshFoot();
        });
      return row;
    });
    const foot = h('div', { class: 'dlg-b' });
    const refreshFoot = () => {
      const planned = ops.every((x) => x.skip !== undefined || x.done);
      const runnable = ops.filter((x) => !x.skip);
      foot.replaceChildren(
        btn(S.common.back, { onclick: () => setContent(editEl) }),
        btn(o.applyBtn, {
          kind: 'danger', test: 'prop-apply',
          disabled: !planned || !runnable.length,
          onclick: () => applyAll(runnable),
        }));
    };
    setContent(h('div', {},
      h('div', { class: 'dlg-t' }, icon('shield', 18), o.title),
      h('div', { class: 'ck-list' }, rows),
      foot));
  };

  // ---- apply stage: serial run of the planned ops ----
  const applyAll = (runnable) => {
    const rows = runnable.map((op) => h('div', { class: 'ck' },
      icon('spinner', 16, 'spin'),
      h('div', { class: 'ck-b' }, h('div', { class: 'ck-t' }, `${op.label} ${op.desc}`, h('span', { class: 'ck-d' }, o.running)))));
    setContent(h('div', {},
      h('div', { class: 'dlg-t' }, icon('shield', 18), o.title),
      h('div', { class: 'ck-list' }, rows)));
    (async () => {
      for (let i = 0; i < runnable.length; i++) {
        try {
          await invoke('run_prop', { disk: d.number, partition: p.number, op: runnable[i].arg, allowSystem: allowSystem(d) });
          rows[i].className = 'ck ok';
          rows[i].querySelector('.ic')?.replaceWith(icon('check', 16));
          rows[i].querySelector('.ck-d').textContent = T('適用しました', 'Applied');
        } catch (e) {
          rows[i].className = 'ck fail';
          rows[i].querySelector('.ic')?.replaceWith(icon('error', 16));
          rows[i].querySelector('.ck-d').textContent = String(e);
          runnable[i].err = true;
        }
      }
      const failed = runnable.some((x) => x.err);
      overlay.querySelector('.dialog').append(
        failed ? callout('danger', 'error', o.someFail) : callout('ok', 'check', o.allDone),
        h('div', { class: 'dlg-b' }, btn(S.common.close, { kind: 'primary', onclick: () => { close(); ctx.refresh(); } })));
    })();
  };

  overlay.addEventListener('mousedown', (e) => { if (e.target === overlay) close(); });
  overlay.append(h('div', { class: 'dialog', role: 'dialog' }, editEl));
  document.body.append(overlay);
}
