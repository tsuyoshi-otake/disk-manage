// 「C: を広げる」wizard: pick a target, a donor after it, a size, review the
// CLI's pre-checks and composite plan, then run partmove allocate.
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes, fmtMiB } from './fmt.js';
import * as guide from './guide.js';
import { h, btn, callout, diskBar, partTable, simpleDialog } from './components.js';
import { invoke, isMock } from './backend.js';
import { wizFrame, wizNav, runScreen, doneScreen, askConfirm, pseudoDisk, ALLOC_STEPS } from './wizards.js';

const GiB = 1 << 30, MiB = 1 << 20;

export function allocScreen(ctx) {
  const st = ctx.state.alloc;
  const sub = ctx.route.split('/')[1] ?? 'target';
  const body = {
    target: allocTarget, donor: allocDonor, size: allocSize,
    checks: allocChecks, plan: allocPlan, run: runScreen, done: doneScreen,
  }[sub]?.(ctx, st);
  return body ?? allocTarget(ctx, st);
}

function disk(ctx, n) {
  return (ctx.state.disks ?? []).find((d) => d.number === n);
}
function part(d, n) {
  return (d?.partitions ?? []).find((p) => p.number === n);
}
function after(d, p) {
  return (d?.partitions ?? []).filter((q) => q.start > p.start + p.length - 1);
}
// donors need NTFS so Windows can shrink them online; recovery/EFI/etc. are
// moved automatically when they sit in between but are never picked directly,
// and a mid-move one is out until resumed
function donorable(p) {
  return p.kind === 'basic' && p.volume && p.volume.fs === 'NTFS';
}
function donorWhy(p) {
  if (p.kind === 'moving') return S.alloc.dnrMoving;
  if (p.kind !== 'basic') return T('データ パーティションだけが対象です (回復・システム領域は自動でずらします)', 'Only data partitions can be chosen (recovery and system areas are shifted automatically)');
  return T('NTFS ではないかボリュームがありません', 'Not NTFS, or no volume');
}
function growable(d, p) {
  return donorable(p) && after(d, p).some(donorable);
}
function allowSystem(d) {
  return d?.system === true;
}

// ---------- 1. 広げるパーティション ----------------------------------------

function allocTarget(ctx, st) {
  guide.stick(
    guide.section(T('「C: を広げる」とは', 'What "Extend C:" does'), T('後ろにあるパーティションを縮めて、選んだ領域をその分だけ大きくします。C: がいっぱいで D: に余裕があるときのための機能です。', 'Shrinks a partition after the chosen one and grows the chosen one by the same amount. Meant for when C: is full and D: has room to spare.'), 'resize') +
    guide.section(T('このステップで', 'In this step'), guide.list([
      T('広げたいパーティションを選びます (通常は C:)。', 'Choose the partition to extend (usually C:).'),
      T('NTFS のボリュームだけ選べます。後ろに縮小できる領域が必要です。', 'Only NTFS volumes can be chosen. A shrinkable partition after it is needed.'),
      T('起動中の Windows の C: でも、後ろをずらせる間は広げられます。', 'Even the running Windows\' C: can be extended, as long as what follows it can be shifted.'),
    ]), 'check')
  );
  const disks = (ctx.state.disks ?? []).filter((d) => d.style === 'gpt' && !d.error);
  if (st.target == null) {
    const sys = disk(ctx, ctx.state.systemDisk);
    const c = (sys?.partitions ?? []).find((p) => (p.volume?.letters ?? []).includes('C:'));
    if (c && growable(sys, c)) { st.disk = sys.number; st.target = c.number; }
  }
  const blocks = disks.map((d) => {
    const usable = (d.partitions ?? []).some((p) => growable(d, p));
    return h('div', { class: 'dcard-home' },
      h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)),
      diskBar(d, { selected: st.disk === d.number ? st.target : null }),
      partTable(d, {
        selected: st.disk === d.number ? st.target : null,
        movable: (p) => growable(d, p),
        onPick: (p) => {
          if (!growable(d, p)) return;
          Object.assign(st, { disk: d.number, target: p.number, donor: null, size: null, plan: null, probe: null });
          ctx.rerender();
        },
      }),
      usable ? null : h('div', { class: 'dim-note' }, S.alloc.noTarget));
  });
  return wizFrame(ctx, ALLOC_STEPS, 0, {
    title: S.alloc.tgtTitle, why: S.alloc.tgtWhy,
    content: h('div', { class: 'dcard-list' }, blocks),
    foot: wizNav(ctx, {
      next: () => ctx.go('alloc/donor'),
      nextDisabled: st.target == null, nextTitle: T('広げるパーティションを選んでください', 'Choose the partition to extend'),
      nextTest: 'alloc-next',
    }),
  });
}

// ---------- 2. 容量の出どころ ----------------------------------------------

function allocDonor(ctx, st) {
  const d = disk(ctx, st.disk);
  const tgt = part(d, st.target);
  if (!d || !tgt) return allocTarget(ctx, st);
  guide.stick(
    guide.section(T('空きの出どころ', 'Where the space comes from'), guide.list([
      T('対象より後ろにある NTFS ボリュームだけ選べます。', 'Only NTFS volumes after the target can be chosen.'),
      T('間に未割り当ての空きがあれば先に使い、足りない分だけ選んだパーティションを縮めます。', 'Unallocated space in between is used first; the chosen partition is shrunk only by the rest.'),
      T('間にあるパーティション (回復など) も必要な分だけずれます。', 'Partitions in between (such as recovery) are shifted as far as needed.'),
      T('別の Windows が入っていても GUID が変わらないのでブートは維持されます。', 'Even if it holds another Windows, its GUID does not change, so it still boots.'),
    ]), 'info')
  );
  const cands = after(d, tgt);
  if (st.donor == null) {
    const last = [...cands].reverse().find(donorable);
    if (last) st.donor = last.number;
  }
  const rows = cands.map((p) => {
    const ok = donorable(p);
    const v = p.volume ?? {};
    return h('button', {
      class: `dcard${st.donor === p.number ? ' sel' : ''}${ok ? '' : ' dim'}`,
      'data-test': `alloc-donor-${p.number}`,
      onclick: ok ? () => { st.donor = p.number; st.size = null; st.plan = null; st.probe = null; ctx.rerender(); } : undefined,
      onmouseenter: () => guide.show(guide.forPartition(d, p)),
      onmouseleave: () => guide.show(),
    },
      h('span', { class: 'radio' }),
      h('span', { class: 'dc-i' },
        h('span', { class: 'dc-t' },
          h('b', {}, `#${p.number} ${v.letters?.[0] ?? p.type_name}`),
          h('span', { class: 'dc-model' }, T(`${fmtBytes(p.length)} · 空き ${v.capacity ? fmtBytes(v.free) : '—'}`, `${fmtBytes(p.length)} · ${v.capacity ? fmtBytes(v.free) : '—'} free`)),
          p.bitlocker ? icon('lock', 14, 'bl') : null),
        ok ? null : h('span', { class: 'dc-why' }, icon('warn', 13), donorWhy(p))));
  });
  const el = h('div', {},
    h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, T(`ディスク ${d.number} — ${d.model}`, `Disk ${d.number} — ${d.model}`)), diskBar(d, { selected: st.donor ?? st.target })),
    rows.length ? h('div', { class: 'dcard-list' }, rows) : callout('warn', 'warn', S.alloc.noDonor));
  return wizFrame(ctx, ALLOC_STEPS, 1, {
    title: S.alloc.dnrTitle, why: S.alloc.dnrWhy,
    content: el,
    foot: wizNav(ctx, {
      back: () => ctx.go('alloc/target'),
      next: () => ctx.go('alloc/size'),
      nextDisabled: st.donor == null, nextTitle: T('空きの出どころを選んでください', 'Choose where the space comes from'),
      nextTest: 'alloc-next',
    }),
  });
}

// ---------- 3. サイズ -------------------------------------------------------

function probeKey(st) { return `${st.disk}:${st.target}:${st.donor}`; }

// a 1 MiB dry-run just to learn max_size; the real plan is fetched on checks
function probeAlloc(ctx, st, then) {
  if (st.probeKey === probeKey(st)) { then(); return; }
  st.probeKey = probeKey(st);
  st.probe = null; st.probeErr = null;
  invoke('plan_alloc', { disk: st.disk, from: st.donor, to: st.target, size: MiB, allowSystem: allowSystem(disk(ctx, st.disk)) })
    .then((plan) => { st.probe = plan; ctx.rerender(); })
    .catch((e) => { st.probeErr = String(e); ctx.rerender(); });
}

function allocSize(ctx, st) {
  const d = disk(ctx, st.disk);
  const tgt = part(d, st.target);
  const dnr = part(d, st.donor);
  if (!d || !tgt || !dnr) return allocTarget(ctx, st);
  guide.stick(
    guide.section(T('いくつ移せるか', 'How much can be moved'), guide.list([
      T(`「最大」は #${dnr.number} がいま Windows に報告している縮小可能量と、間にある未割り当て領域の合計です。`, `"Max" is the shrinkable amount Windows currently reports for #${dnr.number} plus the unallocated space in between.`),
      T('ページファイルなどが置かれていると最大は小さくなります。', 'A pagefile or similar files on it make the maximum smaller.'),
      T('移した容量は対象のパーティションへそのまま足されます。', 'The space moved is added to the target partition as is.'),
    ]), 'info')
  );
  const num = h('input', { class: 'pos-input', type: 'number', min: 1, step: 1, 'data-test': 'alloc-size-num' });
  const slider = h('input', { class: 'pos-slider', type: 'range', min: GiB, step: GiB, 'data-test': 'alloc-size-slider' });
  const sum = h('div', { class: 'pos-sum' });
  const probeLine = h('div', { class: 'pos-ranges' });
  const blocked = h('div', {});
  const nextBtn = btn(S.common.next, { kind: 'primary', ic: 'arrowR', test: 'alloc-next', onclick: () => ctx.go('alloc/checks') });
  const refresh = () => {
    const max = st.probe?.max_size ?? null;
    // a pre-check failed even for the 1 MiB probe: say why and offer the remedies
    blocked.replaceChildren(...(st.probe?.blocked ? [blockedPanel(ctx, st.probe, () => recheckAlloc(ctx, st))] : []));
    if (max == null || st.probe?.blocked) {
      nextBtn.disabled = true;
      num.disabled = slider.disabled = true;
      sum.innerHTML = '';
      probeLine.replaceChildren(h('span', { class: 'pos-range' },
        st.probeErr ? T(`調べられませんでした: ${st.probeErr}`, `Could not check: ${st.probeErr}`)
          : st.probe?.blocked ? (max != null ? `${S.alloc.sizeMax}: ${fmtBytes(max)} — ${S.alloc.sizeWhyMax}` : '')
            : S.alloc.sizeProbe));
      return;
    }
    num.disabled = slider.disabled = false;
    const maxGiB = Math.max(1, Math.floor(max / GiB));
    num.max = maxGiB;
    slider.max = maxGiB * GiB;
    // max_size is the raw Get-PartitionSupportedSize figure and rarely MiB-aligned;
    // the journal/cli require alignment, so default to a sane aligned value (30 GiB
    // for the C: scenario, else the MiB-floored maximum).
    const aligned = Math.floor(max / MiB) * MiB;
    const def = Math.min(aligned, Math.max(GiB, Math.floor(Math.min(max, 30 * GiB) / GiB) * GiB));
    if (st.size == null || st.size > max || st.size % MiB !== 0) st.size = def;
    num.value = Math.max(1, Math.round(st.size / GiB));
    slider.value = st.size;
    const gapUsed = Math.min(st.size, st.probe?.free ?? 0);
    sum.innerHTML = T(`<b>${fmtBytes(st.size)}</b> を #${dnr.number} ${dnr.volume?.letters?.[0] ?? ''} から #${tgt.number} ${tgt.volume?.letters?.[0] ?? ''} へ移します`, `Moves <b>${fmtBytes(st.size)}</b> from #${dnr.number} ${dnr.volume?.letters?.[0] ?? ''} to #${tgt.number} ${tgt.volume?.letters?.[0] ?? ''}`) +
      (gapUsed > 0 ? ` (${S.alloc.planFree(fmtBytes(gapUsed))})` : '');
    probeLine.replaceChildren(h('span', { class: 'pos-range' }, `${S.alloc.sizeMax}: ${fmtBytes(max)} — ${S.alloc.sizeWhyMax}`));
    nextBtn.disabled = !(st.size >= MiB && st.size <= max && st.size % MiB === 0);
    nextBtn.title = nextBtn.disabled ? T('1 MiB 以上・最大以下にしてください', 'Enter at least 1 MiB and no more than the maximum') : '';
  };
  num.addEventListener('change', () => { st.size = Math.round(Number(num.value) * GiB); st.plan = null; refresh(); });
  slider.addEventListener('input', () => { st.size = Number(slider.value); st.plan = null; refresh(); });
  probeAlloc(ctx, st, () => {});
  setTimeout(refresh, 0);
  const el = h('div', {},
    h('div', { class: 'pos-now' }, T(`#${dnr.number} ${dnr.volume?.letters?.[0] ?? ''} は ${fmtBytes(dnr.length)} (空き ${fmtBytes(dnr.volume?.free)})`, `#${dnr.number} ${dnr.volume?.letters?.[0] ?? ''} is ${fmtBytes(dnr.length)} (${fmtBytes(dnr.volume?.free)} free)`) +
      T(` / #${tgt.number} ${tgt.volume?.letters?.[0] ?? ''} は ${fmtBytes(tgt.length)}`, ` / #${tgt.number} ${tgt.volume?.letters?.[0] ?? ''} is ${fmtBytes(tgt.length)}`)),
    h('div', { class: 'pos-row' },
      h('span', { class: 'pos-lab' }, S.alloc.sizeHint), num, h('span', { class: 'pos-unit' }, 'GiB')),
    slider, probeLine, sum, blocked);
  return wizFrame(ctx, ALLOC_STEPS, 2, {
    title: S.alloc.sizeTitle, why: S.alloc.sizeWhy,
    content: el,
    foot: [btn(S.common.back, { ic: 'arrowL', test: 'alloc-back', onclick: () => ctx.go('alloc/donor') }), nextBtn],
  });
}

// ---------- 4. 事前チェック --------------------------------------------------

function allocPlanFetch(ctx, st, onDone) {
  const key = `${probeKey(st)}:${st.size}`;
  if (st.planKey === key && st.plan) { onDone(); return; }
  st.planKey = key;
  invoke('plan_alloc', { disk: st.disk, from: st.donor, to: st.target, size: st.size, allowSystem: allowSystem(disk(ctx, st.disk)) })
    .then((plan) => { st.plan = plan; st.planErr = null; ctx.rerender(); })
    .catch((e) => { st.plan = null; st.planErr = String(e); ctx.rerender(); });
}

// drop both cached answers so the size probe and the checks run again
function recheckAlloc(ctx, st) {
  st.probeKey = null; st.probe = null; st.probeErr = null;
  st.planKey = null; st.plan = null; st.planErr = null;
  ctx.rerender();
}

// One row per check: reason (detail), what to do (fix), and for a failed check
// with a remedy the CLI names (`action`), a button that runs it.
export function checkRows(ctx, checks, onFixed) {
  return checks.map((c) => h('div', { class: `ck ${c.status}`, 'data-test': `check-${c.id}` },
    icon(c.status === 'ok' ? 'check' : c.status === 'warn' ? 'warn' : 'error', 16),
    h('div', { class: 'ck-b' },
      h('div', { class: 'ck-t' }, c.name, h('span', { class: 'ck-d' }, c.detail)),
      c.fix && c.status !== 'ok' ? h('div', { class: 'ck-f' }, c.fix) : null,
      c.status === 'fail' && c.action ? remedy(ctx, c.action, onFixed) : null)));
}

function remedy(ctx, action, onFixed) {
  const msg = h('span', { class: 'ck-msg' });
  const fail = (e) => { msg.className = 'ck-msg bad'; msg.textContent = String(e); };
  let b;
  if (action.kind === 'pagefile_off') {
    const letters = action.letters ?? [];
    b = btn(S.alloc.pfBtn, {
      kind: 'primary', cls: 'sm', ic: 'swap', test: 'remedy-pagefile',
      onclick: () => simpleDialog({
        title: S.alloc.pfTitle, ic: 'swap', body: S.alloc.pfBody(letters), warn: S.alloc.pfWarn, okLabel: S.alloc.pfOk,
        onOk: () => {
          b.disabled = true;
          msg.className = 'ck-msg'; msg.textContent = S.common.loading;
          invoke('fix_pagefile', { letters })
            .then(() => { msg.textContent = S.alloc.pfDone; onFixed(); })
            .catch((e) => { b.disabled = false; fail(e); });
        },
      }),
    });
  } else if (action.kind === 'hibernate_off') {
    b = btn(S.alloc.hibBtn, {
      kind: 'primary', cls: 'sm', ic: 'power', test: 'remedy-hibernate',
      onclick: () => simpleDialog({
        title: S.alloc.hibTitle, ic: 'power', body: S.alloc.hibBody, warn: S.alloc.hibWarn, okLabel: S.alloc.hibOk,
        onOk: () => {
          b.disabled = true;
          msg.className = 'ck-msg'; msg.textContent = S.common.loading;
          invoke('fix_hibernation')
            .then(() => { msg.textContent = S.alloc.hibDone; onFixed(); })
            .catch((e) => { b.disabled = false; fail(e); });
        },
      }),
    });
  } else if (action.kind === 'shadows_delete') {
    b = btn(S.alloc.shBtn, {
      kind: 'danger', cls: 'sm', ic: 'trash', test: 'remedy-shadows',
      onclick: () => simpleDialog({
        title: S.alloc.shTitle, ic: 'trash', body: S.alloc.shBody, warn: S.alloc.shWarn,
        okLabel: S.alloc.shOk, okKind: 'danger',
        onOk: () => {
          b.disabled = true;
          msg.className = 'ck-msg'; msg.textContent = S.common.loading;
          invoke('delete_shadows', { volume: action.volume })
            .then(() => { msg.textContent = S.alloc.shDone; onFixed(); })
            .catch((e) => { b.disabled = false; fail(e); });
        },
      }),
    });
  } else if (action.kind === 'reboot') {
    b = btn(S.alloc.rebootBtn, {
      kind: 'danger', cls: 'sm', ic: 'power', test: 'remedy-reboot',
      onclick: () => simpleDialog({
        title: S.alloc.rebootTitle, ic: 'power', body: S.alloc.rebootBody, warn: S.alloc.rebootWarn,
        okLabel: S.alloc.rebootBtn, okKind: 'danger',
        onOk: () => {
          b.disabled = true;
          invoke('reboot')
            .then((secs) => {
              msg.className = 'ck-msg'; msg.textContent = S.alloc.rebootDone(secs);
              cancel.hidden = false;
              if (isMock) onFixed();
            })
            .catch((e) => { b.disabled = false; fail(e); });
        },
      }),
    });
    const cancel = btn(S.alloc.rebootCancel, {
      cls: 'sm', ic: 'cancel', test: 'remedy-reboot-cancel',
      onclick: () => invoke('cancel_reboot')
        .then(() => { cancel.hidden = true; b.disabled = false; msg.className = 'ck-msg'; msg.textContent = S.alloc.rebootCanceled; })
        .catch(fail),
    });
    cancel.hidden = true;
    return h('div', { class: 'ck-act' }, b, cancel, msg);
  } else {
    return null; // a remedy this GUI does not know: the fix text still says what to do
  }
  return h('div', { class: 'ck-act' }, b, msg);
}

// shown on the size screen when even the probe is refused
function blockedPanel(ctx, plan, recheck) {
  const bad = (plan.checks ?? []).filter((c) => c.status === 'fail');
  return h('div', { class: 'blocked mt', 'data-test': 'alloc-blocked' },
    callout('danger', 'error', S.alloc.blockedTitle, S.alloc.blockedBody),
    h('div', { class: 'ck-list' }, checkRows(ctx, bad, recheck)),
    btn(S.alloc.chkRecheck, { ic: 'refresh', test: 'alloc-recheck', onclick: recheck }));
}

export function allocChecks(ctx, st) {
  guide.stick(
    guide.section(T('チェックの見方', 'Reading the checks'), guide.list([
      T('緑: 問題ありません。黄: 注意して進めます。赤: 直すまで進めません。', 'Green: no problem. Yellow: you can continue with care. Red: fix it before you can continue.'),
      T('直したら「もう一度チェック」で再確認できます。', 'Once fixed, click "Check again" to recheck.'),
    ]), 'check') +
    guide.section(T('ページファイルとは', 'What is the pagefile?'), T('Windows がメモリの溢れ分を置く隠しファイル (pagefile.sys) です。開かれている間はボリュームをロックして外せないので、そのドライブは移動できません。「ページファイルを移す」で C: へ移し、再起動すれば解除されます。', 'A hidden file (pagefile.sys) where Windows puts memory that does not fit in RAM. While it is open the volume cannot be locked and dismounted, so that drive cannot be moved. Move it to C: with "Move the pagefile" and restart to release it.'), 'info')
  );
  const body = h('div', {}, h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.alloc.chkProbing));
  const foot = h('div', { class: 'wiz-foot' });
  const render = () => {
    if (st.planErr) {
      body.replaceChildren(callout('danger', 'error', S.errors.loadFailed, st.planErr),
        h('div', { class: 'mt' }, btn(S.alloc.chkRecheck, { ic: 'refresh', test: 'alloc-recheck', onclick: () => { st.planKey = null; allocPlanFetch(ctx, st, render); } })));
      return;
    }
    const plan = st.plan;
    if (!plan) return;
    const rows = checkRows(ctx, plan.checks ?? [], () => recheckAlloc(ctx, st));
    const allOk = !plan.blocked && !(plan.checks ?? []).some((c) => c.status === 'fail');
    body.replaceChildren(
      ...(allOk ? [] : [callout('danger', 'error', S.alloc.blockedTitle, S.alloc.blockedBody)]),
      h('div', { class: 'ck-list', 'data-test': 'alloc-checks' }, rows),
      ...(allOk ? [callout('safe', 'shield', S.alloc.chkOkAll)] : []),
      h('div', { class: 'mt' }, btn(S.alloc.chkRecheck, { ic: 'refresh', test: 'alloc-recheck', onclick: () => { st.planKey = null; allocPlanFetch(ctx, st, render); } })));
    foot.replaceChildren(...wizNav(ctx, {
      back: () => ctx.go('alloc/size'),
      next: () => ctx.go('alloc/plan'),
      nextDisabled: !allOk, nextTitle: T('赤い項目を直してから進んでください', 'Fix the red items before continuing'),
      nextTest: 'alloc-next',
    }));
  };
  allocPlanFetch(ctx, st, render);
  setTimeout(render, 0);
  return wizFrame(ctx, ALLOC_STEPS, 3, {
    title: S.alloc.chkTitle, why: S.alloc.chkWhy,
    content: body, foot,
  });
}

// ---------- 5. 計画の確認 ---------------------------------------------------

export function stepLabel(s, d) {
  const p = part(d, s.partition);
  const name = `#${s.partition} ${p?.volume?.letters?.[0] ?? p?.type_name ?? s.kind_name ?? ''}`.trim();
  switch (s.kind) {
    case 'winre_disable': return S.alloc.stWinreDisable;
    case 'winre_enable': return S.alloc.stWinreEnable;
    case 'shrink': return `${S.alloc.stShrink(name)} (${fmtBytes(s.from_length)} → ${fmtBytes(s.new_length)})`;
    case 'move': return `${S.alloc.stMove(name)} (${fmtMiB(s.from)} → ${fmtMiB(s.to)})`;
    case 'extend': return `${S.alloc.stExtend(name)} (${fmtBytes(s.from_length)} → ${fmtBytes(s.new_length)})`;
    default: return `${name} (${s.kind})`;
  }
}

function allocAfterLayout(d, plan) {
  // apply the plan's geometry locally for the after diagram: each move carries
  // its own destination (existing gaps mean the shifts differ per partition),
  // and a partition with no step stays exactly where it is
  const parts = (d.partitions ?? []).map((p) => {
    const ext = plan.steps.find((s) => s.kind === 'extend' && s.partition === p.number);
    if (ext) return { ...p, length: ext.new_length };
    const mv = plan.steps.find((s) => s.kind === 'move' && s.partition === p.number);
    const sh = plan.steps.find((s) => s.kind === 'shrink' && s.partition === p.number);
    if (mv || sh) return { ...p, start: mv ? mv.to : p.start, length: sh ? sh.new_length : p.length, moved: true };
    return p;
  });
  return parts;
}

function allocPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d || st.target == null || st.donor == null || st.size == null) return allocTarget(ctx, st);
  if (st.plan?.blocked) return allocChecks(ctx, st); // never offer a plan the CLI refused
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('上が現在、下が実行後の配置です。黄色く示される領域が動きます。', 'Top: the current layout; bottom: the layout after the run. Areas shown in yellow move.'),
      T('番号リストが実際に実行するステップです。', 'The numbered list is the steps that will actually run.'),
      S.alloc.planBoot,
    ]), 'info') +
    guide.note(S.alloc.planSafe)
  );
  const body = h('div', { class: 'plan' }, h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading));
  const foot = h('div', { class: 'wiz-foot' });
  const renderPlan = (plan) => {
    const before = pseudoDisk(d, d.usable_start, d.usable_end, d.partitions);
    const after = pseudoDisk(d, d.usable_start, d.usable_end, allocAfterLayout(d, plan));
    const list = h('ol', { class: 'plan-list' }, (plan.steps ?? []).map((s) => h('li', {}, stepLabel(s, d))));
    const freeNote = (plan.free ?? 0) > 0
      ? h('div', { class: 'dim-note' }, S.alloc.planFree(fmtBytes(Math.min(plan.size, plan.free))))
      : null;
    body.replaceChildren(
      h('div', { class: 'plan-lbl' }, `${S.clone.before} — ${S.common.diskN(d.number)}`),
      diskBar(before, {}),
      h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
      h('div', { class: 'plan-lbl' }, `${S.clone.after} — ${S.common.diskN(d.number)}`),
      diskBar(after, {}),
      h('div', { class: 'plan-cols' },
        h('div', {}, h('h3', { class: 'plan-h' }, T('実行されること', 'What will run')), freeNote, list),
        h('div', {},
          callout('safe', 'shield', S.alloc.planSafe),
          callout('info', 'info', S.alloc.planBoot))));
    foot.replaceChildren(...wizNav(ctx, {
      back: () => ctx.go('alloc/checks'),
      next: () => askConfirm(ctx, d, S.alloc.confirm, () => startAllocRun(ctx, st)),
      nextLabel: T('確認へ進む', 'Continue to confirmation'), nextTest: 'alloc-next',
    }));
  };
  if (st.plan) renderPlan(st.plan);
  else allocPlanFetch(ctx, st, () => {});
  // while the plan loads or on error, poll once via rerender
  const iv = setInterval(() => {
    if (!document.body.contains(body)) { clearInterval(iv); return; }
    if (st.plan) { clearInterval(iv); renderPlan(st.plan); }
    else if (st.planErr) {
      clearInterval(iv);
      body.replaceChildren(callout('danger', 'error', S.errors.loadFailed, st.planErr),
        btn(T('チェックへ戻る', 'Back to checks'), { ic: 'arrowL', onclick: () => ctx.go('alloc/checks'), cls: 'mt' }));
    }
  }, 150);
  return wizFrame(ctx, ALLOC_STEPS, 4, {
    title: S.alloc.planTitle, why: S.alloc.planWhy,
    content: body, foot,
  });
}

function startAllocRun(ctx, st) {
  ctx.beginRun('alloc', `partmove allocate ${st.disk} --from ${st.donor} --to ${st.target} --size ${st.size}`);
  ctx.go('alloc/run');
  invoke('run_alloc', { disk: st.disk, from: st.donor, to: st.target, size: st.size, allowSystem: allowSystem(disk(ctx, st.disk)) })
    .catch((e) => ctx.runError(String(e)));
}
