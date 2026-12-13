// App shell: title bar, left nav, guide panel, hash router, run-event reducer.
import { S, T, EN } from './strings.js';
import { icon, iconHtml, logo } from './icons.js';
import { h, chip, btn, callout, segmentsOf } from './components.js';
import * as guide from './guide.js';
import * as upd from './update.js';
import { acceptsRunEvent, acceptsRunExit, activeRunRoute, runInFlight } from './run-id.mjs';
import { invoke, listen, isMock } from './backend.js';
import { homeScreen, resumeScreen, logsScreen } from './screens.js';
import { cloneScreen, moveScreen, runScreen, doneScreen, placementIntervals, movable, moveSelectable } from './wizards.js';
import { allocScreen, stepLabel } from './alloc.js';
import { createScreen, deleteScreen, formatScreen, resizeScreen, copyScreen, convertScreen, wipeScreen, recoverScreen } from './ops.js';
import { mediaScreen } from './media.js';
import { splitScreen, mergeScreen, smStepLabel, isSmOp, splitWhy, mergeWhyA, mergeNext } from './splitmerge.js';
import { checkScreen, fsconvertScreen, reclusterScreen, fsStepLabel, isFsOp, checkWhy, fsconvertWhy, reclusterWhy } from './fsops.js';
import { backupScreen, restoreScreen, backupWhy } from './backup.js';
import { schedulesScreen, scheduleScreen, schedRunScreen, schedRemoveScreen } from './sched.js';
import { DISKS as _mockDisks, frozenEvents, frozenDone, setJournal, setPreos } from './mock.js';

// index.html's splash is static Japanese, and the CSP (default-src 'self') rules out
// an inline script there, so it is swapped here, once the modules are loaded.
if (EN) { const sp = document.querySelector('.boot-splash'); if (sp) sp.textContent = 'Starting disk-manage…'; }

const state = {
  info: null,
  disks: null, disksError: null, disksAt: null, systemDisk: -1,
  journal: null, sel: null, align: {},
  // the PreOS reservation `preos --status` reports; preosSeen marks the
  // done/failed result the banner already showed once
  preos: null, preosErr: null, preosSeen: null,
  clone: { source: null, target: null, opts: {}, plan: null },
  move: { disk: null, part: null, to: null, plan: null, preos: false },
  alloc: { disk: null, target: null, donor: null, size: null, plan: null, probe: null },
  // the per-partition/disk flows opened from the action bar (#11-#18)
  create: null, delete: null, format: null, resize: null,
  copy: null, convert: null, wipe: null, recover: null,
  split: null, merge: null,
  check: null, fsconvert: null, recluster: null,
  media: null,
  // scheduled backups (#85): the read-only list document + the add/run/remove
  // flows (add wizard opens from the partition action bar)
  schedule: null, schedrun: null, schedrm: null,
  schedDoc: null, schedErr: null,
  run: null,
};

const ctx = {
  state,
  route: 'home',
  mods: new Set(),
  go: (r) => {
    // Do not replace the active run screen with another wizard while its child
    // is still alive.  In particular this keeps a rejected second start from
    // navigating to that second operation's run page.
    if (runInFlight(state.run) && r !== activeRunRoute(state.run)) return;
    location.hash = '#' + r;
  },
  rerender: () => render(),
  refresh,
  startRun, cancelRun,
  mockDone: null,
};

// ---------- theme ----------

let themePref = localStorage.getItem('dm-theme') ?? 'auto';
function effectiveTheme() {
  if (ctx.mods.has('dark')) return 'dark';
  if (ctx.mods.has('light')) return 'light';
  if (themePref !== 'auto') return themePref;
  return matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}
function applyTheme() {
  const t = effectiveTheme();
  document.documentElement.dataset.theme = ctx.mods.has('dark') || ctx.mods.has('light') || themePref !== 'auto' ? t : '';
  if (themePref === 'auto' && !ctx.mods.has('dark') && !ctx.mods.has('light')) document.documentElement.dataset.theme = '';
}
function toggleTheme() {
  const cur = effectiveTheme();
  themePref = cur === 'dark' ? 'light' : 'dark';
  localStorage.setItem('dm-theme', themePref);
  applyTheme();
  paintThemeBtn();
}
function paintThemeBtn() {
  const b = document.getElementById('btn-theme');
  if (b) b.innerHTML = iconHtml(effectiveTheme() === 'dark' ? 'sun' : 'moon', 17);
}
matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => { applyTheme(); paintThemeBtn(); });

// ---------- router ----------

function parseHash() {
  const raw = (location.hash || '#home').slice(1);
  const [p, m] = raw.split(':');
  const mods = new Set((m ?? '').split(/[,\s]+/).filter(Boolean));
  let path = p || 'home';
  if (path === 'dark') { mods.add('dark'); path = 'home'; }
  if (path === 'light') { mods.add('light'); path = 'home'; }
  return { path, mods };
}

const MiB = 1 << 20;
const KNOWN = new Set(['home', 'clone', 'move', 'alloc', 'resume', 'logs', 'media', 'schedules',
  'create', 'delete', 'format', 'resize', 'copy', 'convert', 'wipe', 'recover', 'split', 'merge',
  'check', 'fsconvert', 'recluster',
  'schedule', 'schedrun', 'schedrm']);

function render() {
  const { path, mods } = parseHash();
  ctx.route = path;
  ctx.mods = mods;
  applyTheme();
  window.__MOCK_FROZEN__ = mods.has('frozen');
  // #schedule/plan:refused — preview the uninstalled-exe add refusal
  window.__MOCK_ADD_REFUSED__ = mods.has('refused');
  const [root, sub] = path.split('/');
  const screen = document.getElementById('screen');
  screen.replaceChildren();
  let el;
  if (root === 'clone') {
    if (sub === 'run') el = runScreen(ensureRun('clone'));
    else if (sub === 'done') el = doneScreen(ensureDone('clone'));
    else el = cloneScreen(ctx);
  } else if (root === 'move') {
    if (sub === 'run') el = runScreen(ensureRun('move'));
    else if (sub === 'done') el = doneScreen(ensureDone('move'));
    else el = moveScreen(ctx);
  } else if (root === 'alloc') {
    if (sub === 'run') el = runScreen(ensureRun('alloc'));
    else if (sub === 'done') el = doneScreen(ensureDone('alloc'));
    else el = allocScreen(ctx);
  } else if (root === 'resume') {
    if (sub === 'run') el = runScreen(ensureRun('resume'));
    else if (sub === 'done') el = doneScreen(ensureDone('resume'));
    else el = resumeScreen(ctx);
  } else if (root === 'schedules') {
    el = schedulesScreen(ctx);
  } else if (['create', 'delete', 'format', 'resize', 'copy', 'convert', 'wipe', 'split', 'merge', 'backup', 'restore', 'schedule', 'schedrun', 'schedrm', 'fsconvert', 'recluster'].includes(root)) {
    ensureOpState(root);
    // preview of the whole-disk wipe (and its stronger confirm)
    if (root === 'wipe' && mods.has('whole') && state.wipe.partition != null) { state.wipe.partition = null; state.wipe.plan = null; }
    if (sub === 'run') el = runScreen(ensureRun(root));
    else if (sub === 'done') el = doneScreen(ensureDone(root));
    else el = OP_SCREENS[root](ctx);
  } else if (root === 'check') {
    // check renders its own result screen for 'done' (the exit code is the
    // chkdsk verdict, not a success flag); 'run' still uses the shared screen
    ensureOpState('check');
    if (sub === 'run') el = runScreen(ensureRun('check'));
    else if (sub === 'done') { ensureRun('check'); el = checkScreen(ctx); }
    else el = checkScreen(ctx);
  } else if (root === 'recover') {
    ensureOpState('recover');
    if (sub === 'run') el = runScreen(ensureRun('recover'));
    else if (sub === 'done') el = doneScreen(ensureDone('recover'));
    else if (sub === 'scan' && mods.has('frozen') && isMock) { ensureRun('recscan'); el = recoverScreen(ctx); }
    else el = recoverScreen(ctx);
  } else if (root === 'media') {
    if (sub === 'run') el = runScreen(ensureRun('media'));
    else if (sub === 'done') el = doneScreen(ensureDone('media'));
    else el = mediaScreen(ctx);
  } else if (root === 'logs') {
    el = logsScreen(ctx);
  } else {
    el = homeScreen(ctx);
  }
  screen.append(el);
  document.getElementById('main').scrollTop = 0;
  setActiveNav(root);
  if (mods.has('confirm') && root === 'wipe') {
    const d = state.disks?.find((x) => x.number === state.wipe.disk);
    if (d && state.wipe.partition == null) import('./components.js').then((c) => c.confirmDiskDialog({ disk: d, onOk: () => {} }));
  } else if (mods.has('confirm')) {
    const t = state.clone.target != null ? state.disks?.find((d) => d.number === state.clone.target) : null;
    const d = root === 'move' ? state.disks?.find((x) => x.number === state.move.disk) : t;
    if (d) {
      import('./wizards.js').then((w) => w.askConfirm(ctx, d, root === 'clone' ? S.confirm.cloneWarn : S.confirm.moveWarn, () => {}));
    }
  }
}

const OP_SCREENS = {
  create: createScreen, delete: deleteScreen, format: formatScreen, resize: resizeScreen,
  copy: copyScreen, convert: convertScreen, wipe: wipeScreen, recover: recoverScreen,
  split: splitScreen, merge: mergeScreen, backup: backupScreen, restore: restoreScreen,
  check: checkScreen, fsconvert: fsconvertScreen, recluster: reclusterScreen,
  schedule: scheduleScreen, schedrun: schedRunScreen, schedrm: schedRemoveScreen,
};

// direct navigation (screenshots, reload): fabricate a sane default selection
function ensureOpState(root) {
  const disks = state.disks ?? [];
  const sys = disks.find((d) => d.system);
  const dataDisk = disks.find((d) => !d.system && d.style === 'gpt' && !d.error) ?? disks[0];
  const firstPart = (d) => (d?.partitions ?? []).find((p) => p.kind === 'basic' && p.volume);
  const freeSeg = (d) => segmentsOf(d ?? {}).find((s) => s.kind === 'free');
  const st = state[root];
  if (st != null && (st.disk != null || st.name != null)) return;
  if (root === 'create') {
    const d = disks.find((x) => x.style === 'gpt' && freeSeg(x)) ?? dataDisk;
    const seg = freeSeg(d) ?? { start: 0, length: 1 << 30 };
    state.create = { disk: d?.number, seg: { start: seg.start, length: seg.length }, size: null, ptype: 'data', fs: 'ntfs', label: '', letter: 'auto', plan: null };
  } else if (root === 'delete' || root === 'format' || root === 'wipe') {
    // a non-system disk that actually has a volume to act on
    const pd = disks.find((d) => !d.system && !d.error && firstPart(d)) ?? dataDisk;
    const p = firstPart(pd);
    if (root === 'delete') state.delete = { disk: pd?.number, partition: p?.number ?? 1, plan: null };
    else if (root === 'format') state.format = { disk: pd?.number, partition: p?.number ?? 1, fs: null, label: '', full: false, plan: null };
    else state.wipe = { disk: pd?.number, partition: p?.number ?? 1, verify: true, trim: false, plan: null };
  } else if (root === 'resize') {
    const p = firstPart(sys) ?? firstPart(dataDisk);
    state.resize = { disk: p ? (sys?.partitions.includes(p) ? sys.number : dataDisk?.number) : dataDisk?.number, partition: p?.number ?? 5, size: null, bounds: null, boundsKey: null, plan: null };
  } else if (root === 'copy') {
    const p = firstPart(sys) ?? firstPart(dataDisk);
    state.copy = { disk: sys?.partitions.includes(p) ? sys.number : dataDisk?.number, partition: p?.number ?? 5, srcLen: p?.length, dst: dataDisk?.number, size: null, grow: false, letter: 'none', plan: null };
  } else if (root === 'convert') {
    const d = disks.find((x) => !x.system && x.style === 'mbr' && !x.error) ?? dataDisk;
    state.convert = { disk: d?.number, to: d?.style === 'gpt' ? 'mbr' : 'gpt', plan: null };
  } else if (root === 'recover') {
    state.recover = { disk: dataDisk?.number, deep: false, candidates: null, scanned: false, pick: null, plan: null };
  } else if (root === 'check') {
    const pd = disks.find((d) => !d.error && (d.partitions ?? []).some((p) => !checkWhy(d, p))) ?? dataDisk;
    const p = (pd?.partitions ?? []).find((q) => !checkWhy(pd, q));
    state.check = { disk: pd?.number, partition: p?.number ?? 1, mode: 'scan', plan: null };
  } else if (root === 'fsconvert') {
    const pd = disks.find((d) => !d.error && (d.partitions ?? []).some((p) => !fsconvertWhy(d, p))) ?? dataDisk;
    const p = (pd?.partitions ?? []).find((q) => !fsconvertWhy(pd, q));
    state.fsconvert = { disk: pd?.number, partition: p?.number ?? null, to: null, stage: '', acceptLoss: false, plan: null };
  } else if (root === 'recluster') {
    const pd = disks.find((d) => !d.error && (d.partitions ?? []).some((p) => !reclusterWhy(d, p))) ?? dataDisk;
    const p = (pd?.partitions ?? []).find((q) => !reclusterWhy(pd, q));
    state.recluster = { disk: pd?.number, partition: p?.number ?? null, cluster: 4096, stage: '', plan: null };
  } else if (root === 'split' || root === 'merge') {
    // the first eligible partition, data disks before the system disk
    const why = root === 'split' ? splitWhy : mergeWhyA;
    const order = [...disks].sort((x, y) => (x.system ? 1 : 0) - (y.system ? 1 : 0));
    let d = null, p = null;
    for (const x of order) {
      p = x.error ? null : (x.partitions ?? []).find((q) => !why(x, q));
      if (p) { d = x; break; }
    }
    state[root] = root === 'split'
      ? { disk: d?.number ?? null, partition: p?.number ?? null, dirs: [], label: '', letter: 'auto', plan: null }
      : { disk: d?.number ?? null, a: p?.number ?? null, b: (d && p ? mergeNext(d, p)?.number : null) ?? null, plan: null };
  } else if (root === 'backup') {
    const d = disks.find((x) => !x.system && !x.error && (x.partitions ?? []).some((p) => p.kind === 'basic' && p.volume?.fs === 'NTFS')) ?? dataDisk;
    const p = (d?.partitions ?? []).find((x) => x.kind === 'basic' && x.volume?.fs === 'NTFS');
    state.backup = { disk: d?.number ?? null, partition: p?.number ?? null, to: '', incremental: false, base: '', compress: false, plan: null };
  } else if (root === 'restore') {
    const d = disks.find((x) => !x.system && !x.error) ?? dataDisk;
    state.restore = { image: '', base: '', verify: true, info: null, mode: 'new', disk: d?.number ?? null, partition: null, size: null, keepGuids: false, plan: null };
  } else if (root === 'schedule') {
    // the first backup-eligible partition (data disks before the system disk)
    const order = [...disks].sort((x, y) => (x.system ? 1 : 0) - (y.system ? 1 : 0));
    let d = null, p = null;
    for (const x of order) {
      p = x.error ? null : (x.partitions ?? []).find((q) => !backupWhy(x, q));
      if (p) { d = x; break; }
    }
    state.schedule = { disk: d?.number ?? null, partition: p?.number ?? null, dir: null, every: 'daily', days: [], at: '03:00', full_every: 7, keep_chains: 2, compress: false, name: '', plan: null };
  } else if (root === 'schedrun' || root === 'schedrm') {
    const name = (state.schedDoc?.schedules ?? []).find((s) => s.valid !== false)?.name
      ?? (state.schedDoc?.schedules ?? [])[0]?.name ?? 'data';
    state[root] = { name, plan: null, planErr: null };
  }
}

// entering run/done directly (preview, or reload): fabricate a deterministic run in mock
function ensureRun(kind) {
  if (!state.run || state.run.kind !== kind) {
    beginRun(kind, '');
    if (isMock) {
      for (const ev of frozenEvents(kind)) handleRunEvent({ ...ev, run_id: state.run.id });
    }
  }
  return ctx;
}
function ensureDone(kind) {
  if (!state.run?.done || state.run.kind !== kind) {
    beginRun(kind, '');
    if (isMock) {
      ctx.mockDone = () => null;
      for (const ev of frozenDone(kind)) {
        if (ev.__exit) { state.run.exit = ev.code; } else handleRunEvent({ ...ev, run_id: state.run.id });
      }
    }
  }
  return ctx;
}

function setActiveNav(root) {
  document.querySelectorAll('#nav .ni').forEach((el) => {
    el.classList.toggle('on', el.dataset.route?.split('/')[0] === root);
  });
}

// ---------- run state ----------

let nextRunId = 1;

function beginRun(kind, cmd) {
  if (runInFlight(state.run)) return null;
  const id = nextRunId++;
  state.run = {
    id, kind, cmd, plan: null, parts: [], vss: null,
    overall: { done: 0, total: 0 }, rate: 0, start: Date.now(),
    stepText: T('起動しています…', 'Starting…'), done: null, error: null, exit: null, stderr: null, cancelled: false,
  };
  return id;
}

function startRun(kind, cmd, route, invokeRun) {
  const id = beginRun(kind, cmd);
  if (id == null) return false;
  ctx.go(route);
  // Events carry this id and are ignored if they arrive after a different run
  // has taken the screen.
  Promise.resolve().then(() => invokeRun(id)).catch((e) => {
    if (state.run?.id !== id || state.run.exit != null) return;
    state.run.error = String(e);
    state.run.exit = -1;
    rerenderIfRun();
  });
  return true;
}

function cancelRun() {
  if (state.run) { state.run.cancelled = true; }
  invoke('cancel_run').catch(() => {});
}

function partLabel(src, p) {
  const d = state.disks?.find((x) => x.number === src.number);
  const orig = d?.partitions.find((q) => q.number === p.index);
  const letter = orig?.volume?.letters?.[0];
  return `#${p.index} ${letter ? letter + ' ' : ''}${p.type_name}`;
}

function handleRunEvent(ev) {
  const r = state.run;
  if (!acceptsRunEvent(r, ev)) return;
  switch (ev.event) {
    case 'plan':
      r.plan = ev;
      r.stepText = T('計画を確認しています', 'Checking the plan');
      if (ev.steps && (isSmOp(ev.op) || isFsOp(ev.op))) {
        // split / merge / fsconvert / recluster (and their resumes): one row
        // per journal step, byte counters filled in as each move runs
        const dd = state.disks?.find((x) => x.number === (ev.disk ?? state.journal?.disk));
        const label = (s) => (isSmOp(ev.op) ? smStepLabel(s, dd) : fsStepLabel(s, dd));
        r.parts = ev.steps.map((s) => ({
          index: s.n, step: true, label: label(s), total: 0, done: 0,
          state: ev.done_steps && s.n <= ev.done_steps ? 'done' : 'pending',
        }));
        r.overall.total = ev.bytes ?? 0;
      } else if (ev.steps) {
        // allocate / alloc-resume plan: one row per composite step
        const dnum = ev.disk ?? state.journal?.disk;
        const dd = state.disks?.find((x) => x.number === dnum);
        r.parts = ev.steps.map((s) => ({
          index: s.n, step: true,
          label: stepLabel(s, dd),
          total: s.kind === 'move' ? s.length : 0, done: 0,
          state: ev.done_steps && s.n <= ev.done_steps ? 'done' : 'pending',
        }));
        r.overall.total = ev.steps.filter((s) => s.kind === 'move').reduce((a, s) => a + s.length, 0);
      } else if (r.kind === 'clone' && ev.partitions) {
        r.parts = ev.partitions.map((p) => ({
          index: p.index, label: partLabel(ev.source ?? {}, p),
          total: p.copy_bytes ?? p.length, done: 0, state: 'pending',
        }));
        r.overall.total = r.parts.reduce((a, p) => a + p.total, 0);
      } else {
        // resume plans may omit `partition`; recover it from the disk list / journal
        const dnum = ev.disk ?? state.journal?.disk;
        const dd = state.disks?.find((x) => x.number === dnum);
        const pnum = ev.partition ?? (dd?.partitions ?? []).find((q) => q.id === ev.part_id)?.number;
        const orig = (dd?.partitions ?? []).find((q) => q.number === pnum);
        const letter = orig?.volume?.letters?.[0];
        r.parts = [{
          index: pnum, total: ev.length, done: ev.done ?? 0, state: 'active',
          label: `#${pnum ?? '?'} ${letter ? letter + ' ' : ''}${orig?.type_name ?? ev.type_name ?? ev.kind ?? ''}`,
        }];
        r.overall.total = ev.length;
        r.overall.done = ev.done ?? 0;
      }
      break;
    case 'vss':
      r.vss = ev;
      r.stepText = T(`VSS スナップショットを作成中 (ボリューム ${ev.volumes}、ライター ${ev.writers})`, `Creating the VSS snapshot (${ev.volumes} volumes, ${ev.writers} writers)`);
      break;
    case 'step': {
      // allocate / split / merge number their steps (rows made from the plan);
      // the small ops name a stage instead
      const indexed = ev.n != null && r.parts.some((p) => p.step && p.index === ev.n);
      if (!indexed) {
        // create/delete/convert/wipe/recover: a named stage, no byte counter
        const pt = { index: `s-${ev.name}`, step: true, label: ev.name, total: 0, done: 0, state: ev.state === 'done' ? 'done' : 'active' };
        const prev = r.parts.findIndex((p) => p.index === pt.index);
        if (prev >= 0) r.parts[prev] = pt; else r.parts.push(pt);
      } else {
        const pt = r.parts.find((p) => p.index === ev.n);
        if (pt) pt.state = ev.state === 'done' ? 'done' : 'active';
        // split/merge only announce a step's start: the ones before it are finished
        for (const p of r.parts) if (p.step && p.index < ev.n && p.state !== 'done') { p.state = 'done'; p.done = p.total; }
      }
      const dnum = r.plan?.disk ?? state.journal?.disk;
      const dd = state.disks?.find((x) => x.number === dnum);
      const s = (r.plan?.steps ?? []).find((x) => x.n === ev.n);
      const sl = s && (isSmOp(r.plan?.op) ? smStepLabel(s, dd) : isFsOp(r.plan?.op) ? fsStepLabel(s, dd) : stepLabel(s, dd));
      r.stepText = ev.name ? ev.name : s ? `${ev.n}/${ev.of}: ${sl}` : ev.kind ? `${ev.n}/${ev.of}: ${ev.kind}` : T(`ステップ ${ev.n}/${ev.of}`, `Step ${ev.n}/${ev.of}`);
      break;
    }
    case 'candidates':
      if (r.kind === 'recscan' && state.recover) {
        state.recover.candidates = ev.candidates ?? [];
        state.recover.scanned = true;
      }
      r.stepText = T('候補を一覧しました', 'Candidates listed');
      break;
    case 'warning':
      r.stepText = ev.message ?? r.stepText;
      break;
    case 'queue':
      // move --preos: the reservation being written — the queued event and a
      // clean exit follow, then the run ends on the queued result screen
      r.queue = ev;
      r.stepText = S.preos.queueSteps(ev.steps_total ?? ev.steps?.length ?? 0);
      break;
    case 'queued':
      r.queued = ev;
      r.stepText = T('起動時実行を予約しました', 'Boot-time run scheduled');
      break;
    case 'progress':
      if (ev.files_total != null && ev.step != null) {
        // split / merge file move: bytes of this move step; the overall bar sums
        // the move steps (the plan's `bytes`, unknown on a resume until each step runs)
        const pt = r.parts.find((p) => p.index === ev.step);
        if (pt) { pt.done = ev.done; pt.total = ev.total ?? pt.total; pt.state = 'active'; }
        const sum = (k) => r.parts.reduce((a, p) => a + (p[k] ?? 0), 0);
        r.overall.done = sum('done');
        r.overall.total = Math.max(r.plan?.bytes ?? 0, sum('total'));
        r.rate = ev.rate ?? r.rate;
        r.stepText = `${pt?.label ?? `#${ev.step}`} — ${S.sm.filesNow(ev.files, ev.files_total)}`;
      } else if (ev.step == null && ev.overall_done == null && r.parts.some((p) => p.step)) {
        // format writes its filesystem without a journal step: its progress has
        // no `step`, but the run still has the create/delete/… step rows. Update
        // the active step's bar only; these bytes are not the operation's overall
        // byte total, so the overall bar must not jump backwards.
        const pt = r.parts.find((p) => p.step && p.state === 'active');
        if (pt) { pt.done = ev.done; pt.total = ev.total ?? pt.total; }
        r.rate = ev.rate ?? r.rate;
        r.stepText = ev.phase && ev.phase !== 'copy'
          ? { wipe: S.run.phaseWipe, verify: S.run.phaseVerify, scan: S.run.phaseScan, format: S.run.phaseFormat,
              surface: S.run.phaseSurface, convert: S.run.phaseConv, stage: S.run.phaseStage, restore: S.run.phaseRestore,
              write: T('書き込んでいます', 'Writing') }[ev.phase] ?? T('処理しています', 'Processing')
          : T('データをコピーしています', 'Copying data');
      } else if (r.kind === 'alloc' || (ev.step != null && r.parts.some((p) => p.step))) {
        const pt = r.parts.find((p) => p.index === ev.step);
        if (pt) { pt.done = ev.done; pt.total = ev.total ?? pt.total; pt.state = 'active'; }
        r.overall.done = ev.overall_done ?? r.overall.done;
        r.overall.total = ev.overall_total ?? r.overall.total;
        r.rate = ev.rate ?? r.rate;
        r.stepText = `${pt?.label ?? `#${ev.step}`} — ${T('データをコピーしています', 'copying data')}`;
      } else if (r.kind === 'clone') {
        const pt = r.parts.find((p) => p.index === ev.partition);
        if (pt) { pt.done = ev.done; pt.state = 'active'; }
        r.overall.done = ev.overall_done ?? r.overall.done;
        r.overall.total = ev.overall_total ?? r.overall.total;
        r.rate = ev.rate ?? r.rate;
        r.stepText = T(`パーティション #${ev.partition} をコピーしています`, `Copying partition #${ev.partition}`);
      } else {
        const pt = r.parts[0];
        if (pt) { pt.done = ev.done; pt.total = ev.total ?? pt.total; pt.state = 'active'; }
        r.overall.done = ev.done ?? r.overall.done;
        r.overall.total = ev.total ?? r.overall.total;
        r.rate = ev.rate ?? r.rate;
        // wipe/verify/scan/format/write share the progress event via `phase`
        r.stepText = ev.phase && ev.phase !== 'copy'
          ? { wipe: S.run.phaseWipe, verify: S.run.phaseVerify, scan: S.run.phaseScan, format: S.run.phaseFormat,
              surface: S.run.phaseSurface, convert: S.run.phaseConv, stage: S.run.phaseStage, restore: S.run.phaseRestore,
              write: T('書き込んでいます', 'Writing') }[ev.phase] ?? T('処理しています', 'Processing')
          : T('データをコピーしています', 'Copying data');
      }
      break;
    case 'partition_done': {
      const pt = r.parts.find((p) => p.index === ev.partition);
      if (pt) { pt.done = pt.total; pt.state = 'done'; pt.verified = ev.verified; }
      break;
    }
    case 'check':
    case 'surface':
      // the verdict of `partmove check` — the result screen reads it; the exit
      // code carries the same verdict so handleRunExit must not mark it failed
      r.result = ev;
      r.stepText = T('結果を集計しています', 'Collecting the result');
      r.overall.done = r.overall.total;
      for (const pt of r.parts) { pt.done = pt.total; pt.state = 'done'; }
      break;
    case 'fsconvert':
      // the convert-to-NTFS mark event (code/fs/summary); `done` follows
      r.result = ev;
      r.stepText = T('変換を確認しています', 'Confirming the conversion');
      break;
    case 'verify':
      r.stepText = S.run.phaseVerify;
      break;
    case 'mbr2gpt':
      r.stepText = `mbr2gpt ${ev.phase ?? ''} (rc ${ev.rc ?? '?'})`;
      break;
    case 'schedule_plan':
    case 'schedule_decision':
      // schedule add/run/remove lead off with their plan/decision instead of
      // `plan`; a schedule run then emits ordinary backup progress + done
      r.plan = ev;
      r.stepText = T('計画を確認しています', 'Checking the plan');
      // a run (full/incr decision) writes one image: one progress row for it
      if (ev.action === 'full' || ev.action === 'incr') {
        const file = String(ev.output ?? '').split(/[\\/]/).pop() || ev.name;
        r.parts = [{ index: 1, total: 0, done: 0, state: 'active', label: `${ev.name} — ${file}` }];
      }
      break;
    case 'done':
      r.done = ev;
      if (r.kind !== 'clone') {
        r.overall.done = r.overall.total;
        for (const pt of r.parts) { pt.done = pt.total; pt.state = 'done'; }
      }
      r.stepText = T('完了しています', 'Finishing');
      break;
    case 'error':
      r.error = ev.message ?? 'unknown error';
      break;
  }
  rerenderIfRun();
}

function handleRunExit(ev) {
  const r = state.run;
  if (!acceptsRunExit(r, ev)) return;
  r.exit = ev.code ?? -1;
  r.stderr = ev.stderr;
  // `partmove check` exits with the chkdsk verdict (0-3); with a result event
  // that is a completed inspection, not a failure
  const checkOk = r.kind === 'check' && r.result && r.exit >= 0 && r.exit <= 3;
  const failed = r.error || (r.exit != null && r.exit !== 0 && !checkOk && !r.cancelled);
  if (failed || r.cancelled) { rerenderIfRun(); return; }
  if (r.kind === 'recscan') { state.run = null; ctx.go('recover/pick'); return; }
  if (checkOk) { ctx.go('check/done'); return; }
  // a --preos move does not "finish" here: it ends on the queued screen with
  // the restart choice — the move itself happens on the next boot
  if (r.kind === 'move' && r.queued) { ctx.go('move/queued'); return; }
  ctx.go(r.kind === 'resume' ? 'resume/done' : `${r.kind}/done`);
}

function rerenderIfRun() {
  const root = ctx.route.split('/')[0];
  if (['clone', 'move', 'alloc', 'resume', 'media', 'backup', 'restore',
    'create', 'delete', 'format', 'resize', 'copy', 'convert', 'wipe', 'recover', 'split', 'merge',
    'check', 'fsconvert', 'recluster',
    'schedule', 'schedrun', 'schedrm'].includes(root)) render();
}

// ---------- shell ----------

const NAV = [
  { key: 'home', route: 'home', ic: 'disks', label: () => S.nav.home, g: T('ディスクとパーティションの一覧を表示します。', 'Shows the disks and their partitions.') },
  { key: 'clone', route: 'clone/source', ic: 'migrate', label: () => S.nav.clone, g: T('システムディスクを別のディスクへ丸ごと複製します (OS の SSD 移行)。', 'Clones the whole system disk to another disk (migrating the OS to an SSD).') },
  { key: 'move', route: 'move/disk', ic: 'move', label: () => S.nav.move, g: T('パーティションを同じディスク上の別の位置へずらします (例: C: を広げるため回復を後ろへ)。', 'Shifts a partition to another position on the same disk (e.g. recovery toward the end to extend C:).') },
  { key: 'alloc', route: 'alloc/target', ic: 'grow', label: () => S.nav.alloc, g: T('後ろのパーティションから空きを移して C: などを大きくします (空き領域の割り当て)。', 'Grows C: or another partition with space from a partition after it (free space allocation).') },
  // a fresh start each time: the plan is cached in the flow's state
  { key: 'split', route: 'split/disk', ic: 'split', label: () => S.nav.split, g: T('NTFS パーティションのフォルダを、そのパーティションを縮小して作った新しいパーティションへ切り出します。', 'Moves folders of an NTFS partition to a new partition made by shrinking it.'), reset: () => { state.split = null; } },
  { key: 'merge', route: 'merge/disk', ic: 'merge', label: () => S.nav.merge, g: T('隣り合う 2 つの NTFS パーティションを、ファイルを移して 1 つにします。', 'Merges two adjacent NTFS partitions into one, moving the files over.'), reset: () => { state.merge = null; } },
  { key: 'restore', route: 'restore/image', ic: 'restore', label: () => S.nav.restore, g: T('バックアップしたイメージ (.pmimg) を復元します。増分チェーンの確認・検証もできます。', 'Restores a saved image (.pmimg). Shows and verifies incremental chains too.'), reset: () => { state.restore = null; } },
  { key: 'schedules', route: 'schedules', ic: 'sched', label: () => S.nav.schedules, g: T('タスクスケジューラに登録した予約バックアップの一覧です。今すぐ実行・削除もここから。', 'The scheduled backups registered in Task Scheduler. Run-now and remove live here too.') },
  { key: 'media', route: 'media/dest', ic: 'boot', label: () => S.nav.media, g: T('partmove / ssdclone が使える起動用 WinPE メディアを作ります (Windows が起動しないときの rescue 環境)。', 'Creates bootable WinPE media with partmove / ssdclone (a rescue environment for when Windows does not start).') },
  { key: 'resume', route: 'resume', ic: 'resume', label: () => S.nav.resume, g: T('途中で止まった移動を続けます。ジャーナルがあるときだけバッジが付きます。', 'Continues a move that stopped halfway. A badge appears only when a journal exists.'), badge: () => (state.journal?.exists ? 1 : 0) },
  { key: 'logs', route: 'logs', ic: 'logs', label: () => S.nav.logs, g: T('実行ログのフォルダを開きます。', 'Opens the run log folder.') },
];

function buildShell() {
  const app = document.getElementById('app');
  app.classList.remove('loading');
  app.replaceChildren();

  const titlebar = h('header', { id: 'titlebar' },
    h('div', { class: 'tb-l' },
      logo(24),
      h('span', { class: 'tb-name' }, S.app.name),
      h('button', { class: 'tb-ver', id: 'tb-ver', title: T('バージョン情報', 'About disk-manage'), onclick: () => upd.openDialog(state.info?.version) }, ''),
      h('button', { class: 'tb-upd', id: 'tb-upd', style: 'display:none', 'data-test': 'upd-pill', onclick: () => upd.openDialog(state.info?.version) }, ''),
      chip(S.app.admin, 'admin'),
      isMock ? chip('MOCK', 'mock') : null),
    h('div', { class: 'tb-r' },
      btn('', { ic: 'refresh', kind: 'icon', title: T('最新の状態に更新', 'Refresh'), onclick: () => refresh() }),
      btn('', { ic: 'moon', kind: 'icon', title: T('テーマ切り替え', 'Toggle theme'), onclick: toggleTheme, id: 'btn-theme' }),
      btn('', { ic: 'guide', kind: 'icon', title: T('ガイドパネルの表示/非表示', 'Show/hide the guide panel'), id: 'btn-guide', onclick: () => guide.setCollapsed(!guide.isCollapsed()) })));

  const nav = h('nav', { id: 'nav' },
    h('div', { class: 'nav-group' },
      NAV.map((n) => h('button', {
        class: 'ni', 'data-route': n.route, 'data-test': `nav-${n.key}`, title: n.label(),
        onclick: () => {
          if (!n.reset) { ctx.go(n.route); return; }
          n.reset();
          if (location.hash === `#${n.route}`) render(); else ctx.go(n.route);
        },
        onmouseenter: () => guide.show(guide.section(n.label(), n.g, 'info')),
        onmouseleave: () => guide.show(),
      },
        icon(n.ic, 17), h('span', { class: 'ni-t' }, n.label()),
        // hidden until journal_status answers: shown empty it reads as "unfinished work"
        n.badge ? h('span', { class: 'ni-badge', id: `badge-${n.key}`, style: 'display:none' }, '') : null))));

  const guideEl = h('aside', { id: 'guide' },
    h('div', { class: 'g-head' },
      icon('guide', 15), h('span', {}, S.common.guide),
      btn('', { ic: 'chevR', kind: 'icon sm', title: T('ガイドをたたむ', 'Collapse the guide'), onclick: () => guide.setCollapsed(true) })),
    h('div', { class: 'g-body', id: 'g-body' }),
    h('button', { class: 'g-open', title: T('ガイドを開く', 'Open the guide'), onclick: () => guide.setCollapsed(false) }, icon('guide', 16)));

  const main = h('main', { id: 'main' }, h('div', { id: 'screen' }));
  app.append(titlebar, h('div', { id: 'body' }, nav, main, guideEl));
  guide.mount(document.getElementById('g-body'));
  guide.autoFit();
  window.addEventListener('resize', guide.autoFit);
  paintThemeBtn();
}

function paintHeader() {
  const v = document.getElementById('tb-ver');
  if (v && state.info?.version) v.textContent = `v${state.info.version}`;
  const b = document.getElementById('badge-resume');
  if (b) {
    const n = state.journal?.exists ? 1 : 0;
    b.textContent = n || '';
    b.style.display = n ? '' : 'none';
  }
  const u = document.getElementById('tb-upd');
  if (u) {
    // a failed update outranks "newer available": the dialog explains it
    const failed = upd.failedUpdate();
    u.textContent = failed ? T('更新が完了しませんでした', 'Update did not finish')
      : upd.newer() ? T(`v${upd.state().result.latest} があります`, `v${upd.state().result.latest} available`) : '';
    u.classList.toggle('warn', !!failed);
    u.style.display = failed || upd.newer() ? '' : 'none';
  }
}

// preview-only helpers (mock backend): hash modifiers select demo states
async function applyMockMods(mods, path) {
  if (!isMock || !state.disks) return;
  if (mods.has('journal')) {
    setJournal({ version: 1, exists: true, disk: 3, part_id: 'D11A0000-0002-4000-8000-0000000000BB', phase: 'copy', done: 40000000000, length: 107374182400, from: 105906176, to: 358615252992 });
    try { state.journal = await invoke('journal_status'); } catch { state.journal = null; }
  }
  if (mods.has('loadfail')) state.disksError = T('mock: 強制的な読み込み失敗', 'mock: forced load failure');
  if (mods.has('pffail')) window.__MOCK_PFFAIL__ = true;
  if (mods.has('blockers')) window.__MOCK_BLOCKERS__ = true;
  if (mods.has('sel')) state.sel = { disk: 3, part: 2 };
  if (mods.has('ajournal')) {
    setJournal({
      version: 1, exists: true, kind: 'alloc', disk: 0,
      disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789', size: 30 * (1 << 30),
      target_part: 'B3A5E001-1003-4003-8003-000000000003', donor_part: 'B3A5E001-1005-4005-8005-000000000005',
      done_steps: 2, total_steps: 6,
      steps: [
        { n: 1, kind: 'winre_disable', partition: 4 },
        { n: 2, kind: 'shrink', partition: 5, from_length: 500264296960, new_length: 500264296960 - 30 * (1 << 30) },
        { n: 3, kind: 'move', partition: 5, from: 499940572672, to: 499940572672 + 30 * (1 << 30), length: 500264296960 - 30 * (1 << 30), kind_name: 'basic' },
        { n: 4, kind: 'move', partition: 4, from: 499122683392, to: 499122683392 + 30 * (1 << 30), length: 817889280, kind_name: 'recovery' },
        { n: 5, kind: 'winre_enable', partition: 4 },
        { n: 6, kind: 'extend', partition: 3, from_length: 499000000000, new_length: 499000000000 + 30 * (1 << 30) },
      ],
      inner: null,
    });
    try { state.journal = await invoke('journal_status'); } catch { state.journal = null; }
  }
  if (mods.has('sjournal')) {
    // a split stopped after its shrink + create: two folder moves left
    const src = 'F1E20000-0001-4000-8000-0000000000CC', dst = 'E5F60000-0000-4000-8000-0000000000C4';
    setJournal({
      version: 1, exists: true, kind: 'split', disk: 5, disk_guid: 'C0DE5A11-0005-4005-8005-000000000005',
      done_steps: 2, total_steps: 4,
      steps: [
        { n: 1, kind: 'resize', partition: 1, part_id: src, new_length: 476 * (1 << 30) },
        { n: 2, kind: 'create', partition: 3, part_id: dst, start: 1048576 + 476 * (1 << 30), length: 124 * (1 << 30), label: 'Photos', letter: 'K:' },
        { n: 3, kind: 'move', partition: 1, part_id: src, src: 'Photos', to_partition: 3, to_part_id: dst, dst: 'Photos' },
        { n: 4, kind: 'move', partition: 1, part_id: src, src: 'Music', to_partition: 3, to_part_id: dst, dst: 'Music' },
      ],
    });
    try { state.journal = await invoke('journal_status'); } catch { state.journal = null; }
  }
  if (mods.has('misalign')) window.__MOCK_MISALIGN__ = true;
  if (mods.has('nocand')) window.__MOCK_NOCAND__ = true;
  // PreOS reservation states: #home:preos-queued / preos-interrupted /
  // preos-done / preos-failed / preos-failed-flying / preos-missing / preos-queued-disarmed
  for (const m of ['queued', 'queued-disarmed', 'interrupted', 'done', 'failed', 'failed-flying', 'missing']) {
    if (mods.has(`preos-${m}`)) {
      setPreos(m);
      try { state.preos = await invoke('preos_status'); } catch (e) { state.preosErr = String(e); }
    }
  }
  if (mods.has('nooscdimg')) window.__MOCK_NOOSCDIMG__ = true;
  if (mods.has('media-exists')) window.__MOCK_MEDIA_EXISTS__ = true;
  // the queued result screen reached after a --preos move apply
  if (path === 'move/queued' && !state.run?.queued) {
    state.move.preos = true;
    beginRun('move', 'partmove move 0 3 --to 400122683392 --preos');
    state.run.queue = { event: 'queue', id: '7c0a1b2c', disk: 0, disk_guid: 'A1B2C3D4-E5F6-7890-ABCD-EF0123456789', steps_total: 1, steps_done: 0, steps: [{ n: 1, op: 'move', partition: 3 }] };
    state.run.queued = { event: 'queued', id: '7c0a1b2c', site: 'recovery', site_disk: 0, site_partition: 4, wim: '\\Recovery\\disk-manage\\preos.wim', bcd: '{12345678-abcd-ef01-2345-6789abcdef01}' };
    state.run.done = {}; state.run.exit = 0;
  }
  // media preview routes start with a sensible destination picked
  if (path.startsWith('media/') && state.media == null) {
    state.media = { kind: 'volume', letter: 'H:', path: '', overwrite: false, plan: null, planErr: null, oscdimg: undefined };
  }
  // op-flow defaults so preview routes (create/plan, wipe/run…) show a real state
  const opRoots = ['create', 'delete', 'format', 'resize', 'copy', 'convert', 'wipe', 'recover', 'split', 'merge', 'check', 'fsconvert', 'recluster'];
  const opRoot = opRoots.find((k) => path.startsWith(`${k}/`));
  if (opRoot) {
    ensureOpState(opRoot);
    if (state.create && state.create.size == null) state.create.size = Math.min(20 * (1 << 30), state.create.seg?.length ?? 20 * (1 << 30));
    if (state.resize && state.resize.size == null) {
      const d = state.disks.find((x) => x.number === state.resize.disk);
      const p = (d?.partitions ?? []).find((x) => x.number === state.resize.partition);
      if (p) state.resize.size = Math.floor((p.length * 0.7) / MiB) * MiB;
    }
    // split previews past the folder step start with Photos picked;
    // `:problems` adds Projects, whose in-use/cloud files fail the plan
    if (state.split && path.startsWith('split/') && ['options', 'plan'].includes(path.split('/')[1]) && !state.split.dirs?.length) {
      state.split.dirs = mods.has('problems') ? ['Photos', 'Projects'] : ['Photos'];
    }
    if (state.recover && path.startsWith('recover/pick')) {
      state.recover.candidates = window.__MOCK_NOCAND__ ? [] : [
        { n: 1, fs: 'ntfs', start: 17825792, length: 734003200, label: 'DATA', via_backup: false, confidence: 'high', notes: ['backup boot sector', '$MFT', '$MFTMirr'] },
        { n: 2, fs: 'exfat', start: 107480088576, length: 32212254720, label: null, via_backup: true, confidence: 'low', notes: ['backup boot sector only'] },
      ];
      state.recover.scanned = true;
      if (state.recover.pick == null && state.recover.candidates.length) state.recover.pick = 1;
    }
  }
  const a = state.alloc;
  if (a.disk == null || a.target == null) {
    const sys = state.disks.find((d) => d.system) ?? state.disks[0];
    const tgt = (sys?.partitions ?? []).find((p) => (p.volume?.letters ?? []).includes('C:'))
      ?? (sys?.partitions ?? []).find((p) => p.volume?.fs === 'NTFS');
    if (tgt) {
      a.disk = sys.number; a.target = tgt.number;
      if (a.donor == null) {
        const dn = [...(sys.partitions ?? [])].reverse().find((p) => p.start > tgt.start && p.volume?.fs === 'NTFS' && p.kind === 'basic');
        if (dn) a.donor = dn.number;
      }
      if (a.size == null) a.size = 30 * (1 << 30);
    }
  }
  const c = state.clone;
  if (c.source == null) c.source = state.systemDisk;
  if (c.target == null && (state.disks ?? []).some((d) => d.target_ok) && path !== 'clone/source') {
    c.target = state.disks.find((d) => d.target_ok)?.number;
  }
  const m = state.move;
  if (m.disk == null || m.part == null) {
    // prefer a partition that can actually go somewhere (a free gap >= its size)
    outer: for (const d of state.disks) {
      if (d.system || d.style !== 'gpt' || d.error) continue;
      for (const p of d.partitions ?? []) {
        if (movable(d, p) !== true) continue;
        const iv = placementIntervals(d, p, p.length);
        // needs at least one 1 MiB-aligned step of slack to count as movable
        if (iv.some((i) => i.end - i.start >= p.length + (1 << 20))) {
          if (m.disk == null) { m.disk = d.number; m.part = p.number; }
          else if (m.part == null) m.part = p.number;
          break outer;
        }
      }
    }
    if (m.disk == null) {
      m.disk = state.disks.find((d) => !d.system && d.style === 'gpt' && (d.partitions ?? []).some((p) => movable(d, p) === true))?.number;
    }
    if (m.part == null) {
      const d = state.disks.find((x) => x.number === m.disk);
      m.part = (d?.partitions ?? []).find((p) => movable(d, p) === true)?.number;
    }
  }
  if (m.disk != null && m.part != null && m.to == null && path.startsWith('move/') && !['disk', 'part'].includes(path.split('/')[1])) {
    const d = state.disks.find((x) => x.number === m.disk);
    const p = d?.partitions.find((x) => x.number === m.part);
    if (d && p) {
      const iv = placementIntervals(d, p, p.length);
      const roomy = iv.find((i) => i.end - i.start >= p.length + (1 << 20));
      if (roomy) m.to = roomy.start !== p.start ? roomy.start : Math.max(roomy.start, roomy.end - p.length);
      else m.to = p.start;
    }
  }
}

async function refresh() {
  state.disksError = null;
  // side by side: when a spun-down HDD has to wake, the waits must not add up
  const [disks, journal, preos] = await Promise.allSettled([
    invoke('list_disks'), invoke('journal_status'), invoke('preos_status'),
  ]);
  if (disks.status === 'fulfilled') {
    const doc = disks.value;
    state.disks = doc.disks ?? [];
    state.systemDisk = doc.system_disk ?? -1;
    state.volumesError = doc.volumes_error ?? null;
    state.disksAt = new Date();
    // reselect sanity: drop selection that vanished
    if (state.sel && !state.disks.some((d) => d.number === state.sel.disk && (d.partitions ?? []).some((p) => p.number === state.sel.part))) {
      state.sel = null;
    }
  } else {
    state.disksError = disks.reason;
    state.disks = state.disks ?? null;
  }
  state.journal = journal.status === 'fulfilled' ? journal.value : null;
  if (preos.status === 'fulfilled') {
    state.preos = preos.value;
    state.preosErr = null;
  } else {
    state.preos = null;
    state.preosErr = String(preos.reason);
  }
  const { path, mods } = parseHash();
  await applyMockMods(mods, path);
  paintHeader();
  render();
}

// ---------- close-during-run ----------

function showCloseConfirm() {
  if (document.querySelector('.overlay')) return;
  const overlay = h('div', { class: 'overlay' },
    h('div', { class: 'dialog' },
      h('div', { class: 'dlg-t' }, icon('warn', 18), S.close.title),
      h('p', { class: 'dlg-p' }, S.close.body),
      h('div', { class: 'dlg-b' },
        btn(S.close.stay, { kind: 'primary', onclick: () => overlay.remove() }),
        btn(S.close.quit, { kind: 'danger-ghost', onclick: () => invoke('force_exit') }))));
  document.body.append(overlay);
}

// ---------- boot ----------

async function boot() {
  buildShell();
  await listen('run-event', (e) => handleRunEvent(e.payload));
  await listen('run-exit', (e) => handleRunExit(e.payload));
  await listen('confirm-close', () => showCloseConfirm());
  try { state.info = await invoke('app_info'); } catch { state.info = null; }
  paintHeader();
  window.addEventListener('hashchange', render);
  if (!location.hash) location.hash = '#home';
  await refresh();
  paintHeader();
  render();
  // after the first paint, never in its way; a failure only shows in the dialog
  upd.onChange(paintHeader);
  upd.loadOutcome();
  if (upd.enabled()) upd.check();
}

boot().catch((e) => {
  // last-resort surface: a boot failure must never leave a silent blank window
  console.error(e);
  const screen = document.getElementById('screen');
  if (screen) {
    screen.replaceChildren(h('div', { class: 'home' },
      callout('danger', 'error', S.errors.loadFailed, String(e?.stack ?? e))));
  }
});
