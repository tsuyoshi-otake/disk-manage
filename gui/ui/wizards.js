// Clone / move wizards, the shared run screen and the done screen.
import { S, T } from './strings.js';
import { icon, iconHtml } from './icons.js';
import { fmtBytes, fmtMiB, fmtRate, fmtDuration, eta, pct } from './fmt.js';
import * as guide from './guide.js';
import { h, chip, btn, callout, diskBar, partTable, stepper, toggleCard, radioDiskCard, confirmDialog, pageHeader, diskMeta, segmentsOf } from './components.js';
import { invoke, isMock } from './backend.js';
import { askReboot } from './preos.js';
import { checkRows } from './alloc.js';

const CLONE_STEPS = [S.step.cloneSource, S.step.cloneTarget, S.step.cloneOptions, S.step.clonePlan, S.step.cloneRun, S.step.cloneDone];
const MOVE_STEPS = [S.step.moveDisk, S.step.movePart, S.step.moveTo, S.step.movePlan, S.step.moveRun, S.step.moveDone];
const RESUME_STEPS = [S.nav.resume, S.step.moveRun, S.step.moveDone];
export const ALLOC_STEPS = [
  S.step.allocTarget, S.step.allocDonor, S.step.allocSize, S.step.allocChecks,
  S.step.allocPlan, S.step.allocRun, S.step.allocDone,
];

// steps + run/done positions per run kind; the op flows take theirs from S.op
const KIND_INFO = {
  clone: { steps: CLONE_STEPS, run: 4, done: 5 },
  move: { steps: MOVE_STEPS, run: 4, done: 5 },
  alloc: { steps: ALLOC_STEPS, run: 5, done: 6 },
  resume: { steps: RESUME_STEPS, run: 1, done: 2 },
};
for (const [k, o] of Object.entries(S.op ?? {})) {
  KIND_INFO[k] = { steps: o.steps, run: o.steps.length - 2, done: o.steps.length - 1 };
}
// the recover scan is shown inside step 0 of the recover flow
KIND_INFO.recscan = { steps: S.op.recover.steps, run: 0, done: 3 };

function stepsFor(kind) {
  return KIND_INFO[kind]?.steps ?? MOVE_STEPS;
}
function runStepIdx(kind) {
  return KIND_INFO[kind]?.run ?? 4;
}
function doneStepIdx(kind) {
  return KIND_INFO[kind]?.done ?? 5;
}

export function wizFrame(ctx, steps, current, { title, why, safe, content, foot }) {
  return h('div', { class: 'wiz' },
    stepper(steps, current),
    h('div', { class: 'wiz-card' },
      pageHeader(title, why, safe),
      content),
    foot ? h('div', { class: 'wiz-foot' }, foot) : null);
}

export function wizNav(ctx, { back, next, nextLabel, nextDisabled, nextTitle, nextTest, backTest }) {
  return [
    back ? btn(S.common.back, { ic: 'arrowL', onclick: back, test: backTest ?? 'wiz-back' }) : h('span'),
    btn(nextLabel ?? S.common.next, { kind: 'primary', ic: 'arrowR', onclick: next, disabled: nextDisabled, title: nextTitle, test: nextTest ?? 'wiz-next' }),
  ];
}

// ============================ CLONE =======================================

export function cloneScreen(ctx) {
  const st = ctx.state.clone;
  // the BitLocker callout on the options step turns --decrypt on by default;
  // keep the same default when entering at a later step directly
  const src = disk(ctx, st.source ?? ctx.state.systemDisk);
  if (src?.partitions.some((p) => p.bitlocker) && st.opts.decrypt === undefined) st.opts.decrypt = true;
  const sub = ctx.route.split('/')[1] ?? 'source';
  const stepIdx = { source: 0, target: 1, options: 2, plan: 3, run: 4, done: 5 }[sub] ?? 0;
  const body = {
    source: cloneSource, target: cloneTarget, options: cloneOptions,
    plan: clonePlan, run: runScreen, done: doneScreen,
  }[sub]?.(ctx, st);
  return body ?? cloneSource(ctx, st);
}

function srcGuide(ctx) {
  guide.stick(
    guide.section(T('OS の移行とは', 'About OS migration'), T('システムディスクの内容を、別のディスクへ丸ごと複製します。新しい SSD へ移すときに使います。', 'Duplicates the whole system disk onto another disk. Use it when moving to a new SSD.'), 'migrate') +
    guide.section(T('このステップで', 'In this step'), guide.list([
      T('移行元は読み取り専用で開きます。内容は変わりません。', 'The source is opened read-only. Its contents do not change.'),
      T('起動中の Windows があるディスクが最初から選ばれています。', 'The disk with the running Windows is selected from the start.'),
      T('選べないディスクには、理由がカードに書かれています。', 'Disks that cannot be chosen show the reason on their card.'),
    ]), 'check')
  );
}

function cloneSource(ctx, st) {
  srcGuide(ctx);
  const disks = ctx.state.disks ?? [];
  if (st.source == null) st.source = ctx.state.systemDisk;
  const cards = disks.map((d) =>
    radioDiskCard(d, {
      checked: st.source === d.number,
      disabled: !d.source_ok,
      reason: !d.source_ok ? d.source_error : null,
      onclick: () => { st.source = d.number; ctx.rerender(); },
      extra: diskBar(d, {}),
    }));
  return wizFrame(ctx, CLONE_STEPS, 0, {
    title: S.clone.srcTitle, why: S.clone.srcWhy, safe: S.clone.srcSafe,
    content: h('div', { class: 'dcard-list' }, cards),
    foot: wizNav(ctx, {
      next: () => ctx.go('clone/target'),
      nextDisabled: st.source == null || !disk(ctx, st.source)?.source_ok,
      nextTitle: st.source == null ? T('移行元を選んでください', 'Choose a source') : '',
    }),
  });
}

function cloneTarget(ctx, st) {
  guide.stick(
    guide.section(T('移行先の条件', 'Target requirements'), guide.list([
      T('パーティション構成が空のディスクだけ選べます。', 'Only disks with an empty partition table can be chosen.'),
      T('中身はすべて消えます。必要なデータは先に退避してください。', 'Everything on it will be erased. Back up any data you need first.'),
      T('元と同じセクタサイズのディスクが必要です。', 'The disk must have the same sector size as the source.'),
    ]), 'info') +
    guide.warn(T('USB メモリ・データの入ったディスクは選べません。空にするには diskpart の clean を使います。', 'USB flash drives and disks that contain data cannot be chosen. To empty a disk, use the clean command in diskpart.'))
  );
  const disks = ctx.state.disks ?? [];
  const cards = disks.map((d) =>
    radioDiskCard(d, {
      checked: st.target === d.number,
      disabled: !d.target_ok,
      reason: !d.target_ok ? d.target_error : null,
      onclick: () => { st.target = d.number; ctx.rerender(); },
      extra: (d.partitions ?? []).length ? diskBar(d, {}) : h('div', { class: 'dc-empty' }, T('空のディスク — 全容量が使えます', 'Empty disk — the full capacity is available')),
    }));
  return wizFrame(ctx, CLONE_STEPS, 1, {
    title: S.clone.dstTitle, why: S.clone.dstWhy,
    content: h('div', {},
      callout('danger', 'warn', S.clone.dstWarn),
      h('div', { class: 'dcard-list' }, cards)),
    foot: wizNav(ctx, {
      back: () => ctx.go('clone/source'),
      next: () => ctx.go('clone/options'),
      nextDisabled: st.target == null || !disk(ctx, st.target)?.target_ok,
      nextTitle: T('移行先を選んでください', 'Choose a target'),
    }),
  });
}

function cloneOptions(ctx, st) {
  const src = disk(ctx, st.source) ?? disk(ctx, ctx.state.systemDisk);
  const dst = disk(ctx, st.target);
  const hasBl = src?.partitions.some((p) => p.bitlocker);
  const bigger = dst && src && dst.size > src.size;
  guide.stick(
    guide.section(T('オプションについて', 'About the options'), T('どれも実行中のコマンドライン・フラグに対応します。迷ったら既定のまま (おすすめの表示があるものだけオン) で大丈夫です。', 'Each option maps to a flag of the command line that runs. If unsure, keep the defaults (only the recommended ones on).'), 'info')
  );
  const content = h('div', {},
    hasBl ? callout('warn', 'lock', S.clone.blWarnTitle, S.clone.blWarnBody) : null,
    h('div', { class: 'tgl-list' },
      toggleCard({
        title: S.clone.growC, desc: S.clone.growCDesc, flag: 'grow-c',
        badge: bigger ? S.badge.recommended : null, badgeCls: 'rec',
        checked: !!st.opts.grow_c,
        onchange: (v) => { st.opts.grow_c = v; ctx.rerender(); },
      }),
      toggleCard({
        title: S.clone.decrypt, desc: S.clone.decryptDesc, flag: 'decrypt',
        badge: hasBl ? S.badge.required : null, badgeCls: 'warn',
        checked: !!st.opts.decrypt,
        onchange: (v) => { st.opts.decrypt = v; ctx.rerender(); },
      }),
      toggleCard({
        title: S.clone.noVerify, desc: S.clone.noVerifyDesc, flag: 'no-verify',
        badge: S.badge.notRecommended, badgeCls: 'warn',
        checked: !!st.opts.no_verify,
        onchange: (v) => { st.opts.no_verify = v; ctx.rerender(); },
      }),
      toggleCard({
        title: S.clone.strictWriters, desc: S.clone.strictWritersDesc, flag: 'strict-writers',
        checked: !!st.opts.strict_writers,
        onchange: (v) => { st.opts.strict_writers = v; ctx.rerender(); },
      }),
      toggleCard({
        title: S.clone.noVss, desc: S.clone.noVssDesc, flag: 'no-vss',
        badge: S.badge.notRecommended, badgeCls: 'warn',
        checked: !!st.opts.no_vss,
        disabled: !!st.opts.decrypt,
        reason: st.opts.decrypt ? S.clone.optConflict : null,
        onchange: (v) => { st.opts.no_vss = v; ctx.rerender(); },
      })),
    st.opts.no_vss && st.opts.decrypt ? callout('warn', 'warn', S.clone.optConflict) : null);
  return wizFrame(ctx, CLONE_STEPS, 2, {
    title: S.clone.optTitle, why: S.clone.optWhy,
    content,
    foot: wizNav(ctx, {
      back: () => ctx.go('clone/target'),
      next: () => ctx.go('clone/plan'),
      nextDisabled: st.opts.decrypt && st.opts.no_vss,
      nextTitle: st.opts.decrypt && st.opts.no_vss ? S.clone.optConflict : '',
    }),
  });
}

export function pseudoDisk(identity, usableStart, usableEnd, partitions) {
  return {
    number: identity.number, model: identity.model, serial: identity.serial, size: identity.size,
    bus: identity.bus, style: 'gpt', usable_start: usableStart, usable_end: usableEnd, partitions,
  };
}

function clonePlan(ctx, st) {
  const src = disk(ctx, st.source);
  const dst = disk(ctx, st.target);
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('上の図が移行元、下が移行後の移行先です。', 'The top bar is the source; the bottom one is the target after migration.'),
      T('番号リストが実行する処理の順番です。', 'The numbered list is the order in which the steps run.'),
      T('「実行する」を押すと、最後にもう一度だけ確認があります。', 'When you press "Run", you are asked to confirm one last time.'),
    ]), 'info') +
    guide.note(T('計画は実際にコマンドを試行 (dry run) して作ったものです。まだ何も書き込んでいません。', 'The plan comes from an actual dry run of the command. Nothing has been written yet.'))
  );
  const body = h('div', { class: 'plan' }, h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading));

  const renderPlan = (plan) => {
    const srcParts = src.partitions;
    const dstParts = plan.partitions.map((p) => {
      const orig = srcParts.find((q) => q.number === p.index) ?? {};
      return { ...orig, ...p, start: p.target_offset, moved: p.moved };
    });
    const before = pseudoDisk(src, src.usable_start, src.usable_end, srcParts);
    const after = pseudoDisk(dst, dst.usable_start, dst.usable_end, dstParts);
    const items = [];
    items.push(T(`ディスク ${plan.target.number} (${plan.target.model}) のパーティション構成をすべて消去します。`, `Erases the entire partition table of Disk ${plan.target.number} (${plan.target.model}).`));
    for (const p of plan.partitions) {
      const orig = srcParts.find((q) => q.number === p.index);
      const name = orig?.volume?.letters?.[0] || orig?.volume?.label || `#${p.index} ${p.type_name}`;
      const how = p.method_kind === 'raw' ? T('内容をそのままコピー', 'copy the contents as is')
        : p.method_kind === 'vss_decrypted' ? T('スナップショット経由・BitLocker を復号して使用中の領域のみコピー', 'copy only the used area through a snapshot, decrypting BitLocker')
        : T('スナップショット経由で使用中の領域のみコピー', 'copy only the used area through a snapshot');
      items.push(T(`#${p.index} ${name} (${fmtBytes(p.length)}) を ${how}します`, `#${p.index} ${name} (${fmtBytes(p.length)}): ${how}`) +
        (p.moved ? ` — ${S.clone.movedNote ? T('末尾へずらして配置します', 'shifted toward the end') : ''}` : '') +
        (p.left_out?.length ? T(` (${p.left_out.join(', ')} は除く)`, ` (excluding ${p.left_out.join(', ')})`) : ''));
    }
    if (plan.verify !== false) items.push(T('書き込んだ内容をすべて読み戻して照合します。', 'Reads back and verifies everything written.'));
    items.push(T('パーティション構成 (GPT) を移行先に書き込みます。', 'Writes the partition table (GPT) to the target.'));
    if (plan.unallocated_after > 0 && plan.grow_c) items.push(T(`増えた ${fmtBytes(plan.unallocated_after)} は C: の直後に空きます。`, `The extra ${fmtBytes(plan.unallocated_after)} is left free right after C:.`));
    else if (plan.unallocated_after > 0) items.push(T(`末尾に ${fmtBytes(plan.unallocated_after)} が未割り当てとして残ります。`, `${fmtBytes(plan.unallocated_after)} is left unallocated at the end.`));

    const list = h('ol', { class: 'plan-list' }, items.map((t) => h('li', {}, t)));
    const facts = h('div', { class: 'plan-facts' },
      callout('safe', 'shield', S.clone.srcSafe),
      plan.decrypt ? callout('warn', 'lock', T('移行先は暗号化なしの状態になります。起動後に BitLocker を掛け直してください。', 'The target will not be encrypted. Turn BitLocker back on after booting from it.')) : null);
    const el = h('div', {},
      h('div', { class: 'plan-lbl' }, `${S.clone.planSrc} — ${S.common.diskN(src.number)}`),
      diskBar(before, {}),
      h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
      h('div', { class: 'plan-lbl' }, `${S.clone.planDst} — ${S.common.diskN(dst.number)}`),
      diskBar(after, {}),
      h('div', { class: 'plan-cols' },
        h('div', {}, h('h3', { class: 'plan-h' }, T('実行されること', 'What will happen')), list),
        h('div', {}, facts)));
    body.replaceChildren(el);
    foot.append(...wizNav(ctx, {
      back: () => ctx.go('clone/options'),
      next: () => askConfirm(ctx, dst, S.confirm.cloneWarn, () => startCloneRun(ctx, st)),
      nextLabel: T('確認へ進む', 'Continue to confirm'),
    }));
  };

  const foot = h('div', { class: 'wiz-foot' });
  if (st.plan) renderPlan(st.plan);
  else {
    invoke('plan_clone', { source: st.source, target: st.target, opts: st.opts })
      .then((plan) => { st.plan = plan; st.planErr = null; renderPlan(plan); })
      .catch((e) => {
        st.planErr = String(e);
        body.replaceChildren(
          callout('danger', 'error', S.errors.loadFailed, st.planErr),
          btn(T('オプションに戻る', 'Back to options'), { ic: 'arrowL', onclick: () => ctx.go('clone/options'), cls: 'mt' }));
      });
  }
  return wizFrame(ctx, CLONE_STEPS, 3, {
    title: S.clone.planTitle, why: S.clone.planWhy,
    content: body,
    foot,
  });
}

export function askConfirm(ctx, diskObj, warnText, onOk) {
  confirmDialog({ disk: diskObj, warnText, onOk });
}

function startCloneRun(ctx, st) {
  ctx.beginRun('clone', `ssdclone clone ${st.source} ${st.target}`);
  ctx.go('clone/run');
  invoke('run_clone', { source: st.source, target: st.target, opts: st.opts })
    .catch((e) => ctx.runError(String(e)));
}

// ============================ MOVE ========================================

// GUI-side movability mirror of partmove's checks: a volume the tool can
// lock+dismount (rules out EFI/MSR), not mid-move. On the running system disk
// the volumes Windows lets go of plan online and pass --allow-system-disk; a
// volume Windows itself uses (C:) stays selectable as 'sysvol' — the plan
// step routes it through 起動時実行 (--preos) instead.
const MOVABLE_KINDS = new Set(['basic', 'recovery']);
export function movable(d, p) {
  if (p.kind === 'moving') return 'moving';
  if (!MOVABLE_KINDS.has(p.kind)) return 'kind';
  if (!p.volume) return 'novol';
  if (d.system && (p.volume.letters ?? []).includes('C:')) return 'sysvol';
  return true;
}

// rows the wizard lets the user pick: online-movable, plus 'sysvol' which
// reaches the same place via the PreOS offer on the plan step
export function moveSelectable(d, p) {
  const mv = movable(d, p);
  return mv === true || mv === 'sysvol';
}

export function moveAllowSystem(d) {
  return d.system === true;
}

export function moveScreen(ctx) {
  const st = ctx.state.move;
  const sub = ctx.route.split('/')[1] ?? 'disk';
  const body = {
    disk: moveDisk, part: movePart, position: movePosition,
    plan: movePlan, run: runScreen, done: doneScreen, queued: moveQueued,
  }[sub]?.(ctx, st);
  return body ?? moveDisk(ctx, st);
}

function moveDisk(ctx, st) {
  guide.stick(
    guide.section(T('パーティションの移動とは', 'About moving partitions'), T('パーティションをデータごと同じディスク上の別の位置へずらします。C: を広げたいのに直後に回復パーティションがあって Windows 標準では拡張できない、という場面で使います。', 'Shifts a partition, data and all, to another position on the same disk. Use it when you want to extend C: but a recovery partition right after it keeps Windows from extending it.'), 'move') +
    guide.section(T('このステップで', 'In this step'), guide.list([
      T('GPT 形式のディスクが対象です。', 'GPT disks are supported.'),
      T('起動中の Windows があるディスクでも、Windows が手放せるパーティション (回復・データ) は動かせます。', 'Even on the disk with the running Windows, partitions Windows can release (recovery, data) can be moved.'),
      T('C: は「再起動して実行」(起動時実行) で動かせます。EFI・MSR は動かせません。', 'C: can be moved with "Restart and run" (boot-time run). EFI and MSR partitions cannot be moved.'),
    ]), 'check')
  );
  const disks = ctx.state.disks ?? [];
  const cards = disks.map((d) => {
    const usable = d.style === 'gpt' && (d.partitions ?? []).some((p) => moveSelectable(d, p)) && !d.error;
    const reason = d.error ? d.error
      : d.style !== 'gpt' ? T(`${d.style.toUpperCase()} ディスクには対応していません (ベーシック GPT のみ)`, `${d.style.toUpperCase()} disks are not supported (basic GPT only)`)
      : T('移動できるパーティションがありません', 'No movable partitions');
    return radioDiskCard(d, {
      checked: st.disk === d.number,
      disabled: !usable, reason: usable ? null : reason,
      onclick: () => { st.disk = d.number; st.part = null; st.to = null; st.plan = null; st.preos = false; ctx.rerender(); },
      extra: (d.partitions ?? []).length ? diskBar(d, {}) : null,
    });
  });
  return wizFrame(ctx, MOVE_STEPS, 0, {
    title: S.move.diskTitle, why: S.move.diskWhy,
    content: h('div', { class: 'dcard-list' }, cards),
    foot: wizNav(ctx, {
      next: () => ctx.go('move/part'),
      nextDisabled: st.disk == null, nextTitle: T('ディスクを選んでください', 'Choose a disk'),
    }),
  });
}

function movePart(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d) return moveDisk(ctx, st);
  guide.stick(
    guide.section(T('どれを動かせるか', 'What can be moved'), guide.list([
      T('ボリュームがあるパーティション (データ・回復など) を動かせます。', 'Partitions with a volume (data, recovery and so on) can be moved.'),
      T('移動中は Windows から見えなくなります (専用タイプに変わるため)。', 'While moving, the partition is hidden from Windows (its type changes to a dedicated one).'),
      T('C: など Windows が使っているボリュームは「再起動して実行」で動かせます。EFI・MSR は動かせません。', 'Volumes Windows is using, such as C:, can be moved with "Restart and run". EFI and MSR partitions cannot be moved.'),
    ]), 'info')
  );
  const why = { sysvol: S.move.sysvol, novol: S.move.noVolume, moving: S.move.moving, kind: S.move.noKind };
  const tbl = partTable(d, {
    selected: st.part,
    movable: (p) => moveSelectable(d, p),
    onPick: (p) => {
      if (!moveSelectable(d, p)) return;
      st.part = p.number; st.to = null; st.plan = null; st.preos = false; ctx.rerender();
    },
  });
  // reason under each non-movable row is explained in the guide on hover; mark rows
  const bar = diskBar(d, {
    selected: st.part,
    onPick: (p) => {
      if (!p || p === 'free') return;
      if (!moveSelectable(d, p)) return;
      st.part = p.number; st.to = null; st.plan = null; st.preos = false; ctx.rerender();
    },
  });
  return wizFrame(ctx, MOVE_STEPS, 1, {
    title: S.move.partTitle, why: S.move.partWhy,
    content: h('div', {},
      h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)), bar),
      tbl),
    foot: wizNav(ctx, {
      back: () => ctx.go('move/disk'),
      next: () => ctx.go('move/position'),
      nextDisabled: st.part == null, nextTitle: T('パーティションを選んでください', 'Choose a partition'),
    }),
  });
}

// free intervals that can host a partition of `len` (its own slot counts as free)
export function placementIntervals(d, moving, len) {
  const others = (d.partitions ?? []).filter((p) => p.number !== moving.number).sort((a, b) => a.start - b.start);
  const iv = [];
  let cur = d.usable_start;
  for (const p of others) {
    if (p.start - cur >= len) iv.push({ start: cur, end: p.start });
    cur = Math.max(cur, p.start + p.length);
  }
  if (d.usable_end - cur >= len) iv.push({ start: cur, end: d.usable_end });
  return iv;
}

const MiB = 1 << 20;

function movePosition(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = d?.partitions.find((x) => x.number === st.part);
  if (!d || !p) return moveDisk(ctx, st);
  const iv = placementIntervals(d, p, p.length);
  const lo = Math.min(...iv.map((i) => i.start));
  const hi = Math.max(...iv.map((i) => i.end)) - p.length;
  if (st.to == null) st.to = p.start;
  const clampValid = (v) => {
    if (v == null) return p.start;
    v = Math.max(lo, Math.min(hi, Math.round(v / MiB) * MiB));
    const inside = iv.find((i) => v >= i.start && v + p.length <= i.end);
    if (inside) return v;
    // snap into the nearest interval that fits
    let best = null, bd = Infinity;
    for (const i of iv) {
      for (const cand of [i.start, i.end - p.length]) {
        const dist = Math.abs(cand - v);
        if (dist < bd) { bd = dist; best = cand; }
      }
    }
    return best ?? p.start;
  };
  st.to = clampValid(st.to);
  const num = h('input', { class: 'pos-input', type: 'number', min: lo / MiB, max: hi / MiB, step: 1, value: st.to / MiB });
  const slider = h('input', { class: 'pos-slider', type: 'range', min: lo, max: hi, step: MiB, value: st.to });
  const sum = h('div', { class: 'pos-sum' });
  const preview = h('div', { class: 'pos-preview' });
  const refresh = () => {
    num.value = st.to / MiB; slider.value = st.to;
    const diff = st.to - p.start;
    sum.innerHTML = diff === 0
      ? T(`<b>${fmtMiB(st.to)}</b> から開始 — 現在と同じ位置です`, `Starts at <b>${fmtMiB(st.to)}</b> — same as the current position`)
      : T(`<b>${fmtMiB(st.to)}</b> から開始 — ${diff > 0 ? '右へ' : '左へ'} <b>${fmtMiB(Math.abs(diff))}</b> 移動します`, `Starts at <b>${fmtMiB(st.to)}</b> — moves ${diff > 0 ? 'right' : 'left'} by <b>${fmtMiB(Math.abs(diff))}</b>`);
    const after = { ...d, partitions: d.partitions.map((q) => q.number === p.number ? { ...q, start: st.to, moved: true } : q) };
    preview.replaceChildren(diskBar(after, {}));
    nextBtn.disabled = diff === 0;
  };
  slider.addEventListener('input', () => { st.to = clampValid(Number(slider.value)); st.plan = null; st.preos = false; refresh(); });
  num.addEventListener('change', () => { st.to = clampValid(Number(num.value) * MiB); st.plan = null; st.preos = false; refresh(); });
  const nextBtn = btn(S.common.next, { kind: 'primary', ic: 'arrowR', onclick: () => ctx.go('move/plan') });
  guide.stick(
    guide.section(T('移動先の決め方', 'Choosing the new position'), guide.list([
      T('他のパーティションと重ならない範囲にだけ置けます (緑の許容範囲)。', 'It can only go where it does not overlap other partitions (the green allowed range).'),
      T('位置は 1 MiB 単位にそろえます。', 'Positions are aligned to 1 MiB.'),
      T('C: を広げるには、直後のパーティションを空きの後ろへずらします。', 'To extend C:, shift the partition right after it past the free space.'),
    ]), 'info')
  );
  const el = h('div', {},
    h('div', { class: 'pos-now' }, T(`#${p.number} ${p.volume?.letters?.[0] ?? p.type_name} はいま ${fmtMiB(p.start)} から ${fmtMiB(p.length)}`, `#${p.number} ${p.volume?.letters?.[0] ?? p.type_name} now starts at ${fmtMiB(p.start)}, ${fmtMiB(p.length)} long`)),
    h('div', { class: 'pos-row' },
      h('span', { class: 'pos-lab' }, S.move.posHint),
      num,
      h('span', { class: 'pos-unit' }, 'MiB')),
    slider,
    h('div', { class: 'pos-ranges' }, iv.map((i) => h('span', { class: 'pos-range' },
      i.end - i.start === p.length && i.start === p.start
        ? T(`現在の位置 (${fmtMiB(p.start)})`, `Current position (${fmtMiB(p.start)})`)
        : T(`${fmtMiB(i.start)} – ${fmtMiB(i.end - p.length)} に置けます`, `Can start at ${fmtMiB(i.start)} – ${fmtMiB(i.end - p.length)}`)))),
    sum,
    h('div', { class: 'plan-lbl' }, T('このようになります', 'It will look like this')),
    preview);
  refresh();
  return wizFrame(ctx, MOVE_STEPS, 2, {
    title: S.move.posTitle, why: S.move.posWhy,
    content: el,
    foot: [btn(S.common.back, { ic: 'arrowL', onclick: () => ctx.go('move/part') }), nextBtn],
  });
}

function movePlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = d?.partitions.find((x) => x.number === st.part);
  if (!d || !p || st.to == null) return moveDisk(ctx, st);
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), T('上が現在の配置、下が移動後です。移動はデータをコピーしながら行い、途中で止まっても再開できます。', 'The top is the current layout, the bottom is after the move. The move copies the data as it goes and can be resumed if it stops partway.'), 'info') +
    guide.note(S.move.planSafe1)
  );
  const before = pseudoDisk(d, d.usable_start, d.usable_end, d.partitions);
  const after = pseudoDisk(d, d.usable_start, d.usable_end,
    d.partitions.map((q) => q.number === p.number ? { ...q, start: st.to, moved: true } : q));
  const diff = st.to - p.start;
  const items = [
    T(`パーティション #${p.number} (${p.volume?.letters?.[0] ?? p.type_name}, ${fmtBytes(p.length)}) のタイプを「移動中」に変えます。`, `Changes the type of partition #${p.number} (${p.volume?.letters?.[0] ?? p.type_name}, ${fmtBytes(p.length)}) to "moving".`),
    T(`データを ${diff > 0 ? '右' : '左'} へ ${fmtMiB(Math.abs(diff))} 分、チャンク単位でコピーします (1 チャンクごとにジャーナルへ記録)。`, `Copies the data ${fmtMiB(Math.abs(diff))} to the ${diff > 0 ? 'right' : 'left'} in chunks (each chunk is recorded in the journal).`),
    T('パーティションの開始位置とタイプを一度に元へ戻します。', 'Updates the partition start and restores its type in a single write.'),
  ];
  const itemsPreos = [S.preos.planItem1, S.preos.planItem2, S.preos.planItem3, S.preos.planItem4,
    ...(movable(d, p) === 'sysvol' ? [S.preos.planItemSys] : [])];
  const content = h('div', {},
    h('div', { class: 'plan-lbl' }, T(`変更前 — ${S.common.diskN(d.number)}`, `Before — ${S.common.diskN(d.number)}`)),
    diskBar(before, {}),
    h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
    h('div', { class: 'plan-lbl' }, T(`変更後 — ${S.common.diskN(d.number)}`, `After — ${S.common.diskN(d.number)}`)),
    diskBar(after, {}),
    h('div', { class: 'plan-cols' },
      h('div', {}, h('h3', { class: 'plan-h' }, T('実行されること', 'What will happen')), h('ol', { class: 'plan-list' }, (st.preos ? itemsPreos : items).map((t) => h('li', {}, t)))),
      st.preos
        ? h('div', {}, callout('warn', 'boot', S.preos.planWhy), callout('safe', 'shield', S.move.planSafe2))
        : h('div', {}, callout('safe', 'shield', S.move.planSafe1), callout('safe', 'shield', S.move.planSafe2))),
  );
  const startRun = () => {
    ctx.beginRun('move', `partmove move ${st.disk} ${st.part} --to ${st.to}${st.preos ? ' --preos' : ''}`);
    ctx.go('move/run');
    invoke('run_move', { disk: st.disk, partition: st.part, to: st.to, allowSystem: moveAllowSystem(d), preos: !!st.preos }).catch((e) => ctx.runError(String(e)));
  };
  // dry-run the real CLI once per (disk, part, to, preos): refuses surface here, not at apply
  const planKey = `${st.disk}:${st.part}:${st.to}:${st.preos ? 'preos' : ''}`;
  if (st.planKey !== planKey) {
    st.planKey = planKey; st.planErr = null; st.planOk = false; st.plan = null;
    invoke('plan_move', { disk: st.disk, partition: st.part, to: st.to, allowSystem: moveAllowSystem(d), preos: !!st.preos })
      .then((plan) => { st.plan = plan; st.planOk = !plan?.blocked; ctx.rerender(); })
      .catch((e) => { st.planErr = String(e); ctx.rerender(); });
  }
  // a failed PreOS pre-check (#99: hibernation on an encrypted C:, an encrypted
  // volume it could not check) comes back as the plan + `blocked`: its checks
  // carry the remedy, and fixing one plans again
  const replan = () => { st.planKey = null; ctx.rerender(); };
  if (st.plan?.blocked) {
    return wizFrame(ctx, MOVE_STEPS, 3, {
      title: S.preos.planTitle, why: S.preos.planWhy,
      content: h('div', {},
        callout('danger', 'error', S.alloc.blockedTitle, st.plan.blocked),
        h('div', { class: 'ck-list', 'data-test': 'move-checks' }, checkRows(ctx, st.plan.checks ?? [], replan)),
        h('div', { class: 'mt' },
          btn(S.alloc.chkRecheck, { ic: 'refresh', test: 'move-recheck', onclick: replan }),
          btn(T('移動先に戻る', 'Back to position'), { ic: 'arrowL', onclick: () => ctx.go('move/position') }))),
    });
  }
  const notes = (st.plan?.checks ?? []).filter((c) => c.status !== 'ok');
  if (notes.length) content.append(h('div', { class: 'ck-list mt', 'data-test': 'move-checks' }, checkRows(ctx, notes, replan)));
  if (st.planErr) {
    // a volume Windows is using refuses to lock/dismount online; offer the
    // 起動時実行 reservation instead of silently switching — the user picks it
    // (not again once a --preos plan itself refused)
    const offer = !st.preos && moveNeedsPreos(d, p, st.planErr);
    return wizFrame(ctx, MOVE_STEPS, 3, {
      title: S.move.planTitle, why: S.move.planWhy,
      content: h('div', {},
        callout('danger', 'error', S.errors.loadFailed, st.planErr),
        offer ? h('div', { class: 'dcard-home preos' },
          callout('warn', 'boot', S.preos.offerTitle, S.preos.offerBody),
          h('div', { class: 'j-btns' },
            btn(S.preos.offerBtn, {
              kind: 'primary', ic: 'boot', test: 'preos-offer',
              onclick: () => { st.preos = true; st.planErr = null; st.planOk = false; ctx.rerender(); },
            }))) : null,
        btn(T('移動先に戻る', 'Back to position'), { ic: 'arrowL', onclick: () => ctx.go('move/position'), cls: 'mt' })),
    });
  }
  return wizFrame(ctx, MOVE_STEPS, 3, {
    title: st.preos ? S.preos.planTitle : S.move.planTitle,
    why: st.preos ? S.preos.planWhy : S.move.planWhy,
    content,
    foot: wizNav(ctx, {
      back: () => ctx.go('move/position'),
      next: () => askConfirm(ctx, d, st.preos ? S.preos.confirmWarn : S.confirm.moveWarn, startRun),
      nextLabel: T('確認へ進む', 'Continue to confirm'),
      nextDisabled: !st.planOk, nextTitle: T('計画を検証しています…', 'Checking the plan…'),
    }),
  });
}

// the CLI cannot name "needs PreOS" in its refusal, so the offer keys on the
// lock/dismount failure text — on any disk, a volume Windows cannot release
// is exactly what --preos exists for
function moveNeedsPreos(d, p, msg) {
  const m = movable(d, p);
  if (m === 'sysvol') return true;
  // BitLocker: only the PreOS image (no BitLocker driver) writes into an encrypted volume
  if (m === true && p.bitlocker) return true;
  return m === true && /cannot lock|cannot dismount|in use|files open/i.test(msg ?? '');
}

// after `move --preos --apply`: the reservation is on disk, the move itself
// runs on the next restart. Two choices: reboot now (with the same second
// confirmation as the banner) or come back later — the queue survives either.
function moveQueued(ctx, st) {
  const run = ctx.state.run;
  const q = run?.queue, queued = run?.queued;
  guide.stick(
    guide.section(T('あとで再起動するときは', 'If you restart later'), guide.list([
      T('予約は消えません — いつ再起動しても実行されます。', 'The reservation stays — it runs whenever you restart.'),
      T('やめたくなったらホームのバナーから「予約を取り消す」を選べます。', 'To call it off, choose "Cancel reservation" in the banner on the home screen.'),
      T('次の起動後、実行結果もホームのバナーに出ます。', 'After the next boot, the result also shows in the home banner.'),
    ]), 'info')
  );
  const steps = q?.steps_total ?? q?.steps?.length ?? 0;
  return wizFrame(ctx, MOVE_STEPS, 5, {
    title: S.preos.queuedTitle, why: S.preos.queuedWhy,
    content: h('div', { 'data-test': 'move-queued' },
      callout('ok', 'check', S.preos.queuedTitle, S.preos.queueSteps(steps)),
      queued ? callout('info', 'boot', T('キューの置き場所', 'Queue location'), S.preos.queueWritten(
        `${queued.site ?? ''}${queued.site_disk != null ? T(` (ディスク ${queued.site_disk} #${queued.site_partition})`, ` (Disk ${queued.site_disk} #${queued.site_partition})`) : ''}`,
        queued.wim ?? '')) : null,
      h('div', { class: 'done-btns' },
        btn(S.preos.rebootNow, { kind: 'danger', ic: 'power', test: 'queued-reboot', onclick: () => askReboot(ctx) }),
        btn(S.preos.rebootLater, { kind: 'primary', test: 'queued-later', onclick: () => ctx.refresh().then(() => ctx.go('home')) }))),
    foot: null,
  });
}

// ============================ RUN / DONE ==================================

// a resumed split/merge/fsconvert/recluster reads like the op it continues,
// not like a move
function textKind(run) {
  const op = run?.plan?.op;
  return run?.kind === 'resume' && ['split', 'merge', 'fsconvert', 'recluster'].includes(op) ? op : null;
}

// per-kind texts for the run screen (clone/move/alloc keep their bespoke copy)
function runText(ctx, kind) {
  kind = textKind(ctx.state.run) ?? kind;
  if (kind === 'clone') return { runTitle: S.clone.runTitle, why: S.clone.runWhy, powerBody: S.clone.powerBody, cancelBody: S.clone.cancelBody };
  if (kind === 'alloc') return { runTitle: S.alloc.runTitle, why: S.alloc.planSafe, powerBody: S.alloc.powerBody, cancelBody: S.alloc.cancelBody };
  if (S.op?.[kind]) return { runTitle: S.op[kind].runTitle, why: '', powerBody: S.op[kind].powerBody, cancelBody: S.op[kind].cancelBody };
  return { runTitle: S.move.runTitle, why: S.move.planSafe1, powerBody: S.move.powerBody, cancelBody: S.move.cancelBody };
}

export function runScreen(ctx, st) {
  const run = ctx.state.run;
  if (!run) return h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.run.waiting);
  const kindSteps = stepsFor(run.kind);
  const ov = pct(run.overall.done, run.overall.total);
  const remaining = run.rate ? (run.overall.total - run.overall.done) / run.rate : null;
  const isClone = run.kind === 'clone';
  const { runTitle, why: runWhy, powerBody, cancelBody } = runText(ctx, run.kind);
  guide.stick(
    guide.section(T('実行中の状態', 'While it runs'), guide.list([
      powerBody,
      T('進捗は CLI が出すイベントをそのまま表示しています。', 'Progress shows the events the CLI emits, as they arrive.'),
    ]), 'info') +
    guide.warn(cancelBody)
  );
  const rows = h('div', { class: 'run-parts' },
    run.parts.map((pt) => h('div', { class: `rp ${pt.state}`, 'data-test': pt.step ? `run-step-${pt.index}` : undefined },
      h('div', { class: 'rp-t' },
        h('span', { class: 'rp-name' }, pt.label),
        h('span', { class: 'rp-st', html:
          pt.state === 'done' ? `${iconHtml('check', 13)} ${pt.step ? T('完了', 'Done') : pt.verified === false ? '' : T('照合済み', 'Verified')}` : pt.state === 'active' ? (pt.step && !pt.total ? T('実行中', 'Running') : `${Math.round(pct(pt.done, pt.total))}%`) : T('待機中', 'Waiting') })),
      h('div', { class: 'meter tall' }, h('div', { class: 'meter-f', style: `width:${pt.step && !pt.total ? (pt.state === 'done' ? 100 : pt.state === 'active' ? 50 : 0) : pct(pt.done, pt.total)}%` })),
      pt.total ? h('div', { class: 'rp-by' }, `${fmtBytes(pt.done)} / ${fmtBytes(pt.total)}`) : null)));

  const failed = run.error || (run.exit != null && run.exit !== 0 && !run.cancelled);
  return wizFrame(ctx, kindSteps, runStepIdx(run.kind), {
    title: failed ? S.run.failedTitle : run.cancelled ? S.run.cancelled : run.done ? T('仕上げをしています', 'Finishing up') : runTitle,
    why: failed || run.cancelled ? '' : runWhy,
    content: h('div', { class: 'run' },
      failed ? callout('danger', 'error', S.run.failedTitle, run.error ?? T(`終了コード ${run.exit}${run.stderr ? ` — ${run.stderr}` : ''}`, `Exit code ${run.exit}${run.stderr ? ` — ${run.stderr}` : ''}`)) : null,
      run.cancelled ? callout('warn', 'warn', S.run.cancelled, cancelBody) : null,
      h('div', { class: 'run-ov' },
        h('div', { class: 'ro-top' },
          h('span', { class: 'ro-l' }, S.run.overall),
          h('span', { class: 'ro-pct' }, `${Math.floor(ov)}%`)),
        h('div', { class: 'meter big' }, h('div', { class: 'meter-f', style: `width:${ov}%` })),
        h('div', { class: 'ro-stats' },
          stat(S.run.elapsed, fmtDuration((Date.now() - run.start) / 1000)),
          stat(S.run.speed, fmtRate(run.rate)),
          stat(S.run.remain, run.done ? T('まもなく', 'Almost done') : eta(run.rate, run.overall.total - run.overall.done) ?? '—'),
          stat('', run.cmd ?? '')),
        h('div', { class: 'ro-step', 'data-test': 'run-now' }, icon('info', 14), h('span', {}, `${S.run.stepNow}: ${run.stepText}`))),
      h('h3', { class: 'run-h' }, run.kind === 'alloc' || ['split', 'merge'].includes(run.plan?.op) ? T('ステップごと', 'By step') : S.run.perPart),
      rows,
      callout('info', 'power', S.clone.powerTitle, powerBody)),
    foot: failed || run.cancelled
      ? [btn(T('計画へ戻る', 'Back to plan'), { ic: 'arrowL', onclick: () => ctx.go(run.kind === 'resume' ? 'resume' : run.kind === 'recover' ? 'recover/pick' : `${run.kind}/plan`) }), btn(T('ディスク一覧へ', 'To disk list'), { kind: 'primary', onclick: () => ctx.go('home') })]
      : [h('span', { class: 'run-note' }, cancelBody),
         btn(S.run.cancelRun, { kind: 'danger-ghost', ic: 'cancel', test: 'run-cancel', onclick: () => { ctx.cancelRun(); } })],
  });
}

function stat(k, v) {
  return h('div', { class: 'ro-stat' }, h('div', { class: 'ro-k' }, k), h('div', { class: 'ro-v' }, v));
}

export function doneScreen(ctx, st) {
  const run = ctx.state.run;
  const done = run?.done ?? (isMock ? ctx.mockDone?.() : null);
  const isClone = (run?.kind ?? 'clone') === 'clone';
  guide.stick(
    guide.section(T('完了', 'Done'), T('すべての処理が終わりました。下のチェックリストに沿って進めてください。', 'Everything is finished. Follow the checklist below.'), 'check')
  );
  const isAlloc = run?.kind === 'alloc';
  const op = S.op?.[textKind(run) ?? run?.kind];
  // op flows pick their next-steps text from S.op (wipe/convert have variants)
  const opItems = op ? [
    op.next1,
    run?.kind === 'wipe' ? (ctx.state.wipe?.partition == null ? op.nextDisk1 : op.nextPart1) : op.next2,
    run?.kind === 'convert' ? (ctx.state.convert?.to === 'gpt' ? op.next2G : op.next2M)
      : run?.kind === 'media' ? op.next3 : null,
    run?.kind === 'media' && ctx.state.media?.kind === 'iso' ? op.isoNote : null,
  ] : [];
  const items = isClone ? [S.clone.next1, S.clone.next2] : isAlloc ? [S.alloc.next1, S.alloc.next2] : opItems;
  const extend = isClone && done?.extend_c;
  const movedNote = isClone && done?.moved;
  const isMove = !isClone && !isAlloc && !op;
  const isResume = run?.kind === 'resume';
  const doneTitle = isAlloc ? S.alloc.doneTitle : isMove ? S.move.doneTitle
    : run?.kind === 'convert' ? (ctx.state.convert?.to === 'gpt' ? op.doneTitleG : op.doneTitleM)
    : op ? op.doneTitle : S.clone.doneTitle;
  const doneWhy = isAlloc ? S.alloc.doneWhy : isMove ? S.move.doneWhy
    : run?.kind === 'convert' ? (ctx.state.convert?.to === 'gpt' ? op.doneWhyG : op.doneWhyM)
    : op ? op.doneWhy : S.clone.doneWhy;
  return wizFrame(ctx, stepsFor(run?.kind ?? 'clone'), doneStepIdx(run?.kind ?? 'clone'), {
    title: doneTitle,
    why: doneWhy,
    content: h('div', { 'data-test': 'run-done' },
      callout('ok', 'check', isResume ? S.resume.doneTitle : doneTitle,
        done?.seconds ? T(`所要時間: ${fmtDuration(done.seconds)}`, `Time taken: ${fmtDuration(done.seconds)}`) : null),
      h('h3', { class: 'run-h' }, S.clone.nextTitle),
      h('ol', { class: 'next-list' },
        items.filter(Boolean).map((t) => h('li', {}, t)),
        extend ? h('li', {}, S.clone.next3, h('div', { class: 'cmdline' },
          h('code', {}, done.extend_c),
          btn(S.common.copy, { ic: 'copy', kind: 'ghost sm', onclick: (e) => copyBtn(e.currentTarget, done.extend_c) }))) : null,
        isClone && !extend ? h('li', {}, S.clone.next3b) : null,
        isClone && done?.online_cmd ? h('li', {}, S.clone.nextOnline, h('div', { class: 'cmdline' },
          h('code', {}, done.online_cmd),
          btn(S.common.copy, { ic: 'copy', kind: 'ghost sm', onclick: (e) => copyBtn(e.currentTarget, done.online_cmd) }))) : null,
        isClone && done?.bitlocker_reenable ? h('li', { class: 'li-warn' }, S.clone.next4) : null,
        isMove ? h('li', {}, S.move.next1, h('div', { class: 'cmdline' },
          h('code', {}, S.clone.extendCmd),
          btn(S.common.copy, { ic: 'copy', kind: 'ghost sm', onclick: (e) => copyBtn(e.currentTarget, S.clone.extendCmd) }))) : null,
        movedNote ? h('li', { class: 'li-note' }, S.clone.movedNote) : null),
      h('div', { class: 'done-btns' },
        // schedule ops end back at the schedule list, which re-reads its document
        ['schedule', 'schedrun', 'schedrm'].includes(run?.kind)
          ? btn(S.op[run.kind].backToSched ?? T('予約バックアップの一覧へ戻る', 'Back to scheduled backups'), { kind: 'primary', test: 'done-home', onclick: () => { ctx.state.schedDoc = null; ctx.state.schedErr = null; ctx.refresh().then(() => ctx.go('schedules')); } })
          : btn(T('ディスク一覧へ戻る', 'Back to disk list'), { kind: 'primary', onclick: () => ctx.refresh().then(() => ctx.go('home')) }),
        btn(T('ログを開く', 'Open logs'), { ic: 'folder', onclick: () => invoke('open_logs') }))),
    foot: null,
  });
}

function copyBtn(el, text) {
  navigator.clipboard?.writeText(text).then(() => {
    const s = el.querySelector('span');
    if (s) { const old = s.textContent; s.textContent = S.common.copied; setTimeout(() => (s.textContent = old), 1500); }
  });
}

function disk(ctx, n) {
  return (ctx.state.disks ?? []).find((d) => d.number === n);
}
