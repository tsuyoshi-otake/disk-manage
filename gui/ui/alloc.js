// 「C: を広げる」wizard: pick a target, a donor after it, a size, review the
// CLI's pre-checks and composite plan, then run partmove allocate.
import { S } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes, fmtMiB } from './fmt.js';
import * as guide from './guide.js';
import { h, btn, callout, diskBar, partTable } from './components.js';
import { invoke } from './backend.js';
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
  if (p.kind !== 'basic') return 'データ パーティションだけが対象です (回復・システム領域は自動でずらします)';
  return 'NTFS ではないかボリュームがありません';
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
    guide.section('「C: を広げる」とは', '後ろにあるパーティションを縮めて、選んだ領域をその分だけ大きくします。C: がいっぱいで D: に余裕があるときのための機能です。', 'resize') +
    guide.section('このステップで', guide.list([
      '広げたいパーティションを選びます (通常は C:)。',
      'NTFS のボリュームだけ選べます。後ろに縮小できる領域が必要です。',
      '起動中の Windows の C: でも、後ろをずらせる間は広げられます。',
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
      h('div', { class: 'dm-h' }, `ディスク ${d.number} — ${d.model}`),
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
      nextDisabled: st.target == null, nextTitle: '広げるパーティションを選んでください',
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
    guide.section('空きの出どころ', guide.list([
      '対象より後ろにある NTFS ボリュームだけ選べます。',
      '選んだパーティションは縮小され、データごと後ろへずらされます。',
      '間にあるパーティション (回復など) もいっしょにずれます。',
      '別の Windows が入っていても GUID が変わらないのでブートは維持されます。',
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
          h('span', { class: 'dc-model' }, `${fmtBytes(p.length)} · 空き ${v.capacity ? fmtBytes(v.free) : '—'}`),
          p.bitlocker ? icon('lock', 14, 'bl') : null),
        ok ? null : h('span', { class: 'dc-why' }, icon('warn', 13), donorWhy(p))));
  });
  const el = h('div', {},
    h('div', { class: 'disk-mini' }, h('div', { class: 'dm-h' }, `ディスク ${d.number} — ${d.model}`), diskBar(d, { selected: st.donor ?? st.target })),
    rows.length ? h('div', { class: 'dcard-list' }, rows) : callout('warn', 'warn', S.alloc.noDonor));
  return wizFrame(ctx, ALLOC_STEPS, 1, {
    title: S.alloc.dnrTitle, why: S.alloc.dnrWhy,
    content: el,
    foot: wizNav(ctx, {
      back: () => ctx.go('alloc/target'),
      next: () => ctx.go('alloc/size'),
      nextDisabled: st.donor == null, nextTitle: '空きの出どころを選んでください',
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
    guide.section('いくつ移せるか', guide.list([
      `「最大」は #${dnr.number} がいま Windows に報告している縮小可能量です。`,
      'ページファイルなどが置かれていると最大は小さくなります。',
      '移した容量は対象のパーティションへそのまま足されます。',
    ]), 'info')
  );
  const num = h('input', { class: 'pos-input', type: 'number', min: 1, step: 1, 'data-test': 'alloc-size-num' });
  const slider = h('input', { class: 'pos-slider', type: 'range', min: GiB, step: GiB, 'data-test': 'alloc-size-slider' });
  const sum = h('div', { class: 'pos-sum' });
  const probeLine = h('div', { class: 'pos-ranges' });
  const nextBtn = btn(S.common.next, { kind: 'primary', ic: 'arrowR', test: 'alloc-next', onclick: () => ctx.go('alloc/checks') });
  const refresh = () => {
    const max = st.probe?.max_size ?? null;
    if (max == null) {
      nextBtn.disabled = true;
      num.disabled = slider.disabled = true;
      sum.innerHTML = '';
      probeLine.replaceChildren(h('span', { class: 'pos-range' }, st.probeErr ? `調べられませんでした: ${st.probeErr}` : S.alloc.sizeProbe));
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
    sum.innerHTML = `<b>${fmtBytes(st.size)}</b> を #${dnr.number} ${dnr.volume?.letters?.[0] ?? ''} から #${tgt.number} ${tgt.volume?.letters?.[0] ?? ''} へ移します`;
    probeLine.replaceChildren(h('span', { class: 'pos-range' }, `${S.alloc.sizeMax}: ${fmtBytes(max)} — ${S.alloc.sizeWhyMax}`));
    nextBtn.disabled = !(st.size >= MiB && st.size <= max && st.size % MiB === 0);
    nextBtn.title = nextBtn.disabled ? '1 MiB 以上・最大以下にしてください' : '';
  };
  num.addEventListener('change', () => { st.size = Math.round(Number(num.value) * GiB); st.plan = null; refresh(); });
  slider.addEventListener('input', () => { st.size = Number(slider.value); st.plan = null; refresh(); });
  probeAlloc(ctx, st, () => {});
  setTimeout(refresh, 0);
  const el = h('div', {},
    h('div', { class: 'pos-now' }, `#${dnr.number} ${dnr.volume?.letters?.[0] ?? ''} は ${fmtBytes(dnr.length)} (空き ${fmtBytes(dnr.volume?.free)})` +
      ` / #${tgt.number} ${tgt.volume?.letters?.[0] ?? ''} は ${fmtBytes(tgt.length)}`),
    h('div', { class: 'pos-row' },
      h('span', { class: 'pos-lab' }, S.alloc.sizeHint), num, h('span', { class: 'pos-unit' }, 'GiB')),
    slider, probeLine, sum);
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

const FIX_FOR = {
  pagefile: S.alloc.chkPagefileFix,
  hibernation: S.alloc.chkHiberFix,
};

export function allocChecks(ctx, st) {
  guide.stick(
    guide.section('チェックの見方', guide.list([
      '緑: 問題ありません。黄: 注意して進めます。赤: 直すまで進めません。',
      '直したら「もう一度チェック」で再確認できます。',
    ]), 'check') +
    guide.section('ページファイルとは', 'Windows がメモリの溢れ分を置く隠しファイル (pagefile.sys) です。開かれている間はボリュームをロックして外せないので、そのドライブは移動できません。C: など別のドライブへ移して再起動すれば解除されます。', 'info')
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
    const rows = (plan.checks ?? []).map((c) => h('div', { class: `ck ${c.status}`, 'data-test': `check-${c.id}` },
      icon(c.status === 'ok' ? 'check' : c.status === 'warn' ? 'warn' : 'error', 16),
      h('div', { class: 'ck-b' },
        h('div', { class: 'ck-t' }, c.name, h('span', { class: 'ck-d' }, c.detail)),
        (c.fix || FIX_FOR[c.id]) && c.status !== 'ok' ? h('div', { class: 'ck-f' }, c.fix || FIX_FOR[c.id]) : null)));
    const allOk = !rows.length || !(plan.checks ?? []).some((c) => c.status === 'fail');
    body.replaceChildren(
      h('div', { class: 'ck-list', 'data-test': 'alloc-checks' }, rows),
      ...(allOk ? [callout('safe', 'shield', S.alloc.chkOkAll)] : []),
      h('div', { class: 'mt' }, btn(S.alloc.chkRecheck, { ic: 'refresh', test: 'alloc-recheck', onclick: () => { st.planKey = null; allocPlanFetch(ctx, st, render); } })));
    foot.replaceChildren(...wizNav(ctx, {
      back: () => ctx.go('alloc/size'),
      next: () => ctx.go('alloc/plan'),
      nextDisabled: !allOk, nextTitle: '赤い項目を直してから進んでください',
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
    case 'shrink': return `${name} ${S.alloc.stShrink} (${fmtBytes(s.from_length)} → ${fmtBytes(s.new_length)})`;
    case 'move': return `${name} ${S.alloc.stMove} (${fmtMiB(s.from)} → ${fmtMiB(s.to)})`;
    case 'extend': return `${name} ${S.alloc.stExtend} (${fmtBytes(s.from_length)} → ${fmtBytes(s.new_length)})`;
    default: return `${name} (${s.kind})`;
  }
}

function allocAfterLayout(d, plan) {
  // apply the plan's geometry locally for the after diagram
  const parts = (d.partitions ?? []).map((p) => {
    const ext = plan.steps.find((s) => s.kind === 'extend' && s.partition === p.number);
    if (ext) return { ...p, length: ext.new_length };
    const mv = plan.steps.find((s) => s.kind === 'move' && s.partition === p.number);
    const sh = plan.steps.find((s) => s.kind === 'shrink' && s.partition === p.number);
    if (mv || sh) return { ...p, start: mv ? mv.to : p.start + plan.size, length: sh ? sh.new_length : p.length, moved: true };
    return p;
  });
  return parts;
}

function allocPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!d || st.target == null || st.donor == null || st.size == null) return allocTarget(ctx, st);
  guide.stick(
    guide.section('計画の見方', guide.list([
      '上が現在、下が実行後の配置です。黄色く示される領域が動きます。',
      '番号リストが実際に実行するステップです。',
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
    body.replaceChildren(
      h('div', { class: 'plan-lbl' }, `${S.clone.before} — ${S.common.diskN(d.number)}`),
      diskBar(before, {}),
      h('div', { class: 'plan-arrow' }, icon('arrowR', 16, 'rot')),
      h('div', { class: 'plan-lbl' }, `${S.clone.after} — ${S.common.diskN(d.number)}`),
      diskBar(after, {}),
      h('div', { class: 'plan-cols' },
        h('div', {}, h('h3', { class: 'plan-h' }, '実行されること'), list),
        h('div', {},
          callout('safe', 'shield', S.alloc.planSafe),
          callout('info', 'info', S.alloc.planBoot))));
    foot.replaceChildren(...wizNav(ctx, {
      back: () => ctx.go('alloc/checks'),
      next: () => askConfirm(ctx, d, S.alloc.confirm, () => startAllocRun(ctx, st)),
      nextLabel: '確認へ進む', nextTest: 'alloc-next',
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
        btn('チェックへ戻る', { ic: 'arrowL', onclick: () => ctx.go('alloc/checks'), cls: 'mt' }));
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
