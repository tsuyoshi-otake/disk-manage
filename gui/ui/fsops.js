// check / fsconvert / recluster wizards (#83, #82, #84). Same plan -> checks ->
// typed confirm -> run -> done pattern as ops.js; the CLI's checks stay
// authoritative. `check` is the odd one: a read-only chkdsk or a surface scan
// IS the operation, so it streams without --apply and the process exit code
// is the verdict (0 clean / 1 repaired / 2 cleanup / 3 errors) — app.js maps
// that, not a "done" event, onto the result screen. Only --repair writes.
import { S, T } from './strings.js';
import { fmtBytes } from './fmt.js';
import * as guide from './guide.js';
import { h, btn, callout, toggleCard } from './components.js';
import { invoke } from './backend.js';
import { wizFrame, wizNav, runScreen, doneScreen } from './wizards.js';
import { opPlan, partLine, disk } from './ops.js';

const part = (d, n) => (d?.partitions ?? []).find((p) => p.number === n);
const isSysVol = (d, p) => d.system && (p.volume?.letters ?? []).includes('C:');
const allowSystem = (d) => d?.system === true;
const hasLetter = (p) => (p.volume?.letters ?? []).length > 0;

// ---------- GUI mirrors of the CLI's certain refusals (null = selectable) ----

export function checkWhy(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  // a surface scan reads the raw byte range and works on any partition;
  // the chkdsk modes pre-check their target on the options screen
  return null;
}

export function fsconvertWhy(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (p.kind !== 'basic' || !['FAT', 'FAT32', 'NTFS'].includes(p.volume?.fs)) return S.op.fsconvert.noFs;
  if (!hasLetter(p)) return S.op.fsconvert.noLetter;
  if (isSysVol(d, p)) return S.home.noSystemPart;
  if (p.bitlocker) return S.home.noBitlockerOp;
  return null;
}

export function reclusterWhy(d, p) {
  if (d.style !== 'gpt') return S.home.noMbr;
  if (p.kind === 'moving') return S.home.noMoving;
  if (!(p.kind === 'basic' && p.volume?.fs === 'NTFS')) return S.op.recluster.noNtfs;
  if (!hasLetter(p)) return S.op.recluster.noLetter;
  if (isSysVol(d, p)) return S.home.noSystemPart;
  if (p.bitlocker) return S.home.noBitlockerOp;
  return null;
}

// ---------- stage -> format -> restore step rows (plan, run, resume) ---------

// shared by fsconvert (fat32) and recluster; a format step carries `fs` for
// fsconvert and `cluster` for recluster, which tells them apart
function stepPartNum(s, d) {
  return s.partition
    ?? (d?.partitions ?? []).find((q) => q.id && s.part_id && q.id.toLowerCase() === s.part_id.toLowerCase())?.number;
}

export function fsStepLabel(s, d) {
  const name = `#${stepPartNum(s, d) ?? '?'}`;
  switch (s.kind) {
    case 'stage': return S.fsop.stStage(name);
    case 'format': return s.fs
      ? S.fsop.stFormatFs(name, s.fs, s.label ?? '')
      : S.fsop.stFormatCluster(name, fmtBytes(s.cluster ?? 0));
    case 'restore': return S.fsop.stRestore(name);
    default: return `${s.kind}`;
  }
}

const kv = (k, v) => h('div', { class: 'pos-now' }, h('b', {}, k), ' ', v);
const pathInput = (val, ph, test, onIn) => {
  const el = h('input', { class: 'pos-input', style: 'width:100%;max-width:520px', type: 'text', value: val ?? '', placeholder: ph, 'data-test': test });
  el.addEventListener('input', () => onIn(el.value));
  return el;
};
const modeCard = (on, title, desc, test, onPick, disabled, why) =>
  h('label', { class: `sm-dir${on ? ' on' : ''}${disabled ? ' dim' : ''}`, 'data-test': test },
    h('input', { type: 'radio', name: 'check-mode', checked: on, disabled, onchange: () => onPick() }),
    h('span', {}, h('b', {}, title), desc ? h('span', { class: 'sm-why' }, ` — ${disabled && why ? why : desc}`) : null));

const PROBLEMS_SHOWN = 20;

function problemsList(problems) {
  return problems?.length
    ? h('div', {},
        h('div', { class: 'plan-lbl' }, S.fsop.problems(problems.length)),
        h('ul', { class: 'sm-probs', 'data-test': 'fs-problems' },
          problems.slice(0, PROBLEMS_SHOWN).map((x) => h('li', {}, h('span', { class: 'mono' }, x.path), h('span', { class: 'sm-why' }, x.why))),
          problems.length > PROBLEMS_SHOWN ? h('li', {}, S.fsop.problemsMore(problems.length - PROBLEMS_SHOWN)) : null))
    : null;
}

// The stage folder must live on a different NTFS volume than the target.
// This mirrors the CLI's refusal; the plan stays the authority.
function stageWhy(ctx, st, self) {
  const s = (st.stage ?? '').trim();
  if (!s) return S.fsop.stageNeed;
  const m = /^([A-Za-z]):\\/.exec(s);
  if (!m && !s.startsWith('\\\\')) return S.fsop.stageAbs;
  if (m) {
    const letter = `${m[1].toUpperCase()}:`;
    for (const d of ctx.state.disks ?? []) {
      for (const q of d.partitions ?? []) {
        if (!(q.volume?.letters ?? []).includes(letter)) continue;
        if (d.number === self.disk && q.number === self.partition) return S.fsop.stageSelf;
        if (q.volume?.fs !== 'NTFS') return S.fsop.stageNtfs;
        return null;
      }
    }
    return S.fsop.stageUnknown;
  }
  return null;
}

// ============================ check (#83) ===================================

export function checkScreen(ctx) {
  const st = ctx.state.check;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return checkDone(ctx);
  if (sub === 'plan') return st.mode === 'repair' ? checkPlan(ctx, st) : checkOptions(ctx, st);
  return checkOptions(ctx, st);
}

function checkOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.check;
  const chkdskOk = p.volume?.fs === 'NTFS' && hasLetter(p);
  st.mode ??= 'scan';
  if (!chkdskOk && st.mode !== 'surface') st.mode = 'surface';
  guide.stick(
    guide.section(T('チェックとは', 'About checking'), T('ボリュームの健全さを調べます。「検査」「サーフェステスト」は読み取りだけで、ドライブには何も書き込みません。', 'Looks at how healthy the volume is. "Check" and "Surface test" only read; nothing is written to the drive.'), 'shield') +
    guide.section(T('モードの選び方', 'Choosing a mode'), guide.list([
      o.modeScanDesc,
      o.modeSurfaceDesc,
      o.modeRepairDesc,
    ]), 'check'));
  return wizFrame(ctx, o.steps, 0, {
    title: o.title, why: o.why,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'plan-lbl' }, o.modeLabel),
      h('div', { class: 'sm-dirs' },
        modeCard(st.mode === 'scan', o.modeScan, o.modeScanDesc, 'check-scan', () => { st.mode = 'scan'; st.plan = null; ctx.rerender(); }, !chkdskOk, o.noNtfs),
        modeCard(st.mode === 'surface', o.modeSurface, o.modeSurfaceDesc, 'check-surface', () => { st.mode = 'surface'; st.plan = null; ctx.rerender(); }),
        // repair needs a lock + dismount, so the running Windows' own volume
        // is out (read-only scan is fine); the CLI is authoritative either way
        modeCard(st.mode === 'repair', o.modeRepair, o.modeRepairDesc, 'check-repair', () => { st.mode = 'repair'; st.plan = null; ctx.rerender(); },
          !chkdskOk || isSysVol(d, p), !chkdskOk ? o.noNtfs : S.home.noSystemPart)),
      st.mode === 'repair' ? callout('warn', 'warn', o.repairWarn, o.repairWarnBody) : null),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      nextLabel: st.mode === 'repair' ? S.common.next : o.startScan,
      next: () => st.mode === 'repair' ? ctx.go('check/plan') : startCheck(ctx, st, d),
    }),
  });
}

// read-only modes skip the plan stage entirely: the run streams the plan
// event (its checks show on the run screen), then the chkdsk/surface result
function startCheck(ctx, st, d) {
  const cmd = `partmove check ${st.disk} ${st.partition}${st.mode === 'surface' ? ' --surface' : ''}`;
  ctx.beginRun('check', cmd);
  ctx.go('check/run');
  invoke('run_check', {
    disk: st.disk, partition: st.partition,
    opts: { surface: st.mode === 'surface', repair: false },
    allowSystem: allowSystem(d),
  }).catch((e) => ctx.runError(String(e)));
}

function checkPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return checkOptions(ctx, st);
  const o = S.op.check;
  const opts = () => ({ surface: false, repair: true });
  const args = () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) });
  return opPlan(ctx, 'check', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('check/options'),
    summary: (plan) => h('div', {},
      partLine(d, p),
      kv(o.targetLbl, h('span', { class: 'mono' }, plan.volume ?? `${p.volume?.letters?.[0] ?? '?'}`)),
      callout('warn', 'warn', o.repairWarn, o.repairWarnBody)),
    cmd: 'plan_check', args, runCmd: 'run_check', runArgs: args,
    runDesc: () => `partmove check ${st.disk} ${st.partition} --repair`,
  });
}

const VERDICT = {
  clean: { cls: 'ok', ic: 'check' },
  repaired: { cls: 'ok', ic: 'check' },
  cleanup: { cls: 'warn', ic: 'warn' },
  errors: { cls: 'danger', ic: 'error' },
};

// the run's verdict: a `check` or `surface` event stashed on the run by
// handleRunEvent; the exit code is the verdict, not a success flag
function checkDone(ctx) {
  const run = ctx.state.run;
  const res = run?.result;
  const st = ctx.state.check ?? {};
  const o = S.op.check;
  guide.stick(guide.section(T('結果の見方', 'Reading the result'), T('chkdsk の終了コードと要約、そのままを表示しています。エラーが残る場合は「修復」で直せることがあります。', 'Shows chkdsk\'s exit code and summary as they came. If errors remain, "Repair" can often fix them.'), 'info'));
  let body;
  if (!res) {
    body = callout('warn', 'warn', o.noResult, o.noResultWhy);
  } else if (res.event === 'surface') {
    const bad = res.bad ?? [];
    const start = run.plan?.start ?? part(disk(ctx, st.disk), st.partition)?.start ?? 0;
    body = h('div', {},
      callout(bad.length ? 'danger' : 'ok', bad.length ? 'error' : 'check',
        bad.length ? o.surfaceBad(bad.length) : o.surfaceClean,
        `${o.surfaceScanned}: ${fmtBytes(res.scanned ?? 0)}`),
      bad.length
        ? h('table', { class: 'ptable', 'data-test': 'surface-bad' },
            h('thead', {}, h('tr', {}, h('th', {}, o.badAt), h('th', { class: 'c-num' }, o.badLen))),
            h('tbody', {}, bad.map((b) => h('tr', {},
              h('td', { class: 'mono' }, `+${fmtBytes(b.offset - start)}`),
              h('td', { class: 'c-num' }, fmtBytes(b.length))))))
        : null,
      bad.length ? callout('warn', 'warn', o.badAdvise, o.badAdviseBody) : null);
  } else {
    const v = VERDICT[res.verdict] ?? { cls: 'warn', ic: 'warn' };
    body = h('div', {},
      callout(v.cls, v.ic, o[`vd_${res.verdict}`] ?? `${res.verdict} (code ${res.code})`, `${res.target ?? ''} — code ${res.code}`),
      (res.summary ?? []).length
        ? h('div', {},
            h('div', { class: 'plan-lbl' }, o.summaryLbl),
            h('div', { class: 'cmdline', 'data-test': 'check-summary' }, (res.summary ?? []).map((l) => h('div', {}, l))))
        : null,
      res.verdict === 'errors' && res.repair !== true
        ? callout('warn', 'warn', o.errorsLeft, o.errorsLeftBody)
        : null);
  }
  return wizFrame(ctx, o.steps, 3, {
    title: o.doneTitle, why: '',
    content: h('div', { 'data-test': 'check-done' }, body),
    foot: [
      btn(S.common.back, { ic: 'arrowL', onclick: () => ctx.go('check/options') }),
      res?.event === 'check' && res.verdict === 'errors' && res.repair !== true
        ? btn(o.repairBtn, { kind: 'primary', ic: 'shield', test: 'check-repair-go', onclick: () => { st.mode = 'repair'; st.plan = null; ctx.go('check/plan'); } })
        : null,
      btn(T('ディスク一覧へ戻る', 'Back to disk list'), { kind: 'primary', onclick: () => ctx.refresh().then(() => ctx.go('home')) }),
    ].filter(Boolean),
  });
}

// ============================ fsconvert (#82) ===============================

export function fsconvertScreen(ctx) {
  const st = ctx.state.fsconvert;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return fsconvPlan(ctx, st);
  return fsconvOptions(ctx, st);
}

function fsconvOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.fsconvert;
  // the direction is fixed by the current filesystem — there is nothing to pick
  st.to = p.volume?.fs === 'NTFS' ? 'fat32' : 'ntfs';
  st.stage ??= '';
  st.acceptLoss ??= false;
  const toFat32 = st.to === 'fat32';
  const why = toFat32 ? stageWhy(ctx, st, { disk: st.disk, partition: st.partition }) : null;
  guide.stick(
    guide.section(T('ファイルシステム変換とは', 'About filesystem conversion'),
      toFat32
        ? T('NTFS を FAT32 に変えます。全ファイルをいったん別の NTFS ボリュームへ退避し、FAT32 でフォーマットしてから戻します。', 'Turns NTFS into FAT32. Every file first moves to a staging folder on another NTFS volume, the volume is formatted FAT32, and the files move back.')
        : T('FAT/FAT32 を NTFS に変えます。Windows の convert がデータを保ったまま変換します (元には戻せません)。', 'Turns FAT/FAT32 into NTFS. Windows\' convert changes it in place with the data kept (there is no way back).'), 'swap') +
    (toFat32
      ? guide.section(T('FAT32 に持っていけないもの', 'What FAT32 cannot hold'), guide.list([
          T('4 GiB を超えるファイルは変換できません (計画で赤いチェックになります)。', 'Files over 4 GiB cannot be converted (the plan shows them as a red check).'),
          T('ADS・ACL・ハードリンク・EFS などは失われます。「損失を受け入れる」を付けると、何が失われるか計画に一覧されます。', 'ADS, ACLs, hard links, EFS and more are lost. With "Accept the losses" the plan lists exactly what is dropped.'),
        ]), 'warn')
      : guide.note(T('変換は途中でキャンセルできません。終わるまで PC を止めないでください。', 'The conversion cannot be cancelled midway. Keep the PC on until it finishes.'))));
  const nextBtn = btn(S.common.next, {
    kind: 'primary', ic: 'arrowR', test: 'wiz-next', onclick: () => ctx.go('fsconvert/plan'),
    disabled: !!why, title: why ?? '',
  });
  const upd = () => { const w = toFat32 ? stageWhy(ctx, st, { disk: st.disk, partition: st.partition }) : null; nextBtn.disabled = !!w; nextBtn.title = w ?? ''; };
  return wizFrame(ctx, o.steps, 0, {
    title: toFat32 ? o.titleF : o.titleN, why: toFat32 ? o.whyF : o.whyN,
    content: h('div', {},
      partLine(d, p, ` — ${p.volume?.fs ?? '?'} → ${toFat32 ? 'FAT32' : 'NTFS'}`),
      toFat32 ? h('div', {},
        h('div', { class: 'plan-lbl' }, o.stageLabel),
        pathInput(st.stage, o.stagePh, 'fc-stage', (v) => { st.stage = v; st.plan = null; st.planErr = null; upd(); }),
        h('div', { class: 'dim-note' }, o.stageHint),
        h('div', { class: 'plan-lbl' }, o.optLabel),
        h('div', { class: 'tgl-list' },
          toggleCard({ title: o.acceptLoss, desc: o.acceptLossDesc, badge: S.badge.notRecommended, badgeCls: 'warn', checked: !!st.acceptLoss, flag: 'accept-loss', onchange: (v) => { st.acceptLoss = v; st.plan = null; } })))
      : callout('warn', 'warn', o.oneway, o.onewayBody)),
    foot: [btn(S.common.back, { ic: 'arrowL', test: 'wiz-back', onclick: () => ctx.go('home') }), nextBtn],
  });
}

function fsconvPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return fsconvOptions(ctx, st);
  const o = S.op.fsconvert;
  const toFat32 = st.to === 'fat32';
  const opts = () => ({ to: st.to, stage: toFat32 ? st.stage.trim() : null, acceptLoss: !!st.acceptLoss });
  const args = () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: allowSystem(d) });
  return opPlan(ctx, 'fsconvert', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('fsconvert/options'),
    summary: (plan) => toFat32
      ? h('div', {},
          partLine(d, p, ` — NTFS → FAT32`),
          kv(o.stageLbl, h('span', { class: 'mono' }, plan.stage ?? st.stage)),
          plan.files != null ? kv(o.filesLbl, `${plan.files} (${fmtBytes(plan.bytes ?? 0)})`) : null,
          plan.accept_loss ? callout('warn', 'warn', o.lossAccepted) : null,
          (plan.losses ?? []).length
            ? h('div', {},
                h('div', { class: 'plan-lbl' }, o.lossTitle(plan.losses.length)),
                h('ul', { class: 'sm-probs', 'data-test': 'fc-losses' },
                  plan.losses.slice(0, PROBLEMS_SHOWN).map((x) => h('li', {}, h('span', { class: 'mono' }, x.path), h('span', { class: 'sm-why' }, S.fsop[`loss_${x.kind}`] ?? x.kind)))))
            : null,
          problemsList(plan.problems),
          (plan.steps ?? []).length ? h('ol', { class: 'plan-list', 'data-test': 'fc-steps' }, plan.steps.map((s) => h('li', {}, fsStepLabel(s, d)))) : null)
      : h('div', {},
          partLine(d, p, ` — ${plan.fs ?? p.volume?.fs ?? '?'} → NTFS`),
          kv(o.volLbl, h('span', { class: 'mono' }, plan.volume ?? '?')),
          plan.used_bytes != null ? kv(o.usedLbl, fmtBytes(plan.used_bytes)) : null,
          plan.need_bytes != null ? kv(o.needLbl, fmtBytes(plan.need_bytes)) : null,
          plan.free_bytes != null ? kv(o.freeLbl, fmtBytes(plan.free_bytes)) : null,
          callout('warn', 'warn', o.oneway)),
    cmd: 'plan_fsconvert', args, runCmd: 'run_fsconvert', runArgs: args,
    runDesc: () => `partmove fsconvert ${st.disk} ${st.partition} --to ${st.to}`,
  });
}

// ============================ recluster (#84) ===============================

export function reclusterScreen(ctx) {
  const st = ctx.state.recluster;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return reclusterPlan(ctx, st);
  return reclusterOptions(ctx, st);
}

const CLUSTERS = [4096, 8192, 16384, 32768, 65536];

function reclusterOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('span');
  const o = S.op.recluster;
  st.cluster ??= 4096;
  st.stage ??= '';
  const why = stageWhy(ctx, st, { disk: st.disk, partition: st.partition });
  guide.stick(
    guide.section(T('クラスタサイズ変更とは', 'About changing the cluster size'), T('NTFS のアロケーションユニットを変えます。全ファイルをいったん別の NTFS ボリュームへ退避し、新しいクラスタサイズでフォーマットしてから戻します (大容量の無駄遣いや小さすぎるクラスタを直すために使います)。', 'Changes the NTFS allocation unit. Every file first moves to a staging folder on another NTFS volume, the volume is reformatted at the new cluster size, and the files move back (to fix wasted slack or too-small clusters).'), 'resize') +
    guide.note(T('現在のクラスタサイズは計画の確認で表示されます。同じサイズを選んでも変化はありません。', 'The current cluster size shows on the plan. Picking the same size changes nothing.')));
  const clusterSel = h('select', { class: 'pos-input', 'data-test': 'rc-cluster' },
    CLUSTERS.map((c) => h('option', { value: c, selected: st.cluster === c }, `${c / 1024} KiB`)));
  clusterSel.addEventListener('change', () => { st.cluster = Number(clusterSel.value); st.plan = null; });
  const nextBtn = btn(S.common.next, {
    kind: 'primary', ic: 'arrowR', test: 'wiz-next', onclick: () => ctx.go('recluster/plan'),
    disabled: !!why, title: why ?? '',
  });
  const upd = () => { const w = stageWhy(ctx, st, { disk: st.disk, partition: st.partition }); nextBtn.disabled = !!w; nextBtn.title = w ?? ''; };
  return wizFrame(ctx, o.steps, 0, {
    title: o.optTitle, why: o.optWhy,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'plan-lbl' }, o.clusterLabel), clusterSel,
      h('div', { class: 'plan-lbl' }, o.stageLabel),
      pathInput(st.stage, o.stagePh, 'rc-stage', (v) => { st.stage = v; st.plan = null; st.planErr = null; upd(); }),
      h('div', { class: 'dim-note' }, o.stageHint)),
    foot: [btn(S.common.back, { ic: 'arrowL', test: 'wiz-back', onclick: () => ctx.go('home') }), nextBtn],
  });
}

function reclusterPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return reclusterOptions(ctx, st);
  const o = S.op.recluster;
  const args = () => ({ disk: st.disk, partition: st.partition, cluster: st.cluster, stage: st.stage.trim(), allowSystem: allowSystem(d) });
  return opPlan(ctx, 'recluster', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('recluster/options'),
    summary: (plan) => h('div', {},
      partLine(d, p),
      kv(o.clusterLbl, plan.cluster_from != null
        ? `${fmtBytes(plan.cluster_from)} → ${fmtBytes(plan.cluster_to ?? st.cluster)}`
        : `→ ${fmtBytes(plan.cluster_to ?? st.cluster)}`),
      kv(o.stageLbl, h('span', { class: 'mono' }, plan.stage ?? st.stage)),
      plan.files != null ? kv(o.filesLbl, `${plan.files} (${fmtBytes(plan.bytes ?? 0)})`) : null,
      problemsList(plan.problems),
      (plan.steps ?? []).length ? h('ol', { class: 'plan-list', 'data-test': 'rc-steps' }, plan.steps.map((s) => h('li', {}, fsStepLabel(s, d)))) : null),
    cmd: 'plan_recluster', args, runCmd: 'run_recluster', runArgs: args,
    runDesc: () => `partmove recluster ${st.disk} ${st.partition} --cluster ${st.cluster} --stage "${st.stage.trim()}"`,
  });
}

// referenced from app.js's run-event switch so a resumed fsconvert/recluster
// shows its own step list (same journal shape as split/merge)
export function isFsOp(op) {
  return op === 'fsconvert' || op === 'recluster';
}
