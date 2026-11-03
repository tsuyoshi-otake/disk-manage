// Scheduled backups (#85): `partmove schedule` — Task Scheduler-driven backups
// of one partition. The list screen is the read-only `schedule list --json`
// document; add / run-now / remove follow the same plan -> confirm -> run ->
// done flow as the other ops. The CLI does every trust check (destination
// volume, folder ACL chain, key file); the GUI only validates argument shapes
// and shows the CLI's own check/fix text.
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes } from './fmt.js';
import * as guide from './guide.js';
import { h, chip, btn, callout, simpleDialog, pageHeader } from './components.js';
import { invoke } from './backend.js';
import { wizFrame, runScreen, doneScreen, askConfirm } from './wizards.js';
import { opPlan, partLine, disk } from './ops.js';

const DOW_KEYS = ['sun', 'mon', 'tue', 'wed', 'thu', 'fri', 'sat'];
const NAME_RE = /^[A-Za-z0-9_][A-Za-z0-9_-]{0,31}$/;
const AT_RE = /^([01][0-9]|2[0-3]):[0-5][0-9]$/;

// The disks document carries no disk GUID, so the recorded partition GUID
// identifies the source on its own (GPT partition GUIDs are unique per disk).
function schedSource(ctx, row) {
  const want = String(row.part_guid ?? '').toUpperCase();
  if (!want) return null;
  for (const d of ctx.state.disks ?? []) {
    for (const p of d.partitions ?? []) {
      if (p.id && String(p.id).toUpperCase() === want) return { d, p };
    }
  }
  return null;
}

// `daily` / `weekly:<mon,...>` in words; weekday names come from S.sched.dows.
function everyText(every, at) {
  if (String(every).toLowerCase() === 'daily') return S.sched.everyDaily(at ?? '');
  const days = String(every ?? '').replace(/^weekly:/i, '').split(',')
    .map((k) => S.sched.dows[DOW_KEYS.indexOf(k.trim().toLowerCase())]).filter(Boolean)
    .join(T('・', ', '));
  return S.sched.everyWeekly(days, at ?? '');
}

function kv(label, ...kids) {
  return h('div', { class: 'sched-kv' }, h('span', { class: 'k' }, label), h('span', { class: 'v' }, ...kids));
}

function codeEl(t) {
  return h('code', {}, String(t ?? ''));
}

// the read-only document is fetched once per visit (like image_info —
// refused while another operation is running); the run/remove screens also
// call this so a reload mid-flow still resolves the source row
function ensureSchedDoc(ctx) {
  const st = ctx.state;
  if (st.schedDoc != null || st.schedErr != null || st._schedLoading) return;
  st._schedLoading = true;
  invoke('schedule_list')
    .then((doc) => { st.schedDoc = doc; st._schedLoading = false; ctx.rerender(); })
    .catch((e) => { st.schedErr = String(e); st._schedLoading = false; ctx.rerender(); });
}

// ============================ 一覧 ==========================================

export function schedulesScreen(ctx) {
  const st = ctx.state;
  guide.stick(
    guide.section(T('予約バックアップとは', 'About scheduled backups'),
      T('パーティションを定期的にイメージへバックアップする設定です。タスクスケジューラのタスクが SYSTEM 権限で <code>partmove schedule run</code> を実行します。', 'Settings that back a partition up to an image on a schedule. A Task Scheduler task runs <code>partmove schedule run</code> as SYSTEM.'), 'sched') +
    guide.section(T('安全のしくみ', 'How it stays safe'), guide.list([
      T('実行するたび、CLI が保存先ボリューム・フォルダの権限・鍵ファイルを登録時の記録と突き合わせます。', 'On every run the CLI compares the destination volume, folder permissions and key file against what was recorded.'),
      T('「今すぐ実行」は SYSTEM ではなく、昇格済みのこのユーザーで実行されます (信頼チェーンは同じです)。', '"Run now" executes as this elevated user, not SYSTEM (the same trust chain applies).'),
    ]), 'shield') +
    guide.note(T('新しい予約は、ディスク画面のパーティション操作バーにある「予約…」から追加します。', 'Add a schedule from "Schedule…" in a partition\'s action bar on the Disks screen.'))
  );
  ensureSchedDoc(ctx);
  const reload = btn(S.sched.reload, {
    ic: 'refresh', cls: 'sm', test: 'sched-reload',
    onclick: () => { st.schedDoc = null; st.schedErr = null; ctx.rerender(); },
  });
  const rows = st.schedDoc?.schedules;
  return h('div', { class: 'home' },
    h('div', { class: 'home-head' }, pageHeader(S.sched.title, S.sched.why), reload),
    st.schedErr ? callout('danger', 'error', S.errors.loadFailed, st.schedErr) : null,
    !rows && !st.schedErr ? h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.sched.loading) : null,
    rows && rows.length === 0 ? h('div', { class: 'dcard-home' }, callout('info', 'sched', S.sched.none, S.sched.noneHow)) : null,
    (rows ?? []).map((r) => schedRow(ctx, r)));
}

function schedRow(ctx, row) {
  if (row.valid === false) {
    return h('div', { class: 'dcard-home', 'data-test': `sched-${row.name}` },
      h('div', { class: 'dc-head' },
        h('div', { class: 'dc-title' }, h('span', { class: 'dc-n' }, row.name), chip(S.sched.invalid, 'warn'))),
      callout('danger', 'error', row.name, row.error),
      h('div', { class: 'sched-acts' }, rmBtn(ctx, row)));
  }
  const src = schedSource(ctx, row);
  const last = row.last;
  const volSwap = typeof last?.error === 'string' && last.error.includes('the schedule was added with');
  return h('div', { class: 'dcard-home', 'data-test': `sched-${row.name}` },
    h('div', { class: 'dc-head' },
      h('div', { class: 'dc-title' }, h('span', { class: 'dc-n' }, row.name),
        row.task === false ? chip(S.sched.noTask, 'warn') : null,
        last ? chip(last.state === 'ok' ? S.sched.lastOk : S.sched.lastErr, last.state === 'ok' ? 'ok' : 'warn') : chip(S.sched.neverRan)),
      h('div', { class: 'dc-meta' }, nextRunText(row.next_run))),
    src
      ? kv(S.sched.srcLbl, `${S.common.diskN(src.d.number)} #${src.p.number} ${src.p.volume?.letters?.[0] ?? ''} (${fmtBytes(src.p.length)})`)
      : callout('warn', 'warn', S.sched.detached, S.sched.detachedWhy),
    kv(S.sched.dirLbl, codeEl(row.dir)),
    kv(S.sched.everyLbl, everyText(row.every, row.at)),
    kv(S.sched.keepLbl, S.sched.retain(row.full_every ?? '—', row.keep_chains ?? '—'), row.compress ? [' · ', chip(S.bk.imgComp)] : ''),
    row.task === false ? callout('danger', 'error', S.sched.noTask, S.sched.noTaskWhy) : null,
    last ? lastBlock(last) : null,
    volSwap ? callout('danger', 'error', S.sched.volMismatch, S.sched.volMismatchBody) : null,
    row.dest_volume ? h('div', { class: 'sched-vol' }, `${S.sched.volLbl}: ${row.dest_volume}`) : null,
    h('div', { class: 'sched-acts' },
      btn(S.sched.runNow, {
        ic: 'play', kind: 'primary', cls: 'sm', test: `sched-run-${row.name}`,
        onclick: () => { ctx.state.schedrun = { name: row.name, plan: null, planErr: null }; ctx.go('schedrun/plan'); },
      }),
      rmBtn(ctx, row)));
}

function nextRunText(next) {
  if (!next) return '';
  return `${S.sched.nextLbl}: ${next}`;
}

function lastBlock(last) {
  const when = last.ended ? new Date(last.ended * 1000).toLocaleString() : '';
  const kind = last.backup === 'full' ? S.bk.kindFull : last.backup === 'incr' ? S.bk.kindIncr : '';
  return h('div', {},
    kv(S.sched.lastLbl,
      last.state === 'ok' ? chip(S.sched.lastOk, 'ok') : chip(S.sched.lastErr, 'warn'),
      ` ${kind ? kind + ' ' : ''}${when}`),
    last.file ? kv(S.sched.fileLbl, codeEl(last.file)) : null,
    last.error ? callout('warn', 'warn', S.sched.lastErr, last.error) : null);
}

function rmBtn(ctx, row) {
  return btn(S.sched.remove, {
    ic: 'trash', kind: 'danger-ghost', cls: 'sm', test: `sched-rm-${row.name}`,
    onclick: () => { ctx.state.schedrm = { name: row.name, plan: null, planErr: null }; ctx.go('schedrm/plan'); },
  });
}

// ============================ 今すぐ実行 / 削除 =============================

function rowByName(ctx, name) {
  return (ctx.state.schedDoc?.schedules ?? []).find((r) => r.name === name) ?? null;
}

export function schedRunScreen(ctx) {
  const st = ctx.state.schedrun;
  const sub = ctx.route.split('/')[1] ?? 'plan';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (!st?.name) return schedulesScreen(ctx);
  ensureSchedDoc(ctx);
  const o = S.op.schedrun;
  const row = rowByName(ctx, st.name);
  const src = row && row.valid !== false ? schedSource(ctx, row) : null;
  guide.stick(
    guide.section(T('今すぐ実行とは', 'About "Run now"'), guide.list([
      T('タスクが次回時刻に実行するのと同じバックアップを、いま昇格済みのユーザーとして実行します。', 'Runs the same backup the task would run at the next scheduled time, right now as the elevated user.'),
      T('保存先のボリューム・権限・鍵ファイルは CLI が再検査します。', 'The CLI re-checks the destination volume, permissions and key file.'),
    ]), 'info')
  );
  return opPlan(ctx, 'schedrun', {
    title: o.planTitle(st.name), stepIdx: 0, disk: src?.d,
    back: () => ctx.go('schedules'),
    summary: (plan) => h('div', {},
      kv(S.sched.srcLbl, src ? `${S.common.diskN(src.d.number)} #${src.p.number} ${src.p.volume?.letters?.[0] ?? ''}` : '—'),
      kv(o.actionLbl, chip(plan.action === 'full' ? o.actionFull : o.actionIncr, plan.action === 'full' ? 'warn' : 'ok')),
      plan.base ? kv(o.baseLbl, codeEl(plan.base)) : null,
      plan.output ? kv(o.outLbl, codeEl(plan.output)) : null,
      kv(o.chainsLbl, o.chainsVal(plan.chains ?? '—', plan.keep_chains ?? '—')),
      (plan.delete ?? []).length ? kv(o.delLbl, plan.delete.map((f) => h('div', {}, codeEl(f)))) : null),
    cmd: 'plan_schedule_run', args: () => ({ name: st.name }),
    runCmd: 'run_schedule_run', runArgs: () => ({ name: st.name }),
    runDesc: () => `partmove schedule run ${st.name}`,
    confirm: (onOk) => (src?.d
      ? askConfirm(ctx, src.d, o.confirm, onOk)
      : simpleDialog({ title: o.planTitle(st.name), ic: 'warn', body: o.why, okLabel: S.common.run, onOk })),
  });
}

export function schedRemoveScreen(ctx) {
  const st = ctx.state.schedrm;
  const sub = ctx.route.split('/')[1] ?? 'plan';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (!st?.name) return schedulesScreen(ctx);
  ensureSchedDoc(ctx);
  const o = S.op.schedrm;
  const row = rowByName(ctx, st.name);
  const src = row && row.valid !== false ? schedSource(ctx, row) : null;
  guide.stick(
    guide.section(T('削除するとどうなるか', 'What removing does'), guide.list([
      T('タスクスケジューラのタスクと定義ファイルだけを消します。', 'Only the Task Scheduler task and the definition file are deleted.'),
      T('イメージ・鍵ファイルは残るので、容量が要らなくなったイメージはエクスプローラーで消せます。', 'Images and the key file remain, so unneeded images can be deleted in File Explorer.'),
    ]), 'info')
  );
  return opPlan(ctx, 'schedrm', {
    title: o.planTitle(st.name), stepIdx: 0, disk: src?.d,
    back: () => ctx.go('schedules'),
    // the remove decision puts the definition file in `output`
    summary: (plan) => h('div', {},
      row?.dir ? kv(S.sched.dirLbl, codeEl(row.dir)) : null,
      plan.output ? kv(o.defLbl, codeEl(plan.output)) : null,
      callout('info', 'info', o.keepImages)),
    cmd: 'plan_schedule_remove', args: () => ({ name: st.name }),
    runCmd: 'run_schedule_remove', runArgs: () => ({ name: st.name }),
    runDesc: () => `partmove schedule remove ${st.name}`,
    // removing works even when the source disk is detached, so it cannot always
    // ask for the disk's serial — a plain OK dialog covers that case
    confirm: (onOk) => (src?.d
      ? askConfirm(ctx, src.d, o.confirm, onOk)
      : simpleDialog({ title: S.sched.rmTitle(st.name), ic: 'warn', body: S.sched.rmBody, warn: S.sched.rmKeep, okLabel: S.sched.rmOk, onOk })),
  });
}

// ============================ 追加ウィザード ================================

export function scheduleScreen(ctx) {
  const st = ctx.state.schedule;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return schedulePlan(ctx, st);
  return scheduleOptions(ctx, st);
}

// the default --dir: a NEW folder on the first non-system NTFS data drive.
// Never an existing folder — a plain user-created one fails the destination
// ACL chain check anyway (Authenticated Users can modify drive-root folders).
function defaultDir(ctx) {
  const ds = ctx.state.disks ?? [];
  const pick = (list) => {
    for (const d of list) {
      for (const p of d.partitions ?? []) {
        const l = p.volume?.letters?.[0];
        if (l && l !== 'C:' && /^[A-Za-z]:$/.test(l)) return `${l}\\disk-manage-backups`;
      }
    }
    return null;
  };
  return pick(ds.filter((d) => !d.system && !d.error && (d.partitions ?? []).some((p) => p.volume?.fs === 'NTFS')))
      ?? pick(ds.filter((d) => !d.system && !d.error))
      ?? 'D:\\disk-manage-backups';
}

function scheduleOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = (d?.partitions ?? []).find((q) => q.number === st.partition);
  if (!d || !p) return h('span');
  const o = S.op.schedule;
  if (!st.dir) st.dir = defaultDir(ctx);
  if (!Array.isArray(st.days)) st.days = [];
  if (st.at == null) st.at = '03:00';
  if (st.every == null) st.every = 'daily';
  guide.stick(
    guide.section(T('予約バックアップの設定', 'Scheduled backup settings'), guide.list([
      T('保存先は新しいフォルダ名を指定してください (無ければ権限を限定して作られます)。', 'Point the destination at a new folder (a missing one is created with restricted permissions).'),
      T('登録するとタスクが SYSTEM として動きます — 実行ファイルが %ProgramFiles% 配下のインストール済みのものでないと CLI が拒否します。', 'Once registered the task runs as SYSTEM — the CLI refuses unless the executable is the installed one under %ProgramFiles%.'),
    ]), 'info')
  );
  const nextBtn = btn(S.common.next, {
    kind: 'primary', ic: 'arrowR', test: 'wiz-next', onclick: () => ctx.go('schedule/plan'),
  });
  const nameHint = h('div', { class: 'pos-now', style: 'color:var(--err)' });
  const upd = () => {
    const bad = invalid();
    nextBtn.disabled = !!bad; nextBtn.title = bad ?? '';
    nameHint.textContent = nameBad() ? o.nameBad : '';
  };
  const dirIn = h('input', { class: 'pos-input', style: 'width:100%;max-width:520px', type: 'text', 'data-test': 'sched-dir', placeholder: o.dirPh, value: st.dir });
  dirIn.addEventListener('input', () => { st.dir = dirIn.value; st.plan = null; upd(); });
  const atIn = h('input', { class: 'pos-input', type: 'time', 'data-test': 'sched-at', value: st.at });
  atIn.addEventListener('input', () => { st.at = atIn.value; st.plan = null; upd(); });
  const feIn = h('input', { class: 'pos-input', type: 'number', min: 1, step: 1, 'data-test': 'sched-fe', value: st.full_every ?? 7, placeholder: o.fePh });
  feIn.addEventListener('input', () => { st.full_every = Number(feIn.value); st.plan = null; upd(); });
  const kcIn = h('input', { class: 'pos-input', type: 'number', min: 1, step: 1, 'data-test': 'sched-kc', value: st.keep_chains ?? 2, placeholder: o.kcPh });
  kcIn.addEventListener('input', () => { st.keep_chains = Number(kcIn.value); st.plan = null; upd(); });
  const nameIn = h('input', { class: 'pos-input', 'data-test': 'sched-name', placeholder: `d${st.disk}p${st.partition}`, value: st.name ?? '' });
  nameIn.addEventListener('input', () => { st.name = nameIn.value; st.plan = null; upd(); });
  const everyToggle = (label, val) => h('label', { class: 'opt' },
    h('input', {
      type: 'checkbox', checked: st.every === val,
      onchange: () => { st.every = val; st.plan = null; ctx.rerender(); },
    }), h('span', {}, label));
  const dowRow = h('div', { class: 'dow-row' }, DOW_KEYS.map((w, i) => h('label', { class: 'opt' },
    h('input', {
      type: 'checkbox', 'data-test': `dow-${w}`, checked: st.days.includes(w),
      onchange: (e) => { st.days = e.target.checked ? [...st.days, w] : st.days.filter((x) => x !== w); st.plan = null; ctx.rerender(); },
    }), h('span', {}, S.sched.dows[i]))));
  const nameBad = () => (st.name ?? '').length > 0 && !NAME_RE.test(st.name);
  const invalid = () => !(st.dir ?? '').trim() ? o.needDir
    : st.every === 'weekly' && st.days.length === 0 ? o.needWeekly
    : !AT_RE.test(st.at ?? '') ? o.needAt
    : !(Number(st.full_every) >= 1) || !(Number(st.keep_chains) >= 1) ? o.needNum
    : nameBad() ? o.nameBad : null;
  const frame = wizFrame(ctx, o.steps, 0, {
    title: o.title, why: o.why,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'plan-lbl' }, o.dirLabel), dirIn,
      h('div', { class: 'pos-now' }, o.dirHint),
      h('div', { class: 'plan-lbl' }, o.everyLabel),
      h('div', { class: 'pos-row' }, everyToggle(o.everyDaily, 'daily'), everyToggle(o.everyWeekly, 'weekly')),
      st.every === 'weekly' ? dowRow : null,
      h('div', { class: 'plan-lbl' }, o.atLabel), atIn,
      h('div', { class: 'plan-lbl' }, o.feLabel), feIn,
      h('div', { class: 'plan-lbl' }, o.kcLabel), kcIn,
      h('div', { class: 'tgl-list', style: 'margin-top:10px' },
        h('label', { class: 'tgl' },
          h('div', { class: 'tgl-top' },
            h('div', { class: 'tgl-i' }, h('div', { class: 'tgl-t' }, o.compress), h('div', { class: 'tgl-d' }, o.compressDesc)),
            h('div', { class: 'sw' },
              h('input', { type: 'checkbox', 'data-test': 'sched-compress', checked: !!st.compress, onchange: (e) => { st.compress = e.target.checked; st.plan = null; } }),
              h('span', { class: 'sw-p' }))))),
      h('div', { class: 'plan-lbl' }, o.nameLabel), nameIn, nameHint),
    foot: [btn(S.common.back, { ic: 'arrowL', test: 'wiz-back', onclick: () => ctx.go('home') }), nextBtn],
  });
  upd();
  return frame;
}

function schedulePlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = (d?.partitions ?? []).find((q) => q.number === st.partition);
  if (!d || !p) return scheduleOptions(ctx, st);
  const o = S.op.schedule;
  guide.stick(
    guide.section(T('チェックされること', 'What gets checked'), guide.list([
      T('実行ファイルが %ProgramFiles% 配下のインストール済み partmove.exe であること。', 'That the running executable is the installed partmove.exe under %ProgramFiles%.'),
      T('保存先フォルダとその親が SYSTEM/Administrators だけで変更できること。', 'That the destination folder and its parent can only be changed by SYSTEM/Administrators.'),
      T('FAT/exFAT のボリュームは ACL を保持できないため警告になります。', 'A FAT/exFAT volume warns because it cannot hold ACLs.'),
    ]), 'info')
  );
  const opts = () => ({
    dir: (st.dir ?? "").trim() || defaultDir(ctx),
    every: st.every === 'weekly' ? `weekly:${DOW_KEYS.filter((k) => st.days.includes(k)).join(',')}` : 'daily',
    at: st.at,
    full_every: Math.floor(Number(st.full_every)) || 7,
    keep_chains: Math.floor(Number(st.keep_chains)) || 2,
    compress: !!st.compress,
    name: (st.name ?? '').trim() || null,
  });
  return opPlan(ctx, 'schedule', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('schedule/options'),
    summary: (plan) => h('div', {},
      kv(o.nameLbl, plan.name),
      kv(o.taskLbl, codeEl(plan.task)),
      kv(S.sched.dirLbl, codeEl(plan.dir)),
      kv(o.everyLbl, everyText(plan.every, plan.at)),
      kv(S.sched.keepLbl, S.sched.retain(plan.full_every ?? '—', plan.keep_chains ?? '—'), plan.compress ? [' · ', chip(S.bk.imgComp)] : ''),
      plan.next_run ? kv(o.nextLbl, plan.next_run) : null,
      plan.definition ? kv(o.defLbl, codeEl(plan.definition)) : null,
      plan.dest_volume ? h('div', { class: 'sched-vol' }, `${o.volLbl}: ${plan.dest_volume}`) : null),
    cmd: 'plan_schedule_add', args: () => ({ disk: st.disk, partition: st.partition, opts: opts() }),
    runCmd: 'run_schedule_add', runArgs: () => ({ disk: st.disk, partition: st.partition, opts: opts() }),
    runDesc: () => `partmove schedule add ${st.disk} ${st.partition}`,
  });
}
