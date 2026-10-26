// App shell: title bar, left nav, guide panel, hash router, run-event reducer.
import { S } from './strings.js';
import { icon, iconHtml, logo } from './icons.js';
import { h, chip, btn, callout } from './components.js';
import * as guide from './guide.js';
import { invoke, listen, isMock } from './backend.js';
import { homeScreen, resumeScreen, logsScreen } from './screens.js';
import { cloneScreen, moveScreen, runScreen, doneScreen, placementIntervals, movable } from './wizards.js';
import { allocScreen, stepLabel } from './alloc.js';
import { DISKS as _mockDisks, frozenEvents, frozenDone, setJournal } from './mock.js';

const state = {
  info: null,
  disks: null, disksError: null, disksAt: null, systemDisk: -1,
  journal: null, sel: null,
  clone: { source: null, target: null, opts: {}, plan: null },
  move: { disk: null, part: null, to: null, plan: null },
  alloc: { disk: null, target: null, donor: null, size: null, plan: null, probe: null },
  run: null,
};

const ctx = {
  state,
  route: 'home',
  mods: new Set(),
  go: (r) => { location.hash = '#' + r; },
  rerender: () => render(),
  refresh,
  beginRun, runError, cancelRun,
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

const KNOWN = new Set(['home', 'clone', 'move', 'alloc', 'resume', 'logs']);

function render() {
  const { path, mods } = parseHash();
  ctx.route = path;
  ctx.mods = mods;
  applyTheme();
  window.__MOCK_FROZEN__ = mods.has('frozen');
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
  } else if (root === 'logs') {
    el = logsScreen(ctx);
  } else {
    el = homeScreen(ctx);
  }
  screen.append(el);
  document.getElementById('main').scrollTop = 0;
  setActiveNav(root);
  if (mods.has('confirm')) {
    const t = state.clone.target != null ? state.disks?.find((d) => d.number === state.clone.target) : null;
    const d = root === 'move' ? state.disks?.find((x) => x.number === state.move.disk) : t;
    if (d) {
      import('./wizards.js').then((w) => w.askConfirm(ctx, d, root === 'clone' ? S.confirm.cloneWarn : S.confirm.moveWarn, () => {}));
    }
  }
}

// entering run/done directly (preview, or reload): fabricate a deterministic run in mock
function ensureRun(kind) {
  if (!state.run || state.run.kind !== kind) {
    beginRun(kind, '');
    if (isMock) {
      for (const ev of frozenEvents(kind)) handleRunEvent(ev);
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
        if (ev.__exit) { state.run.exit = ev.code; } else handleRunEvent(ev);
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

function beginRun(kind, cmd) {
  state.run = {
    kind, cmd, plan: null, parts: [], vss: null,
    overall: { done: 0, total: 0 }, rate: 0, start: Date.now(),
    stepText: '起動しています…', done: null, error: null, exit: null, stderr: null, cancelled: false,
  };
}

function runError(msg) {
  if (state.run) { state.run.error = msg; rerenderIfRun(); }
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
  if (!r) return;
  switch (ev.event) {
    case 'plan':
      r.plan = ev;
      r.stepText = '計画を確認しています';
      if (ev.steps) {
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
      r.stepText = `VSS スナップショットを作成中 (ボリューム ${ev.volumes}、ライター ${ev.writers})`;
      break;
    case 'step': {
      const pt = r.parts.find((p) => p.index === ev.n);
      if (pt) pt.state = ev.state === 'done' ? 'done' : 'active';
      const dnum = r.plan?.disk ?? state.journal?.disk;
      const dd = state.disks?.find((x) => x.number === dnum);
      const s = (r.plan?.steps ?? []).find((x) => x.n === ev.n);
      r.stepText = s ? `${ev.n}/${ev.of}: ${stepLabel(s, dd)}` : `ステップ ${ev.n}/${ev.of}`;
      break;
    }
    case 'warning':
      r.stepText = ev.message ?? r.stepText;
      break;
    case 'progress':
      if (r.kind === 'alloc' || (ev.step != null && r.parts.some((p) => p.step))) {
        const pt = r.parts.find((p) => p.index === ev.step);
        if (pt) { pt.done = ev.done; pt.total = ev.total ?? pt.total; pt.state = 'active'; }
        r.overall.done = ev.overall_done ?? r.overall.done;
        r.overall.total = ev.overall_total ?? r.overall.total;
        r.rate = ev.rate ?? r.rate;
        r.stepText = `${pt?.label ?? `#${ev.step}`} — データをコピーしています`;
      } else if (r.kind === 'clone') {
        const pt = r.parts.find((p) => p.index === ev.partition);
        if (pt) { pt.done = ev.done; pt.state = 'active'; }
        r.overall.done = ev.overall_done ?? r.overall.done;
        r.overall.total = ev.overall_total ?? r.overall.total;
        r.rate = ev.rate ?? r.rate;
        r.stepText = `パーティション #${ev.partition} をコピーしています`;
      } else {
        const pt = r.parts[0];
        if (pt) { pt.done = ev.done; pt.state = 'active'; }
        r.overall.done = ev.done ?? r.overall.done;
        r.overall.total = ev.total ?? r.overall.total;
        r.rate = ev.rate ?? r.rate;
        r.stepText = 'データをコピーしています';
      }
      break;
    case 'partition_done': {
      const pt = r.parts.find((p) => p.index === ev.partition);
      if (pt) { pt.done = pt.total; pt.state = 'done'; pt.verified = ev.verified; }
      break;
    }
    case 'done':
      r.done = ev;
      if (r.kind !== 'clone') {
        r.overall.done = r.overall.total;
        for (const pt of r.parts) { pt.done = pt.total; pt.state = 'done'; }
      }
      r.stepText = '完了しています';
      break;
    case 'error':
      r.error = ev.message ?? 'unknown error';
      break;
  }
  rerenderIfRun();
}

function handleRunExit(ev) {
  const r = state.run;
  if (!r) return;
  r.exit = ev.code;
  r.stderr = ev.stderr;
  const failed = r.error || (r.exit != null && r.exit !== 0 && !r.cancelled);
  if (failed || r.cancelled) { rerenderIfRun(); return; }
  ctx.go(r.kind === 'clone' ? 'clone/done' : r.kind === 'move' ? 'move/done' : r.kind === 'alloc' ? 'alloc/done' : 'resume/done');
}

function rerenderIfRun() {
  const root = ctx.route.split('/')[0];
  if (['clone', 'move', 'alloc', 'resume'].includes(root)) render();
}

// ---------- shell ----------

const NAV = [
  { key: 'home', route: 'home', ic: 'disks', label: () => S.nav.home, g: 'ディスクとパーティションの一覧を表示します。' },
  { key: 'clone', route: 'clone/source', ic: 'migrate', label: () => S.nav.clone, g: 'システムディスクを別のディスクへ丸ごと複製します (OS の SSD 移行)。' },
  { key: 'move', route: 'move/disk', ic: 'move', label: () => S.nav.move, g: 'パーティションを同じディスク上の別の位置へずらします (例: C: を広げるため回復を後ろへ)。' },
  { key: 'alloc', route: 'alloc/target', ic: 'resize', label: () => S.nav.alloc, g: '後ろのパーティションから空きを移して C: などを大きくします (空き領域の割り当て)。' },
  { key: 'resume', route: 'resume', ic: 'resume', label: () => S.nav.resume, g: '途中で止まった移動を続けます。ジャーナルがあるときだけバッジが付きます。', badge: () => (state.journal?.exists ? 1 : 0) },
  { key: 'logs', route: 'logs', ic: 'logs', label: () => S.nav.logs, g: '実行ログのフォルダを開きます。' },
];
const PLANNED = [
  [11, 'plus'], [12, 'resize'], [13, 'resize'], [14, 'boot'], [15, 'tag'], [16, 'swap'], [17, 'merge'], [18, 'wipe'],
];

function buildShell() {
  const app = document.getElementById('app');
  app.classList.remove('loading');
  app.replaceChildren();

  const titlebar = h('header', { id: 'titlebar' },
    h('div', { class: 'tb-l' },
      logo(24),
      h('span', { class: 'tb-name' }, S.app.name),
      h('span', { class: 'tb-ver', id: 'tb-ver' }, ''),
      chip(S.app.admin, 'admin'),
      isMock ? chip('MOCK', 'mock') : null),
    h('div', { class: 'tb-r' },
      btn('', { ic: 'refresh', kind: 'icon', title: '最新の状態に更新', onclick: () => refresh() }),
      btn('', { ic: 'moon', kind: 'icon', title: 'テーマ切り替え', onclick: toggleTheme, id: 'btn-theme' }),
      btn('', { ic: 'guide', kind: 'icon', title: 'ガイドパネルの表示/非表示', id: 'btn-guide', onclick: () => guide.setCollapsed(!guide.isCollapsed()) })));

  const nav = h('nav', { id: 'nav' },
    h('div', { class: 'nav-group' },
      NAV.map((n) => h('button', {
        class: 'ni', 'data-route': n.route, 'data-test': `nav-${n.key}`, title: n.label(),
        onclick: () => ctx.go(n.route),
        onmouseenter: () => guide.show(guide.section(n.label(), n.g, 'info')),
        onmouseleave: () => guide.show(),
      },
        icon(n.ic, 17), h('span', { class: 'ni-t' }, n.label()),
        n.badge ? h('span', { class: 'ni-badge', id: `badge-${n.key}` }, '') : null))),
    h('div', { class: 'nav-sep' }, h('span', {}, S.nav.planned)),
    h('div', { class: 'nav-group dim' },
      PLANNED.map(([num, ic]) => h('button', {
        class: 'ni planned',
        onmouseenter: () => guide.show(guide.section(S.planned[num], `GitHub issue #${num} として計画されています。まだ使えません。`, 'info')),
        onmouseleave: () => guide.show(),
        onclick: () => guide.stick(guide.section(S.planned[num], `GitHub issue #${num} として計画されています。まだ使えません。`, 'info')),
      }, icon(ic, 15), h('span', { class: 'ni-t' }, S.planned[num])))));

  const guideEl = h('aside', { id: 'guide' },
    h('div', { class: 'g-head' },
      icon('guide', 15), h('span', {}, S.common.guide),
      btn('', { ic: 'chevR', kind: 'icon sm', title: 'ガイドをたたむ', onclick: () => guide.setCollapsed(true) })),
    h('div', { class: 'g-body', id: 'g-body' }),
    h('button', { class: 'g-open', title: 'ガイドを開く', onclick: () => guide.setCollapsed(false) }, icon('guide', 16)));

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
}

// preview-only helpers (mock backend): hash modifiers select demo states
async function applyMockMods(mods, path) {
  if (!isMock || !state.disks) return;
  if (mods.has('journal')) {
    setJournal({ version: 1, exists: true, disk: 3, part_id: 'D11A0000-0002-4000-8000-0000000000BB', phase: 'copy', done: 40000000000, length: 107374182400, from: 105906176, to: 358615252992 });
    try { state.journal = await invoke('journal_status'); } catch { state.journal = null; }
  }
  if (mods.has('loadfail')) state.disksError = 'mock: 強制的な読み込み失敗';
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
  try {
    const doc = await invoke('list_disks');
    state.disks = doc.disks ?? [];
    state.systemDisk = doc.system_disk ?? -1;
    state.volumesError = doc.volumes_error ?? null;
    state.disksAt = new Date();
    // reselect sanity: drop selection that vanished
    if (state.sel && !state.disks.some((d) => d.number === state.sel.disk && (d.partitions ?? []).some((p) => p.number === state.sel.part))) {
      state.sel = null;
    }
  } catch (e) {
    state.disksError = e;
    state.disks = state.disks ?? null;
  }
  try {
    state.journal = await invoke('journal_status');
  } catch {
    state.journal = null;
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
  window.addEventListener('hashchange', render);
  if (!location.hash) location.hash = '#home';
  await refresh();
  paintHeader();
  render();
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
