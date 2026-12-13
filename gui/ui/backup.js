// Backup / restore wizards (#85). `partmove backup` writes one partition's used
// blocks to a .pmimg image — a full image, or an incremental that stores only
// the blocks that changed against an earlier image. `partmove restore` resolves
// the image's chain (every member verified before a byte is written) and lands
// it as a new partition or over an existing one. `image-info` shows and
// verifies the chain on its own. Same plan -> checks -> typed confirm -> run ->
// done flow as ops.js; the CLI's checks stay authoritative.
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes } from './fmt.js';
import * as guide from './guide.js';
import { h, chip, btn, callout, diskBar, partTable, radioDiskCard, segmentsOf } from './components.js';
import { invoke } from './backend.js';
import { wizFrame, wizNav, runScreen, doneScreen } from './wizards.js';
import { opPlan, partLine, disk } from './ops.js';

const part = (d, n) => (d?.partitions ?? []).find((p) => p.number === n);
const ntfsData = (p) => p.kind === 'basic' && p.volume?.fs === 'NTFS';

// the GUI mirrors only certain refusals — the CLI decides
export function backupWhy(d, p) {
  if (p.kind === 'moving') return S.home.noMoving;
  if (!ntfsData(p)) return S.bk.noNtfs;
  if (p.bitlocker) return S.home.noBitlockerOp;
  return null;
}

const kv = (k, v) => h('div', { class: 'pos-now' }, h('b', {}, k), ' ', v);
const pathInput = (val, ph, test, onIn) => {
  const el = h('input', { class: 'pos-input', style: 'width:100%;max-width:520px', type: 'text', value: val ?? '', placeholder: ph, 'data-test': test });
  el.addEventListener('input', () => onIn(el.value));
  return el;
};
const toggle = (on, label, desc, test, onCh) => h('label', { class: `sm-dir${on ? ' on' : ''}`, 'data-test': test },
  h('input', { type: 'checkbox', checked: on, onchange: (e) => onCh(e.target.checked) }),
  h('span', {}, label, desc ? h('span', { class: 'sm-why' }, ` — ${desc}`) : null));

// ---------- image-info document rendering (shared by restore + verify) -------

function imgDoc(doc) {
  const chain = doc.chain ?? [];
  return h('div', {},
    callout('safe', 'shield',
      doc.kind === 'incremental' ? S.bk.imgIncr(chain.length) : S.bk.imgFull,
      `${S.bk.imgFs(doc.type_name, fmtBytes(doc.part_length), doc.sector_size)}${doc.compressed ? ` · ${S.bk.imgComp}` : ''}${doc.verified ? ` · ${S.bk.imgSha(doc.sha256)}` : ''}`),
    chain.length > 1 ? h('div', {},
      h('div', { class: 'plan-lbl' }, S.bk.chainTitle),
      h('table', { class: 'sm-why-list', 'data-test': 'img-chain' }, chain.map((m, i) => h('tr', {},
        h('td', {}, `${i + 1}.`),
        h('td', {}, h('span', { class: 'mono' }, m.file?.split(/[\\/]/).pop() ?? m.file)),
        h('td', {}, chip(m.kind === 'incremental' ? S.bk.kindIncr : S.bk.kindFull, m.kind === 'incremental' ? 'warn' : undefined)),
        h('td', {}, fmtBytes(m.file_len ?? 0)),
        m.used_blocks != null ? h('td', {}, S.bk.blocksUsed(m.used_blocks, m.num_blocks)) : null,
        h('td', {}, m.verified ? chip(S.bk.verified, 'safe') : null))))) : null);
}

// ============================ backup ========================================

export function backupScreen(ctx) {
  const st = ctx.state.backup;
  const sub = ctx.route.split('/')[1] ?? 'options';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return backupPlan(ctx, st);
  return backupOptions(ctx, st);
}

function backupOptions(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return h('div');
  const o = S.op.backup;
  guide.stick(
    guide.section(T('バックアップとは', 'About backups'), T('パーティションの使用中ブロックを、1 つのイメージファイル (.pmimg) に書き出します。ファイルを個別にコピーするのではなく、ボリュームをまるごと保存します。', 'Writes a partition\'s used blocks to one image file (.pmimg). The whole volume is saved, not individual files.'), 'backup') +
    guide.section(T('全量と増分', 'Full and incremental'), guide.list([
      T('全量イメージはその時点のすべての使用中ブロックを保存します。', 'A full image stores every used block at that point.'),
      T('増分イメージは、基準 (ベース) イメージから変わったブロックだけを保存します。ベースと同じパーティションからしか取れません。', 'An incremental stores only the blocks that changed against the base image. It can only be taken from the same partition as the base.'),
      T('増分からの復元にはベースを含むチェーンの全ファイルがそろっている必要があります。', 'Restoring an incremental needs every file of the chain back to the full image.'),
    ]), 'info'));
  st.incremental ??= false;
  st.compress ??= false;
  const ok = () => (st.to ?? '').trim() && !(st.incremental && !(st.base ?? '').trim());
  const nextBtn = btn(S.common.next, {
    kind: 'primary', ic: 'arrowR', test: 'wiz-next', onclick: () => ctx.go('backup/plan'),
    disabled: !ok(), title: ok() ? '' : o.needPath,
  });
  const upd = () => { nextBtn.disabled = !ok(); nextBtn.title = ok() ? '' : o.needPath; };
  return wizFrame(ctx, o.steps, 0, {
    title: o.optTitle, why: o.optWhy,
    content: h('div', {},
      partLine(d, p),
      h('div', { class: 'plan-lbl' }, o.toLabel),
      pathInput(st.to, o.toPh, 'backup-to', (v) => { st.to = v; st.plan = null; st.planErr = null; upd(); }),
      h('div', { class: 'plan-lbl' }, o.kindLabel),
      toggle(!st.incremental, o.kindFull, o.kindFullDesc, 'backup-full', (on) => { st.incremental = !on; st.plan = null; ctx.rerender(); }),
      toggle(st.incremental, o.kindIncr, o.kindIncrDesc, 'backup-incr', (on) => { st.incremental = on; st.plan = null; ctx.rerender(); }),
      st.incremental ? h('div', {},
        h('div', { class: 'plan-lbl' }, o.baseLabel),
        pathInput(st.base, o.basePh, 'backup-base', (v) => { st.base = v; st.plan = null; st.planErr = null; upd(); })) : null,
      h('div', { class: 'plan-lbl' }, o.optLabel),
      toggle(st.compress, o.compress, o.compressDesc, 'backup-compress', (on) => { st.compress = on; st.plan = null; })),
    foot: [btn(S.common.back, { ic: 'arrowL', test: 'wiz-back', onclick: () => ctx.go('home') }), nextBtn],
  });
}

function backupPlan(ctx, st) {
  const d = disk(ctx, st.disk);
  const p = part(d, st.partition);
  if (!d || !p) return backupOptions(ctx, st);
  const o = S.op.backup;
  const opts = () => ({ to: st.to.trim(), base: st.incremental ? st.base.trim() : null, compress: st.compress });
  const args = () => ({ disk: st.disk, partition: st.partition, opts: opts(), allowSystem: d?.system === true });
  return opPlan(ctx, 'backup', {
    title: o.planTitle, stepIdx: 1, disk: d,
    back: () => ctx.go('backup/options'),
    summary: (plan) => h('div', {},
      partLine(d, p, T(' — 保存する側', ' — what is saved')),
      kv(o.fileLbl, h('span', { class: 'mono' }, plan.file)),
      plan.base ? kv(o.baseLbl, h('span', { class: 'mono' }, plan.base)) : null,
      kv(o.sizeLbl, `${fmtBytes(plan.used_bytes ?? 0)}${S.bk.of(plan.est_bytes != null ? ` / ~${fmtBytes(plan.est_bytes)}` : '')}`),
      plan.compress ? kv(o.compLbl, S.bk.imgComp) : null,
      plan.method ? kv(o.methodLbl, plan.method) : null,
      (plan.left_out ?? []).length ? callout('warn', 'warn', o.leftOut(plan.left_out.length)) : null),
    cmd: 'plan_backup', args, runCmd: 'run_backup', runArgs: args,
    runDesc: () => `partmove backup ${st.disk} ${st.partition} --to "${st.to.trim()}"${st.incremental ? ` --base "${st.base.trim()}"` : ''}${st.compress ? ' --compress' : ''}`,
  });
}

// ============================ restore =======================================

export function restoreScreen(ctx) {
  const st = ctx.state.restore;
  const sub = ctx.route.split('/')[1] ?? 'image';
  if (sub === 'run') return runScreen(ctx);
  if (sub === 'done') return doneScreen(ctx);
  if (sub === 'plan') return restorePlan(ctx, st);
  if (sub === 'target') return restoreTarget(ctx, st);
  return restoreImage(ctx, st);
}

function restoreGuide() {
  guide.stick(
    guide.section(T('イメージからの復元とは', 'About restoring an image'), T('バックアップしたイメージ (.pmimg) を、新しいパーティションとして空き領域へ、または既存のパーティションへ上書きで戻します。', 'Writes a saved image (.pmimg) back — as a new partition in free space, or over an existing partition.'), 'backup') +
    guide.section(T('チェーンと検証', 'Chains and verification'), guide.list([
      T('増分イメージは、さかのぼって全量イメージまでのチェーンをたどります。記録されたベース名を同じフォルダから探します。', 'An incremental walks its chain back to a full image, looking up the recorded base names in the same folder.'),
      T('書き込み前にチェーン全ファイルのハッシュとつながりを検証します。1 つでも壊れていれば何も書きません。', 'Before writing, every chain file\'s hash and links are verified. If even one is broken, nothing is written.'),
      T('「検証する」だけでも実行できます — イメージが読めるか、今のうちに確かめておけます。', '"Verify" can run on its own — check now that the image can still be read.'),
    ]), 'shield'));
}

function restoreImage(ctx, st) {
  restoreGuide();
  const o = S.op.restore;
  st.verify ??= true;
  const key = `${st.image ?? ''}:${st.base ?? ''}:${st.verify}`;
  const load = (verify) => {
    st.info = null; st.infoErr = null; st.infoKey = key;
    invoke('image_info', { image: st.image.trim(), verify, base: st.base?.trim() || null })
      .then((doc) => { if (st.infoKey === key) { st.info = doc; st.verify = verify; ctx.rerender(); } })
      .catch((e) => { if (st.infoKey === key) { st.infoErr = String(e); st.info = null; ctx.rerender(); } });
    ctx.rerender();
  };
  const loaded = st.info && st.infoKey === key;
  const readBtn = btn(o.readBtn, { ic: 'folder', test: 'img-read', disabled: !(st.image ?? '').trim(), onclick: () => load(false) });
  const verBtn = btn(o.verifyBtn, { ic: 'check', kind: 'primary', test: 'img-verify', disabled: !(st.image ?? '').trim(), onclick: () => load(true) });
  const upd = () => { const off = !(st.image ?? '').trim(); readBtn.disabled = off; verBtn.disabled = off; };
  return wizFrame(ctx, o.steps, 0, {
    title: o.imgTitle, why: o.imgWhy,
    content: h('div', {},
      h('div', { class: 'plan-lbl' }, o.imgLabel),
      pathInput(st.image, o.imgPh, 'restore-image', (v) => { st.image = v; st.info = null; st.plan = null; upd(); }),
      h('div', { class: 'plan-lbl' }, o.baseLabel),
      pathInput(st.base, o.basePh, 'restore-base', (v) => { st.base = v; st.info = null; st.plan = null; }),
      h('div', { class: 'mt' }, readBtn, verBtn),
      st.infoErr ? callout('danger', 'error', S.errors.loadFailed, st.infoErr) : null,
      st.infoKey === key && !st.info && !st.infoErr ? h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading) : null,
      loaded ? imgDoc(st.info) : null),
    foot: wizNav(ctx, {
      back: () => ctx.go('home'),
      next: () => ctx.go('restore/target'),
      nextDisabled: !loaded, nextTitle: loaded ? '' : o.needImg,
    }),
  });
}

// restore --part may land only on a partition that can hold the image
function partWhy(st, d, p) {
  if (p.kind === 'moving') return S.home.noMoving;
  if (p.kind !== 'basic') return S.bk.noKindPart;
  if ((st.info?.part_length ?? 0) > p.length) return S.bk.tooSmall(fmtBytes(st.info?.part_length ?? 0));
  return null;
}

function restoreTarget(ctx, st) {
  if (!st.info) return restoreImage(ctx, st);
  const o = S.op.restore;
  restoreGuide();
  st.mode ??= 'new';
  const need = st.info.part_length;
  let content;
  if (st.mode === 'part') {
    const cards = (ctx.state.disks ?? []).map((d) => {
      const usable = !d.error && d.style === 'gpt' && (d.partitions ?? []).some((p) => !partWhy(st, d, p));
      return radioDiskCard(d, {
        checked: st.disk === d.number,
        disabled: !usable, reason: usable ? null : (d.error ? d.error : o.noDisk),
        onclick: () => { st.disk = d.number; st.partition = (d.partitions ?? []).find((p) => !partWhy(st, d, p))?.number ?? null; st.plan = null; ctx.rerender(); },
        extra: (d.partitions ?? []).length ? diskBar(d, {}) : null,
      });
    });
    const d = disk(ctx, st.disk);
    content = h('div', {}, h('div', { class: 'dcard-list' }, cards),
      d ? partTable(d, {
        selected: st.partition, movable: (p) => !partWhy(st, d, p),
        onPick: (p) => { if (!partWhy(st, d, p)) { st.partition = p.number; st.plan = null; ctx.rerender(); } },
      }) : null,
      d ? h('ul', { class: 'sm-why-list' },
        (d.partitions ?? []).map((p) => [p, partWhy(st, d, p)]).filter(([, w]) => w)
          .map(([p, w]) => h('li', {}, `#${p.number} ${p.volume?.letters?.[0] ?? S.kind[p.kind] ?? p.type_name}: ${w}`))) : null,
      callout('warn', 'warn', o.partWarn));
  } else {
    const cards = (ctx.state.disks ?? []).map((d) => {
      const biggest = segmentsOf(d).filter((s) => s.kind === 'free').reduce((a, s) => Math.max(a, s.length), 0);
      const usable = !d.error && d.style === 'gpt' && biggest >= need;
      return radioDiskCard(d, {
        checked: st.disk === d.number,
        disabled: !usable, reason: usable ? null : (d.error ? d.error : S.home.noFree),
        onclick: () => { st.disk = d.number; st.size = null; st.plan = null; ctx.rerender(); },
        extra: (d.partitions ?? []).length ? diskBar(d, {}) : null,
      });
    });
    content = h('div', {}, h('div', { class: 'dcard-list' }, cards));
  }
  const d = disk(ctx, st.disk);
  const nextOk = st.mode === 'part' ? st.partition != null : st.disk != null;
  return wizFrame(ctx, o.steps, 1, {
    title: o.tgtTitle, why: o.tgtWhy(fmtBytes(need)),
    content: h('div', {},
      h('div', { class: 'pos-now' }, h('span', { class: 'mono' }, st.image?.split(/[\\/]/).pop()), ' — ', st.info.kind === 'incremental' ? S.bk.kindIncr : S.bk.kindFull),
      toggle(st.mode === 'new', o.modeNew, o.modeNewDesc, 'restore-new', () => { st.mode = 'new'; st.plan = null; ctx.rerender(); }),
      toggle(st.mode === 'part', o.modePart, o.modePartDesc, 'restore-part', () => { st.mode = 'part'; st.plan = null; ctx.rerender(); }),
      content,
      st.mode === 'new' && d ? h('div', {},
        h('div', { class: 'plan-lbl' }, o.sizeLbl(fmtBytes(need))),
        (() => {
          const el = h('input', { class: 'pos-input', type: 'number', min: Math.ceil(need / (1 << 20)), step: 1, 'data-test': 'restore-size', placeholder: o.sizePh, value: st.size != null ? Math.floor(st.size / (1 << 20)) : '' });
          el.addEventListener('input', () => { st.size = el.value === '' ? null : Number(el.value) * (1 << 20); st.plan = null; });
          return el;
        })()) : null,
      st.mode === 'new' ? toggle(st.keepGuids, o.keepGuids, o.keepGuidsDesc, 'restore-keepguids', (on) => { st.keepGuids = on; st.plan = null; }) : null),
    foot: wizNav(ctx, {
      back: () => ctx.go('restore/image'),
      next: () => ctx.go('restore/plan'),
      nextDisabled: !nextOk, nextTitle: nextOk ? '' : o.needTgt,
    }),
  });
}

function restorePlan(ctx, st) {
  const d = disk(ctx, st.disk);
  if (!st.info || !d) return restoreImage(ctx, st);
  const o = S.op.restore;
  const p = st.mode === 'part' ? part(d, st.partition) : null;
  if (st.mode === 'part' && !p) return restoreTarget(ctx, st);
  const opts = () => ({
    image: st.image.trim(), partition: st.mode === 'part' ? st.partition : null,
    size: st.mode === 'new' ? st.size : null, base: st.base?.trim() || null,
    keepGuids: st.mode === 'new' && !!st.keepGuids,
  });
  const args = () => ({ image: st.image.trim(), disk: st.disk, opts: opts(), allowSystem: d?.system === true });
  const runArgs = () => ({ ...args(), expected: st.plan?.target });
  return opPlan(ctx, 'restore', {
    title: o.planTitle, stepIdx: 2, disk: d,
    back: () => ctx.go('restore/target'),
    summary: (plan) => h('div', {},
      kv(o.imgLbl, h('span', { class: 'mono' }, plan.file)),
      kv(o.whatLbl, plan.incremental ? S.bk.kindIncr : S.bk.kindFull),
      kv(o.tgtLbl, plan.mode === 'part'
        ? T(`ディスク ${plan.disk} パーティション #${plan.partition} (${fmtBytes(plan.length)})`, `Disk ${plan.disk} partition #${plan.partition} (${fmtBytes(plan.length)})`)
        : T(`ディスク ${plan.disk} の空き領域 (${fmtBytes(plan.length)})`, `Free space on disk ${plan.disk} (${fmtBytes(plan.length)})`)),
      plan.keep_guids ? kv(o.guidLbl, o.keepGuids) : null,
      plan.grow_fs ? kv(o.growLbl, fmtBytes(plan.length)) : null,
      plan.mode === 'part' ? callout('danger', 'warn', o.overwriteWarn) : null),
    cmd: 'plan_restore', args, runCmd: 'run_restore', runArgs,
    runDesc: () => `partmove restore "${st.image.trim()}" ${st.disk} ${st.mode === 'part' ? `--part ${st.partition}` : '--new'}`,
  });
}
