// Home (disk list), resume and logs screens.
import { S, T, LANG } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes, fmtMiB, pct } from './fmt.js';
import * as guide from './guide.js';
import { h, chip, btn, callout, diskBar, partTable, confirmDialog, pageHeader, freeExtents, segmentsOf } from './components.js';
import { invoke } from './backend.js';
import { askConfirm, movable, moveSelectable } from './wizards.js';
import { stepLabel } from './alloc.js';
import { propsDialog, copyTargets } from './ops.js';
import { preosBanner } from './preos.js';
import { smStepLabel, splitWhy, mergeWhyA, mergeNext } from './splitmerge.js';
import { fsStepLabel, isFsOp, checkWhy, fsconvertWhy, reclusterWhy } from './fsops.js';
import { backupWhy } from './backup.js';

const MiB = 1 << 20;

// mirror of alloc.js's growable(): an NTFS volume with a later NTFS sibling it
// can take space from. Kept small — the wizard re-checks everything anyway.
function growable(d, p) {
  const ntfs = (q) => q.kind === 'basic' && q.volume?.fs === 'NTFS';
  return ntfs(p) && (d.partitions ?? []).some((q) => q.start >= p.start + p.length && ntfs(q));
}

// GUI-side mirrors of the CLI's certain refusals; the plan stays the authority.
function resizable(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (p.kind !== 'basic' && p.kind !== 'recovery') return S.home.noKindOp;
  if (p.volume?.fs !== 'NTFS') return T('NTFS ボリュームだけが対象です', 'Only NTFS volumes can be resized');
  return null;
}
function destructible(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (d.system && (p.volume?.letters ?? []).includes('C:')) return S.home.noSystemPart;
  if (d.system && p.kind === 'efi') return S.home.noSystemPart;
  return null;
}
function copyable(ctx, d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (p.bitlocker) return S.home.noBitlockerOp;
  const st = { disk: d.number, partition: p.number, srcLen: p.length, size: null };
  return copyTargets(ctx, st).some((t) => t.ok) ? null : S.home.noCopyDst;
}

export function homeScreen(ctx) {
  const st = ctx.state;
  guide.stick(
    guide.section(T('この画面について', 'About this screen'), T('PC に接続されているディスクと、その中のパーティションを一覧しています。', 'Lists the disks connected to this PC and the partitions on them.'), 'disks') +
    guide.section(T('ここからできること', 'What you can do here'), guide.list([
      T('パーティションを選ぶと、下に「できること」が出ます。', 'Select a partition to see below what you can do with it.'),
      T('ディスクやパーティションにカーソルを合わせると、このパネルが説明します。', 'Hover over a disk or partition and this panel explains it.'),
    ]), 'check')
  );
  const wrap = h('div', { class: 'home' });
  wrap.append(
    h('div', { class: 'home-head' },
      pageHeader(S.home.title, S.home.sub),
      h('div', { class: 'upd' }, `${S.home.updated}: ${st.disksAt ? st.disksAt.toLocaleTimeString(LANG === 'en' ? 'en-US' : 'ja-JP') : '—'}`)));
  if (st.disksError) {
    wrap.append(callout('danger', 'error', S.errors.loadFailed, String(st.disksError)),
      btn(S.common.retry, { ic: 'refresh', onclick: () => ctx.refresh(), cls: 'mt' }));
    return wrap;
  }
  if (st.volumesError) {
    wrap.append(callout('warn', 'warn', S.home.volErrTitle, S.home.volErrBody + ` (${st.volumesError})`));
  }
  if (!st.disks) {
    wrap.append(h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading),
      // CSS fades it in only once the wait passes a few seconds
      h('div', { class: 'loading-hint' }, S.home.slowHint));
    return wrap;
  }
  // the PreOS reservation banner sits with the other state callouts, above
  // the disk list — it must be visible before the user picks anything
  const banner = preosBanner(ctx);
  if (banner) wrap.append(banner);
  for (const d of st.disks) {
    wrap.append(diskCard(ctx, d));
    fetchAlign(ctx, d);
  }
  if (st.sel) wrap.append(actionBar(ctx));
  return wrap;
}

// align-check is read-only; results land in state.align and show as a chip
function fetchAlign(ctx, d) {
  if (d.error || d.style !== 'gpt') return;
  st_align(ctx)[d.number] ??= 'pending';
  if (st_align(ctx)[d.number] !== 'pending') return;
  invoke('align_check', { disk: d.number })
    .then((doc) => { ctx.state.align[d.number] = doc; if (ctx.route === 'home') ctx.rerender(); })
    .catch(() => { ctx.state.align[d.number] = null; });
}
function st_align(ctx) {
  return (ctx.state.align ??= {});
}
function alignChip(ctx, d) {
  const doc = ctx.state.align?.[d.number];
  if (!doc || doc === 'pending' || !doc.misaligned) return null;
  return chip(S.home.alignBad(doc.misaligned), 'warn');
}
function alignTitle(ctx, d) {
  const doc = ctx.state.align?.[d.number];
  if (!doc || doc === 'pending' || !doc.misaligned) return '';
  const bad = (doc.parts ?? []).filter((x) => x.off_mib !== 0);
  return S.home.alignTip(bad.map((x) => `#${x.number}`).join(', '));
}

function diskCard(ctx, d) {
  const st = ctx.state;
  const parts = d.partitions ?? [];
  const badges = [
    d.system ? chip(S.badge.system, 'sys') : null,
    d.virtual ? chip(S.badge.virtual) : null,
    d.removable ? chip(S.badge.removable, 'warn') : null,
    parts.some((p) => p.bitlocker) ? chip(S.badge.bitlocker, 'lock') : null,
    parts.some((p) => p.kind === 'moving') ? chip(T('移動が中断', 'Move interrupted'), 'warn') : null,
  ];
  const card = h('div', {
    class: 'dcard-home',
    onmouseenter: () => guide.show(guide.forDisk(d) + alignTitle(ctx, d)),
    onmouseleave: () => guide.show(),
  },
    h('div', { class: 'dc-head' },
      h('div', { class: 'dc-title' },
        h('span', { class: 'dc-n' }, T(`ディスク ${d.number}`, `Disk ${d.number}`)),
        h('span', { class: 'dc-model' }, d.model)),
      h('div', { class: 'dc-meta' },
        h('span', {}, fmtBytes(d.size)),
        d.bus ? chip(d.bus, 'bus') : null,
        chip((d.style ?? 'unknown').toUpperCase(), d.style === 'gpt' ? 'ok' : 'warn'),
        alignChip(ctx, d),
        badges)),
    d.error
      ? callout('warn', 'warn', S.home.errorTitle, d.error)
      : h('div', {},
          diskBar(d, {
            selected: st.sel?.disk === d.number && st.sel.part !== 'free' ? st.sel.part : null,
            selFree: st.sel?.disk === d.number && st.sel.part === 'free' ? st.sel.seg?.start : null,
            onPick: (p, el, seg) => pick(ctx, d, p, seg),
          }),
          partTable(d, {
            selected: st.sel?.disk === d.number && st.sel.part !== 'free' ? st.sel.part : null,
            onPick: (p) => pick(ctx, d, p),
          }),
          diskActions(ctx, d)));
  return card;
}

// per-disk operations (#16 convert, #18 wipe/recover, #11 create on free space)
function diskActions(ctx, d) {
  const free = freeExtents(d);
  const biggest = free.reduce((a, e) => Math.max(a, e.length), 0);
  const noFree = d.style !== 'gpt' || !free.length || biggest < MiB;
  const convTo = d.style === 'gpt' ? 'mbr' : 'gpt';
  return h('div', { class: 'dacts' },
    btn(S.home.diskCreate, {
      kind: 'ghost sm', ic: 'plus', test: `dact-create-${d.number}`,
      disabled: noFree, title: noFree ? S.home.noFree : '',
      onclick: () => {
        const seg = free.reduce((a, e) => (e.length > a.length ? e : a), free[0]);
        ctx.state.create = { disk: d.number, seg: { start: seg.start, length: seg.length }, size: null, ptype: 'data', fs: 'ntfs', label: '', letter: 'auto', plan: null };
        ctx.go('create/options');
      },
    }),
    btn(d.style === 'gpt' ? S.home.diskConvertM : S.home.diskConvertG, {
      kind: 'ghost sm', ic: 'swap', test: `dact-convert-${d.number}`,
      // a system disk may convert MBR -> GPT only (Windows' mbr2gpt path);
      // GPT -> MBR on it would be unbootable, so it stays refused
      disabled: d.error || (d.style !== 'gpt' && d.style !== 'mbr') || (d.system && d.style !== 'mbr'),
      title: d.error ? '' : d.system && d.style !== 'mbr' ? S.home.noSystemDiskOp : d.style !== 'gpt' && d.style !== 'mbr' ? T('不明な形式のディスクです', 'Unknown disk format') : '',
      onclick: () => { ctx.state.convert = { disk: d.number, to: convTo, plan: null }; ctx.go('convert/plan'); },
    }),
    btn(S.home.diskRecover, {
      kind: 'ghost sm', ic: 'refresh', test: `dact-recover-${d.number}`,
      disabled: d.error || d.style !== 'gpt',
      title: d.style !== 'gpt' ? S.home.noMbr : '',
      onclick: () => { ctx.state.recover = { disk: d.number, deep: false, candidates: null, scanned: false, pick: null, plan: null }; ctx.go('recover/scan'); },
    }),
    btn(S.home.diskWipe, {
      kind: 'ghost sm', ic: 'wipe', test: `dact-wipe-${d.number}`,
      disabled: !!d.system || !!d.error, title: d.system ? S.home.noSystemDiskOp : '',
      onclick: () => { ctx.state.wipe = { disk: d.number, partition: null, verify: true, trim: false, plan: null }; ctx.go('wipe/options'); },
    }));
}

function pick(ctx, d, p, seg) {
  const st = ctx.state;
  if (!p) {
    st.sel = null;
  } else if (p === 'free') {
    st.sel = { disk: d.number, part: 'free', seg: { start: seg.start, length: seg.length } };
    guide.stick(guide.forPartition(d, 'free'));
  } else {
    st.sel = { disk: d.number, part: p.number };
    guide.stick(guide.forPartition(d, p));
  }
  ctx.rerender();
}

function actionBar(ctx) {
  const st = ctx.state;
  const d = st.disks.find((x) => x.number === st.sel.disk);
  if (!d) return h('span');
  // a free-space segment: create lives here (#11)
  if (st.sel.part === 'free') {
    const seg = st.sel.seg;
    const ok = d.style === 'gpt' && seg.length >= MiB;
    return h('div', { class: 'actbar' },
      h('div', { class: 'act-sel' }, S.home.selFree(d.number, fmtBytes(seg.length))),
      h('div', { class: 'act-btns' },
        btn(S.home.actCreate, {
          ic: 'plus', kind: 'primary', test: 'act-create',
          disabled: !ok, title: ok ? '' : S.home.noFree,
          onclick: () => {
            ctx.state.create = { disk: d.number, seg, size: null, ptype: 'data', fs: 'ntfs', label: '', letter: 'auto', plan: null };
            ctx.go('create/options');
          },
        })));
  }
  const p = (d?.partitions ?? []).find((x) => x.number === st.sel.part);
  if (!d || !p) return h('span');
  const mv = movable(d, p);
  const moveReason = { sysvol: S.move.sysvol, moving: S.move.moving, novol: S.move.noVolume, kind: S.move.noKind }[mv] ?? null;
  const resizeWhy = resizable(d, p);
  const delWhy = destructible(d, p);
  const copyWhy = copyable(ctx, d, p);
  // properties open on GPT (type GUID + attribute bits) and MBR (type byte +
  // active flag) alike; only a mid-move partition is off-limits
  const propsWhy = p.kind === 'moving' ? S.home.noMoving : null;
  const splitNo = splitWhy(d, p);
  const mergeNo = mergeWhyA(d, p);
  const checkNo = checkWhy(d, p);
  const fcNo = fsconvertWhy(d, p);
  const rcNo = reclusterWhy(d, p);
  const label = `#${p.number} ${p.volume?.letters?.[0] ?? p.type_name} (${fmtBytes(p.length)})`;
  return h('div', { class: 'actbar' },
    h('div', { class: 'act-sel' }, T('選択中: ', 'Selected: '), h('b', {}, T(`ディスク ${d.number} ${label}`, `Disk ${d.number} ${label}`))),
    h('div', { class: 'act-btns' },
      btn(S.home.actionAlloc, {
        ic: 'grow', kind: 'primary', test: 'act-alloc',
        disabled: !growable(d, p), title: growable(d, p) ? '' : T('後ろに縮小できる NTFS ボリュームがありません', 'No shrinkable NTFS volume after it'),
        onclick: () => { ctx.state.alloc = { disk: d.number, target: p.number, donor: null, size: null, plan: null, probe: null }; ctx.go('alloc/donor'); },
      }),
      btn(S.home.actResize, {
        ic: 'resize', test: 'act-resize',
        disabled: !!resizeWhy, title: resizeWhy ?? '',
        onclick: () => { ctx.state.resize = { disk: d.number, partition: p.number, size: null, bounds: null, boundsKey: null, plan: null }; ctx.go('resize/size'); },
      }),
      btn(S.home.actionMove, {
        ic: 'move', test: 'act-move',
        disabled: !moveSelectable(d, p), title: moveReason ?? '',
        onclick: () => { ctx.state.move = { disk: d.number, part: p.number, to: null, opts: {}, plan: null }; ctx.go('move/position'); },
      }),
      btn(S.home.actSplit, {
        ic: 'split', test: 'act-split',
        disabled: !!splitNo, title: splitNo ?? '',
        onclick: () => { ctx.state.split = { disk: d.number, partition: p.number, dirs: [], label: '', letter: 'auto', plan: null }; ctx.go('split/folders'); },
      }),
      btn(S.home.actMerge, {
        ic: 'merge', test: 'act-merge',
        disabled: !!mergeNo, title: mergeNo ?? '',
        onclick: () => { ctx.state.merge = { disk: d.number, a: p.number, b: mergeNext(d, p)?.number ?? null, plan: null }; ctx.go('merge/b'); },
      }),
      btn(S.home.actBackup, {
        ic: 'backup', test: 'act-backup',
        disabled: !!backupWhy(d, p), title: backupWhy(d, p) ?? '',
        onclick: () => { ctx.state.backup = { disk: d.number, partition: p.number, to: '', incremental: false, base: '', compress: false, plan: null }; ctx.go('backup/options'); },
      }),
      btn(S.home.actSchedule, {
        ic: 'sched', test: 'act-sched',
        disabled: !!backupWhy(d, p), title: backupWhy(d, p) ?? '',
        onclick: () => { ctx.state.schedule = { disk: d.number, partition: p.number, dir: null, every: 'daily', days: [], at: '03:00', full_every: 7, keep_chains: 2, compress: false, name: '', plan: null }; ctx.go('schedule/options'); },
      }),
      btn(S.home.actCopyP, {
        ic: 'copy', test: 'act-copy',
        disabled: !!copyWhy, title: copyWhy ?? '',
        onclick: () => { ctx.state.copy = { disk: d.number, partition: p.number, srcLen: p.length, dst: null, size: null, grow: false, letter: 'none', plan: null }; ctx.go('copy/target'); },
      }),
      btn(S.home.actCheck, {
        ic: 'shield', test: 'act-check',
        disabled: !!checkNo, title: checkNo ?? '',
        onclick: () => { ctx.state.check = { disk: d.number, partition: p.number, mode: 'scan', plan: null }; ctx.go('check/options'); },
      }),
      btn(S.home.actFsconv, {
        ic: 'swap', test: 'act-fsconvert',
        disabled: !!fcNo, title: fcNo ?? '',
        onclick: () => { ctx.state.fsconvert = { disk: d.number, partition: p.number, to: null, stage: '', acceptLoss: false, plan: null }; ctx.go('fsconvert/options'); },
      }),
      btn(S.home.actRecluster, {
        ic: 'resize', test: 'act-recluster',
        disabled: !!rcNo, title: rcNo ?? '',
        onclick: () => { ctx.state.recluster = { disk: d.number, partition: p.number, cluster: 4096, stage: '', plan: null }; ctx.go('recluster/options'); },
      }),
      btn(S.home.actFormat, {
        ic: 'format', test: 'act-format',
        disabled: !!delWhy, title: delWhy ?? '',
        onclick: () => { ctx.state.format = { disk: d.number, partition: p.number, fs: null, label: '', full: false, plan: null }; ctx.go('format/options'); },
      }),
      btn(S.home.actDelete, {
        ic: 'trash', test: 'act-delete',
        disabled: !!delWhy, title: delWhy ?? '',
        onclick: () => { ctx.state.delete = { disk: d.number, partition: p.number, plan: null }; ctx.go('delete/plan'); },
      }),
      btn(S.home.actWipe, {
        ic: 'wipe', test: 'act-wipe',
        disabled: !!delWhy, title: delWhy ?? '',
        onclick: () => { ctx.state.wipe = { disk: d.number, partition: p.number, verify: true, trim: false, plan: null }; ctx.go('wipe/options'); },
      }),
      btn(S.home.actProps, {
        ic: 'tag', test: 'act-props',
        disabled: !!propsWhy, title: propsWhy ?? '',
        onclick: () => propsDialog(ctx, d, p),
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
    guide.section(T('中断した作業の再開', 'Resuming an interrupted operation'), T('移動・容量移動の途中で PC が止まると、ジャーナルに進捗が残り、ここから安全に続きを実行できます。', 'If the PC stops in the middle of a move or a space reallocation, the journal keeps the progress and you can safely continue from here.'), 'resume') +
    guide.section(T('仕組み', 'How it works'), guide.list([
      T('コピーは 1 チャンクごとにジャーナルへ記録されています。', 'Every copied chunk is recorded in the journal.'),
      T('途中のパーティションは専用タイプのままで、Windows からは見えません。', 'A partition in mid-move keeps a special type and is hidden from Windows.'),
      T('再開はジャーナルの内容とディスクを照合してから行われます。', 'Resume checks the journal against the disk before it continues.'),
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
  // split / merge / fsconvert / recluster: a step list like allocate,
  // no inner copy journal
  const isSm = j.kind === 'split' || j.kind === 'merge';
  const isFs = isFsOp(j.kind);
  const stepped = isAlloc || isSm || isFs;
  const grid = isSm || isFs
    ? h('div', { class: 'j-grid' },
        jrow(S.common.diskN(0).replace(' 0', ''), `${S.common.diskN(j.disk)}${d ? ` — ${d.model}` : ''}`),
        jrow(S.resume.op, S.op[j.kind].name),
        jrow(S.resume.stepsDone, `${j.done_steps} / ${j.total_steps}`))
    : isAlloc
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
  const stepsList = stepped
    ? h('ol', { class: 'plan-list j-steps', 'data-test': 'resume-steps' },
        (j.steps ?? []).map((s) => h('li', { class: s.n <= (j.done_steps ?? 0) ? 'done' : '' },
          `${s.n <= (j.done_steps ?? 0) ? '✓ ' : ''}${isSm ? smStepLabel(s, d) : isFs ? fsStepLabel(s, d) : stepLabel(s, d)}`)))
    : null;
  const found = isSm ? (j.kind === 'split' ? S.resume.foundSplit : S.resume.foundMerge)
    : isFs ? (j.kind === 'fsconvert' ? S.resume.foundFsconv : S.resume.foundRecluster)
    : isAlloc ? S.resume.foundAlloc : S.resume.found;
  const warnText = isSm || isFs ? S.op[j.kind].confirm : isAlloc ? S.alloc.confirm : S.confirm.moveWarn;
  const bar = stepped
    ? h('div', { class: 'meter tall' }, h('div', { class: 'meter-f', style: `width:${pct(j.done_steps, j.total_steps)}%` }))
    : h('div', { class: 'meter tall' }, h('div', { class: 'meter-f', style: `width:${pct(j.done, j.length)}%` }));
  wrap.append(
    h('div', { class: 'dcard-home journal' },
      j.error ? callout('danger', 'error', S.resume.broken, j.error) : callout('warn', 'warn', found),
      grid, stepsList, bar,
      h('div', { class: 'j-btns' },
        btn(S.resume.resumeBtn, {
          kind: 'primary', ic: 'resume', test: 'resume-run',
          onclick: () => {
            const target = d ?? { number: j.disk, model: '?', serial: '', size: 0, bus: '?' };
            askConfirm(ctx, target, warnText, () => {
              ctx.startRun(
                'resume',
                'partmove resume',
                'resume/run',
                (runId) => invoke('resume_move', { allowSystem: d?.system === true, runId }),
              );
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
  guide.stick(guide.section(T('実行ログについて', 'About run logs'), T('書き込みを伴う実行 (--apply) はすべてここに記録されます。確認した内容・計画・結果が残るので、あとから何を実行したか追えます。', 'Every run that writes (--apply) is logged here with what was confirmed, the plan and the result, so you can trace later what was run.'), 'logs'));
  invoke('open_logs').catch(() => {});
  return h('div', { class: 'home' },
    pageHeader(S.logs.title, S.logs.body),
    h('div', { class: 'dcard-home' },
      h('div', { class: 'jrow' }, h('div', { class: 'j-k' }, S.logs.path), h('div', { class: 'j-v mono' }, ctx.state.info?.logs ?? '—')),
      h('div', { class: 'j-btns' }, btn(S.logs.open, { kind: 'primary', ic: 'folder', onclick: () => invoke('open_logs') }))),
    diagCard());
}

// 「問題を報告」: partmove diag → the zip, selected in Explorer
function diagCard() {
  const out = h('div', { class: 'j-v' });
  const make = btn(S.diag.make, {
    kind: 'primary', ic: 'folder', test: 'make-diag',
    onclick: () => {
      make.disabled = true;
      out.replaceChildren(S.diag.busy);
      invoke('make_diag')
        .then((ev) => {
          const missing = (ev.files ?? []).filter((f) => f.error).length;
          out.replaceChildren(
            h('div', { class: 'mono' }, ev.zip),
            h('div', null, S.diag.done(ev.files?.length ?? 0, missing)),
            h('div', null, S.diag.attach, ' ', h('span', { class: 'mono' }, S.diag.issueUrl)));
        })
        .catch((e) => out.replaceChildren(callout('danger', 'error', S.diag.failed, String(e))))
        .finally(() => { make.disabled = false; });
    },
  });
  return h('div', { class: 'dcard-home' },
    h('div', { class: 'jrow' }, h('div', { class: 'j-k' }, S.diag.title), h('div', { class: 'j-v' }, S.diag.body)),
    h('div', { class: 'jrow' }, h('div', { class: 'j-k' }, ''), out),
    h('div', { class: 'j-btns' }, make));
}
