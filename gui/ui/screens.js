// Home (disk list), resume and logs screens.
import { S } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes, fmtMiB, pct } from './fmt.js';
import * as guide from './guide.js';
import { h, chip, btn, callout, diskBar, partTable, confirmDialog, pageHeader } from './components.js';
import { invoke } from './backend.js';
import { askConfirm, movable } from './wizards.js';
import { stepLabel } from './alloc.js';

// mirror of alloc.js's growable(): an NTFS volume with a later NTFS sibling it
// can take space from. Kept small — the wizard re-checks everything anyway.
function growable(d, p) {
  const ntfs = (q) => q.kind === 'basic' && q.volume?.fs === 'NTFS';
  return ntfs(p) && (d.partitions ?? []).some((q) => q.start >= p.start + p.length && ntfs(q));
}

export function homeScreen(ctx) {
  const st = ctx.state;
  guide.stick(
    guide.section('この画面について', 'PC に接続されているディスクと、その中のパーティションを一覧しています。', 'disks') +
    guide.section('ここからできること', guide.list([
      'パーティションを選ぶと、下に「できること」が出ます。',
      'ディスクやパーティションにカーソルを合わせると、このパネルが説明します。',
    ]), 'check')
  );
  const wrap = h('div', { class: 'home' });
  wrap.append(
    h('div', { class: 'home-head' },
      pageHeader(S.home.title, S.home.sub),
      h('div', { class: 'upd' }, `${S.home.updated}: ${st.disksAt ? st.disksAt.toLocaleTimeString('ja-JP') : '—'}`)));
  if (st.disksError) {
    wrap.append(callout('danger', 'error', S.errors.loadFailed, String(st.disksError)),
      btn(S.common.retry, { ic: 'refresh', onclick: () => ctx.refresh(), cls: 'mt' }));
    return wrap;
  }
  if (st.volumesError) {
    wrap.append(callout('warn', 'warn', S.home.volErrTitle, S.home.volErrBody + ` (${st.volumesError})`));
  }
  if (!st.disks) {
    wrap.append(h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading));
    return wrap;
  }
  for (const d of st.disks) {
    wrap.append(diskCard(ctx, d));
  }
  if (st.sel) wrap.append(actionBar(ctx));
  return wrap;
}

function diskCard(ctx, d) {
  const st = ctx.state;
  const parts = d.partitions ?? [];
  const badges = [
    d.system ? chip(S.badge.system, 'sys') : null,
    d.virtual ? chip(S.badge.virtual) : null,
    d.removable ? chip(S.badge.removable, 'warn') : null,
    parts.some((p) => p.bitlocker) ? chip(S.badge.bitlocker, 'lock') : null,
    parts.some((p) => p.kind === 'moving') ? chip('移動が中断', 'warn') : null,
  ];
  const card = h('div', {
    class: 'dcard-home',
    onmouseenter: () => guide.show(guide.forDisk(d)),
    onmouseleave: () => guide.show(),
  },
    h('div', { class: 'dc-head' },
      h('div', { class: 'dc-title' },
        h('span', { class: 'dc-n' }, `ディスク ${d.number}`),
        h('span', { class: 'dc-model' }, d.model)),
      h('div', { class: 'dc-meta' },
        h('span', {}, fmtBytes(d.size)),
        d.bus ? chip(d.bus, 'bus') : null,
        chip((d.style ?? 'unknown').toUpperCase(), d.style === 'gpt' ? 'ok' : 'warn'),
        badges)),
    d.error
      ? callout('warn', 'warn', S.home.errorTitle, d.error)
      : h('div', {},
          diskBar(d, {
            selected: st.sel?.disk === d.number ? st.sel.part : null,
            onPick: (p) => pick(ctx, d, p),
          }),
          partTable(d, {
            selected: st.sel?.disk === d.number ? st.sel.part : null,
            onPick: (p) => pick(ctx, d, p),
          })));
  return card;
}

function pick(ctx, d, p) {
  const st = ctx.state;
  if (!p || p === 'free') {
    st.sel = null;
  } else {
    st.sel = { disk: d.number, part: p.number };
    guide.stick(guide.forPartition(d, p));
  }
  ctx.rerender();
}

function actionBar(ctx) {
  const st = ctx.state;
  const d = st.disks.find((x) => x.number === st.sel.disk);
  const p = (d?.partitions ?? []).find((x) => x.number === st.sel.part);
  if (!d || !p) return h('span');
  const mv = movable(d, p);
  const moveReason = { sysvol: S.move.sysvol, moving: S.move.moving, novol: S.move.noVolume, kind: S.move.noKind }[mv] ?? null;
  const label = `#${p.number} ${p.volume?.letters?.[0] ?? p.type_name} (${fmtBytes(p.length)})`;
  return h('div', { class: 'actbar' },
    h('div', { class: 'act-sel' }, '選択中: ', h('b', {}, `ディスク ${d.number} ${label}`)),
    h('div', { class: 'act-btns' },
      btn(S.home.actionAlloc, {
        ic: 'resize', kind: 'primary', test: 'act-alloc',
        disabled: !growable(d, p), title: growable(d, p) ? '' : '後ろに縮小できる NTFS ボリュームがありません',
        onclick: () => { ctx.state.alloc = { disk: d.number, target: p.number, donor: null, size: null, plan: null, probe: null }; ctx.go('alloc/donor'); },
      }),
      btn(S.home.actionMove, {
        ic: 'move', test: 'act-move',
        disabled: mv !== true, title: moveReason ?? '',
        onclick: () => { ctx.state.move = { disk: d.number, part: p.number, to: null, opts: {}, plan: null }; ctx.go('move/position'); },
      }),
      btn(S.home.actionClone, {
        ic: 'migrate', test: 'act-clone',
        disabled: !d.source_ok, title: d.source_error ?? '',
        onclick: () => { ctx.state.clone = { source: d.number, target: null, opts: {}, plan: null }; ctx.go('clone/target'); },
      })));
}

// ---------------- resume ------------------

export function resumeScreen(ctx) {
  const st = ctx.state;
  const j = st.journal;
  guide.stick(
    guide.section('中断した作業の再開', '移動・容量移動の途中で PC が止まると、ジャーナルに進捗が残り、ここから安全に続きを実行できます。', 'resume') +
    guide.section('仕組み', guide.list([
      'コピーは 1 チャンクごとにジャーナルへ記録されています。',
      '途中のパーティションは専用タイプのままで、Windows からは見えません。',
      '再開はジャーナルの内容とディスクを照合してから行われます。',
    ]), 'info')
  );
  const wrap = h('div', { class: 'home' }, pageHeader(S.resume.title, ''));
  if (!j) {
    wrap.append(h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading));
    return wrap;
  }
  if (!j.exists) {
    wrap.append(h('div', { class: 'empty' },
      icon('check', 40, 'empty-ic'),
      h('div', { class: 'empty-t' }, S.resume.none),
      h('div', { class: 'empty-b' }, S.resume.noneWhy)));
    return wrap;
  }
  const d = st.disks?.find((x) => x.number === j.disk);
  const isAlloc = j.kind === 'alloc';
  const grid = isAlloc
    ? h('div', { class: 'j-grid' },
        jrow(S.common.diskN(0).replace(' 0', ''), `${S.common.diskN(j.disk)}${d ? ` — ${d.model}` : ''}`),
        jrow(S.resume.size, fmtMiB(j.size)),
        jrow(S.resume.stepsDone, `${j.done_steps} / ${j.total_steps}`),
        jrow(S.resume.phase,
          j.inner ? `${S.resume.phase}: ${j.inner.phase} — ${fmtMiB(j.inner.done)} / ${fmtMiB(j.inner.length)}` : '—'))
    : h('div', { class: 'j-grid' },
        jrow(S.common.diskN(0).replace(' 0', ''), `${S.common.diskN(j.disk)}${d ? ` — ${d.model}` : ''}`),
        jrow(S.resume.phase, j.phase ?? '—'),
        jrow(S.resume.progress, `${fmtMiB(j.done)} / ${fmtMiB(j.length)} (${Math.round(pct(j.done, j.length))}%)`),
        jrow(S.resume.from, fmtMiB(j.from)),
        jrow(S.resume.to, fmtMiB(j.to)));
  const stepsList = isAlloc
    ? h('ol', { class: 'plan-list j-steps' },
        (j.steps ?? []).map((s) => h('li', { class: s.n <= (j.done_steps ?? 0) ? 'done' : '' },
          `${s.n <= (j.done_steps ?? 0) ? '✓ ' : ''}${stepLabel(s, d)}`)))
    : null;
  const bar = isAlloc
    ? h('div', { class: 'meter tall' }, h('div', { class: 'meter-f', style: `width:${pct(j.done_steps, j.total_steps)}%` }))
    : h('div', { class: 'meter tall' }, h('div', { class: 'meter-f', style: `width:${pct(j.done, j.length)}%` }));
  wrap.append(
    h('div', { class: 'dcard-home journal' },
      j.error ? callout('danger', 'error', S.resume.broken, j.error) : callout('warn', 'warn', isAlloc ? S.resume.foundAlloc : S.resume.found),
      grid, stepsList, bar,
      h('div', { class: 'j-btns' },
        btn(S.resume.resumeBtn, {
          kind: 'primary', ic: 'resume', test: 'resume-run',
          onclick: () => {
            const target = d ?? { number: j.disk, model: '?', serial: '', size: 0, bus: '?' };
            askConfirm(ctx, target, isAlloc ? S.alloc.confirm : S.confirm.moveWarn, () => {
              ctx.beginRun('resume', `partmove resume`);
              ctx.go('resume/run');
              invoke('resume_move', { allowSystem: d?.system === true }).catch((e) => ctx.runError(String(e)));
            });
          },
        }))));
  return wrap;
}

function jrow(k, v) {
  return h('div', { class: 'jrow' }, h('div', { class: 'j-k' }, k), h('div', { class: 'j-v' }, v));
}

// ---------------- logs --------------------

export function logsScreen(ctx) {
  guide.stick(guide.section('実行ログについて', '書き込みを伴う実行 (--apply) はすべてここに記録されます。確認した内容・計画・結果が残るので、あとから何を実行したか追えます。', 'logs'));
  invoke('open_logs').catch(() => {});
  return h('div', { class: 'home' },
    pageHeader(S.logs.title, S.logs.body),
    h('div', { class: 'dcard-home' },
      h('div', { class: 'jrow' }, h('div', { class: 'j-k' }, S.logs.path), h('div', { class: 'j-v mono' }, ctx.state.info?.logs ?? '—')),
      h('div', { class: 'j-btns' }, btn(S.logs.open, { kind: 'primary', ic: 'folder', onclick: () => invoke('open_logs') }))));
}
