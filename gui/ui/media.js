// WinPE ブートメディア (partmove media): destination -> options -> plan ->
// run -> done. partmove never formats — the destination is a FAT32 volume the
// user prepared, an empty folder, or an .iso built via the ADK's oscdimg.
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { fmtBytes } from './fmt.js';
import * as guide from './guide.js';
import { h, btn, callout, toggleCard } from './components.js';
import { invoke } from './backend.js';
import { wizFrame, wizNav, askConfirm } from './wizards.js';
import { checkRows } from './alloc.js';

export function mediaScreen(ctx) {
  const st = ctx.state.media ??= {
    kind: 'volume', letter: null, path: '', overwrite: false,
    plan: null, planErr: null, oscdimg: undefined,
  };
  const sub = ctx.route.split('/')[1] ?? 'dest';
  const body = { dest: mediaDest, options: mediaOptions, plan: mediaPlan }[sub]?.(ctx, st);
  return body ?? mediaDest(ctx, st);
}

// every mounted volume across the disks, for the FAT32 picker
function volumes(ctx) {
  const out = [];
  for (const d of ctx.state.disks ?? []) {
    for (const p of d.partitions ?? []) {
      for (const letter of p.volume?.letters ?? []) out.push({ d, p, letter });
    }
  }
  return out;
}

// mirror of the CLI's volume refusals; the plan stays the authority
function volWhy(v) {
  if (v.d.system) return S.op.media.sysDiskVol;
  if (v.p.volume?.fs !== 'FAT32') return S.op.media.noFat32;
  return null;
}

function destArg(st) {
  if (st.kind === 'dir') return { kind: 'dir', dir: st.path.trim() };
  if (st.kind === 'iso') return { kind: 'iso', file: st.path.trim() };
  return { kind: 'volume', letter: st.letter };
}

function destReady(st) {
  if (st.kind === 'volume') return st.letter != null;
  return st.path.trim().length > 0;
}

function mediaDest(ctx, st) {
  const o = S.op.media;
  guide.stick(
    guide.section(T('ブートメディアとは', 'What is boot media?'), T('Windows が起動しなくても使える rescue 環境です。回復パーティションが壊れたとき、起動時実行の途中で止まったときにここから partmove / ssdclone を実行できます。', 'A rescue environment that works even when Windows does not start. If the recovery partition is broken or a boot-time run stopped halfway, you can run partmove / ssdclone from it.'), 'boot') +
    guide.section(T('保存先について', 'About the destination'), guide.list([
      T('partmove はフォーマットしません — FAT32 の USB メモリは自分で用意してください。', 'partmove does not format anything — prepare a FAT32 USB drive yourself.'),
      T('システムディスク上のボリューム (ESP など) は選べません。', 'Volumes on the system disk (such as the ESP) cannot be chosen.'),
      T('.iso は CD イメージです。USB メモリへ書くにはフォルダまたは FAT32 ボリュームを選んでください。', 'An .iso is a CD image. To write to a USB drive, choose a folder or a FAT32 volume.'),
    ]), 'info')
  );

  // the .iso choice depends on the ADK's oscdimg.exe, which only a plan
  // reports: one dry-run probe against a scratch .iso path on the system
  // volume tells us whether the ADK is there (plan.oscdimg is null when not)
  if (st.oscdimg === undefined && !st._probing) {
    st._probing = true;
    invoke('plan_media', { dest: { kind: 'iso', file: 'C:\\disk-manage.iso' }, overwrite: false })
      .then((p) => { st.oscdimg = p.oscdimg ?? null; st._probing = false; ctx.rerender(); })
      .catch(() => { st.oscdimg = null; st._probing = false; ctx.rerender(); });
  }

  const kindCard = (kind, title, desc, disabled, reason) =>
    h('div', {
      class: `tgl ${st.kind === kind ? 'on' : ''} ${disabled ? 'dim' : ''}`,
      role: 'button', tabindex: '0', 'data-test': `media-kind-${kind}`,
      onclick: disabled ? null : () => { st.kind = kind; st.plan = null; st.planErr = null; ctx.rerender(); },
      onkeydown: disabled ? null : (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); st.kind = kind; st.plan = null; ctx.rerender(); } },
    },
      h('div', { class: 'tgl-top' },
        h('div', { class: 'tgl-i' },
          h('div', { class: 'tgl-t' }, title),
          h('div', { class: 'tgl-d' }, desc, disabled && reason ? h('div', {}, reason) : null))));

  const volRows = st.kind === 'volume' ? h('div', { class: 'dcard-list' },
    volumes(ctx).map((v) => {
      const why = volWhy(v);
      const sel = st.letter === v.letter;
      return h('div', {
        class: `dcard ${sel ? 'sel' : ''} ${why ? 'dim' : ''}`,
        'data-test': `media-vol-${v.letter[0]}`,
        role: 'button', tabindex: '0',
        title: why ?? '',
        onclick: why ? null : () => { st.letter = v.letter; st.plan = null; st.planErr = null; ctx.rerender(); },
        onkeydown: why ? null : (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); st.letter = v.letter; st.plan = null; ctx.rerender(); } },
      },
        h('div', { class: 'dc-title' },
          h('span', { class: 'radio' }),
          h('span', { class: 'dc-n' }, v.letter),
          h('span', { class: 'dc-model' }, `${v.p.volume?.label ?? ''} ${v.p.volume?.fs ?? ''} — ${fmtBytes(v.p.length)} (${fmtBytes(v.p.volume?.free ?? 0)} ${S.common.free})`)),
        h('div', { class: 'dc-meta' }, T(`ディスク ${v.d.number} — ${v.d.model}`, `Disk ${v.d.number} — ${v.d.model}`), why ? h('span', { class: 'dc-why' }, why) : null));
    })) : null;

  const pathInput = st.kind !== 'volume' ? h('div', { class: 'pos-row' },
    h('input', {
      class: 'pos-input', style: 'width:100%;max-width:520px', type: 'text',
      placeholder: o.destPathPh(st.kind), value: st.path, 'data-test': 'media-path',
      oninput: (e) => { st.path = e.target.value; st.plan = null; st.planErr = null; },
    })) : null;

  const kinds = h('div', { class: 'tgl-list' },
    kindCard('volume', o.destVolume, o.destVolumeWhy, false),
    kindCard('dir', o.destDir, o.destDirWhy, false),
    kindCard('iso', o.destIso, st.oscdimg ? o.destIsoWhy : o.destIsoNone,
      st.oscdimg !== undefined && !st.oscdimg,
      st.oscdimg !== undefined && !st.oscdimg ? o.destIsoNone : null));

  return wizFrame(ctx, o.steps, 0, {
    title: o.destTitle, why: o.destWhy,
    content: h('div', {},
      kinds,
      st.kind === 'volume' && !volumes(ctx).length ? callout('warn', 'warn', o.noVolume) : null,
      volRows, pathInput),
    foot: wizNav(ctx, {
      next: () => ctx.go('media/options'),
      nextDisabled: !destReady(st),
      nextTitle: st.kind === 'volume' ? T('保存先のボリュームを選んでください', 'Choose the destination volume') : T('パスを入力してください', 'Enter a path'),
    }),
  });
}

function existingRefusal(plan) {
  return plan?.blocked && /already|既に/.test(plan.blocked);
}

function mediaOptions(ctx, st) {
  const o = S.op.media;
  guide.stick(guide.section(T('上書きについて', 'About overwriting'), T('保存先に前回作ったメディアファイルが残っているときだけ必要です。計画で「すでにあります」と言われたらここでオンにしてください。', 'Needed only when media files from an earlier run are still at the destination. Turn it on here if the plan says they already exist.'), 'info'));
  const canOverwrite = existingRefusal(st.plan);
  return wizFrame(ctx, o.steps, 1, {
    title: o.optTitle, why: o.optWhy,
    content: h('div', { class: 'tgl-list' },
      toggleCard({
        title: o.overwrite, desc: o.overwriteDesc, flag: 'overwrite',
        checked: !!st.overwrite, disabled: !canOverwrite,
        reason: canOverwrite ? null : T('計画で「すでにあります」と言われたときだけ選べます', 'Available only when the plan says the files already exist'),
        onchange: (v) => { st.overwrite = v; st.plan = null; st.planErr = null; ctx.rerender(); },
      })),
    foot: wizNav(ctx, {
      back: () => ctx.go('media/dest'),
      next: () => ctx.go('media/plan'),
    }),
  });
}

// refusal text -> the fix text shown next to the failed check row
function mediaFix(blocked) {
  const m = S.op.media;
  const b = blocked ?? '';
  if (/FAT32/i.test(b)) return m.fixFat32;
  if (/Windows runs from|system/i.test(b)) return m.fixSysDisk;
  if (/free space/i.test(b)) return m.fixSpace;
  if (/already|use --overwrite/i.test(b)) return m.fixExists;
  if (/not empty|empty or new/i.test(b)) return m.fixDir;
  if (/oscdimg|ADK/i.test(b)) return m.fixOscdimg;
  if (/elevated|administrator|権限/i.test(b)) return m.fixElevated;
  return null;
}

function mediaPlan(ctx, st) {
  const o = S.op.media;
  guide.stick(
    guide.section(T('計画の見方', 'Reading the plan'), guide.list([
      T('書き込むファイルとサイズ、保存先の空きを確認してください。', 'Check the files to be written, their sizes and the free space at the destination.'),
      T('「実行する」を押すと、確認のあと実際に書き込みます。', '"Run" writes them after a confirmation.'),
    ]), 'info')
  );
  const body = h('div', {}, h('div', { class: 'loading-line' }, icon('spinner', 18, 'spin'), S.common.loading));
  const foot = h('div', { class: 'wiz-foot' });
  const planKey = JSON.stringify(destArg(st)) + `:${st.overwrite ? 1 : 0}`;

  const startRun = () => {
    ctx.beginRun('media', `partmove media → ${st.plan?.target ?? ''}`);
    ctx.go('media/run');
    invoke('run_media', { dest: destArg(st), overwrite: st.overwrite }).catch((e) => ctx.runError(String(e)));
  };

  const render = () => {
    if (st.planErr) {
      body.replaceChildren(
        callout('danger', 'error', S.errors.loadFailed, st.planErr),
        h('div', { class: 'mt' }, btn(S.common.back, { ic: 'arrowL', onclick: () => ctx.go('media/dest') })));
      foot.replaceChildren();
      return;
    }
    const plan = st.plan;
    if (!plan) return;
    const rows = (plan.files ?? []).map((f) => h('tr', {},
      h('td', { class: 'mono' }, `\\${f.path}`),
      h('td', { class: 'c-num' }, f.bytes ? fmtBytes(f.bytes) : '—'),
      h('td', { style: 'color:var(--ink-3);font-size:12px' }, f.src)));
    const checks = plan.blocked
      ? [{ id: 'media-dest', status: 'fail', name: T('保存先', 'Destination'), detail: plan.blocked, fix: mediaFix(plan.blocked) }]
      : [];
    const ok = !plan.blocked;
    // replaceChildren would print a null child as "null": h() drops them
    body.replaceChildren(h('div', {},
      h('div', { class: 'j-grid' },
        jrow(o.planSource, `${plan.wim_source} (${fmtBytes(plan.wim_bytes ?? 0)})`),
        jrow(T('保存先', 'Destination'), plan.target),
        plan.iso ? jrow(o.planIso, plan.iso) : null,
        plan.iso ? jrow(o.planOscdimg, plan.oscdimg ?? o.oscdimgMissing) : null,
        jrow(o.planTotal, fmtBytes(plan.bytes ?? 0)),
        jrow(o.planFree, fmtBytes(plan.free ?? 0))),
      h('div', { class: 'plan-lbl' }, o.planFiles),
      h('table', { class: 'ptable mfiles' },
        h('thead', {}, h('tr', {}, h('th', {}, T('パス', 'Path')), h('th', {}, T('サイズ', 'Size')), h('th', {}, T('元', 'Source')))),
        h('tbody', {}, rows)),
      checks.length ? h('div', { class: 'plan-lbl' }, T('実行前のチェック', 'Pre-run checks')) : null,
      checks.length ? h('div', { class: 'ck-list' }, checkRows(ctx, checks, () => { st.plan = null; st.planKey = null; ctx.rerender(); })) : null,
      ok ? callout('safe', 'shield', S.alloc.chkOkAll)
         : callout('danger', 'error', S.alloc.blockedTitle, S.alloc.blockedBody),
      existingRefusal(plan) && !st.overwrite
        ? h('div', { class: 'mt' }, btn(T('オプションで --overwrite をオンにする', 'Turn on --overwrite in the options'), { ic: 'arrowL', onclick: () => ctx.go('media/options') }))
        : null));
    const gate = plan.target_disk ?? { number: -1, model: '', serial: '', size: 0, bus: '' };
    foot.replaceChildren(...wizNav(ctx, {
      back: () => ctx.go('media/options'),
      nextLabel: T('確認へ進む', 'Continue to confirmation'),
      next: () => askConfirm(ctx, gate, o.confirm, startRun),
      nextDisabled: !ok,
      nextTitle: ok ? '' : T('赤い項目を直してから進んでください', 'Fix the red items before continuing'),
    }));
  };

  if (st.planKey !== planKey) {
    st.planKey = planKey; st.plan = null; st.planErr = null;
    invoke('plan_media', { dest: destArg(st), overwrite: st.overwrite })
      .then((plan) => { if (st.planKey === planKey) { st.plan = plan; render(); } })
      .catch((e) => { if (st.planKey === planKey) { st.planErr = String(e); render(); } });
  } else if (st.plan || st.planErr) {
    render();
  }
  return wizFrame(ctx, o.steps, 2, {
    title: o.planTitle, why: o.planWhy,
    content: body, foot,
  });
}

function jrow(k, v) {
  return h('div', { class: 'jrow' }, h('div', { class: 'j-k' }, k), h('div', { class: 'j-v mono' }, v));
}
