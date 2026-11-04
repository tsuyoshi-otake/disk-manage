// 起動時実行 (PreOS): the home banner driven by `preos --status`, the cancel /
// rearm actions behind their confirmations, and the restart choice shared by
// the banner and the move wizard's queued screen. Every action re-reads the
// status afterwards — the CLI's doc stays the one source of truth.
import { S, T } from './strings.js';
import { icon } from './icons.js';
import { h, btn, callout, simpleDialog } from './components.js';
import { invoke, isMock } from './backend.js';

// The banner and the queued screen surface a status failure the same way the
// rest of the app surfaces CLI errors: a callout with the message.
export function preosError(ctx, e) {
  ctx.state.preosErr = String(e);
  ctx.rerender();
}

export function restatus(ctx) {
  return invoke('preos_status')
    .then((s) => { ctx.state.preos = s; ctx.state.preosErr = null; ctx.rerender(); })
    .catch((e) => preosError(ctx, e));
}

// The restart choice: an explicit confirmation, then shutdown.exe schedules
// the reboot; a second dialog offers cancelling it while the delay runs.
// The mock backend never restarts — it just reports the delay back.
export function askReboot(ctx) {
  simpleDialog({
    title: S.preos.rebootTitle, ic: 'power', body: S.preos.rebootBody, warn: S.preos.rebootWarn,
    okLabel: S.preos.rebootNow, okKind: 'danger',
    onOk: () => invoke('reboot_preos')
      .then((secs) => rebootScheduled(ctx, secs))
      .catch((e) => preosError(ctx, e)),
  });
}

function rebootScheduled(ctx, secs) {
  const body = isMock ? S.preos.mockReboot : S.preos.rebootDone(secs);
  const overlay = h('div', { class: 'overlay' },
    h('div', { class: 'dialog', role: 'dialog', 'data-test': 'reboot-dialog' },
      h('div', { class: 'dlg-t' }, icon('power', 18), S.preos.rebootTitle),
      h('p', { class: 'dlg-p' }, body),
      h('div', { class: 'dlg-b' },
        btn(S.preos.dismiss, { onclick: close, test: 'dlg-ok' }),
        isMock ? null : btn(S.preos.rebootCancel, {
          kind: 'danger-ghost', test: 'dlg-cancel-reboot',
          onclick: () => invoke('cancel_reboot')
            .then(() => { close(); scheduledMsg(ctx, S.preos.rebootCanceled); })
            .catch((e) => { close(); preosError(ctx, e); }),
        }))));
  function close() { overlay.remove(); }
  overlay.addEventListener('mousedown', (e) => { if (e.target === overlay) close(); });
  document.body.append(overlay);
}

function scheduledMsg(ctx, text) {
  simpleDialog({ title: S.preos.rebootTitle, ic: 'info', body: text, okLabel: S.common.close, onOk: () => {} });
}

// Never offered while a move is half done (interrupted, or failed with a
// journal): the CLI refuses that too — the journal is the only record of where
// the copy stands (spec/PreOS.tla NoOrphanMove). Re-arming is the way out.
export function askCancel(ctx) {
  simpleDialog({
    title: S.preos.cancelTitle, ic: 'warn',
    body: S.preos.cancelBody,
    okLabel: S.preos.cancelBtn, okKind: 'danger',
    onOk: () => invoke('preos_cancel')
      .then(() => restatus(ctx).then(() => scheduledMsg(ctx, S.preos.cancelDone)))
      .catch((e) => preosError(ctx, e)),
  });
}

export function askRearm(ctx, thenReboot) {
  invoke('preos_rearm')
    .then(() => restatus(ctx).then(() => {
      scheduledMsg(ctx, S.preos.rearmDone);
      if (thenReboot) askReboot(ctx);
    }))
    .catch((e) => preosError(ctx, e));
}

// The home banner: one card per non-idle status. `done`/`failed` are shown
// once — dismissing marks the (status, result-time) pair as seen so a later
// refresh does not nag about the same finished run again.
export function preosBanner(ctx) {
  const st = ctx.state;
  const s = st.preos;
  if (!s || !s.status || s.status === 'idle') return st.preosErr ? errCard(ctx) : null;
  const sig = `${s.status}:${s.result?.time ?? ''}`;
  if ((s.status === 'done' || s.status === 'failed') && st.preosSeen === sig) return null;
  const dismiss = () => { st.preosSeen = sig; ctx.rerender(); };
  const steps = s.queue?.steps_total ?? s.queue?.steps?.length ?? 0;

  let kind, ic, title, body, actions;
  switch (s.status) {
    case 'queued':
      if (s.armed) {
        kind = 'warn'; ic = 'boot'; title = S.preos.bannerQueuedTitle; body = S.preos.bannerQueuedBody(steps);
        actions = [
          btn(S.preos.cancelBtn, { kind: 'danger-ghost', ic: 'cancel', test: 'preos-cancel', onclick: () => askCancel(ctx) }),
          btn(S.preos.rebootNow, { kind: 'danger', ic: 'power', test: 'preos-reboot', onclick: () => askReboot(ctx) }),
        ];
      } else {
        // the armed boot was spent without a run — after a shut down with
        // fast startup PreOS writes nothing (#99): re-arm, then restart
        kind = 'warn'; ic = 'boot'; title = S.preos.bannerQueuedTitle; body = S.preos.bannerNotArmed;
        actions = [
          btn(S.preos.cancelBtn, { kind: 'danger-ghost', ic: 'cancel', test: 'preos-cancel', onclick: () => askCancel(ctx) }),
          btn(S.preos.rearmBtn, { kind: 'primary', ic: 'resume', test: 'preos-rearm', onclick: () => askRearm(ctx, true) }),
        ];
      }
      break;
    case 'interrupted':
      kind = 'danger'; ic = 'warn'; title = S.preos.bannerInterruptedTitle; body = S.preos.bannerInterruptedBody;
      // no cancel: the half-done move's journal must survive until it finishes
      actions = [
        btn(S.preos.rearmBtn, { kind: 'primary', ic: 'resume', test: 'preos-rearm', onclick: () => askRearm(ctx, true) }),
      ];
      break;
    case 'done': {
      kind = 'ok'; ic = 'check'; title = S.preos.bannerDoneTitle;
      const r = s.result;
      body = r ? `${r.time ?? ''} — ${r.steps_done}/${r.steps_total} ${T('ステップ', 'steps')}${r.message ? ` — ${r.message}` : ''}` : '';
      actions = [btn(S.preos.dismiss, { test: 'preos-dismiss', onclick: dismiss })];
      break;
    }
    case 'failed': {
      kind = 'danger'; ic = 'error'; title = S.preos.bannerFailedTitle;
      const r = s.result;
      body = `${r ? `${r.time ?? ''} — ${r.steps_done}/${r.steps_total} ${T('ステップ', 'steps')} — ` : ''}${r?.message ?? ''} ${s.journal ? S.preos.failedInFlight : S.preos.failedClear} ${S.preos.runlogHint}`;
      // a journal left behind = a move still half done: fix the cause, then
      // re-arm (the CLI drops result.txt) — cancelling is refused. Without one
      // the reservation is only in the way of the next: cancel clears it.
      actions = s.journal
        ? [btn(S.preos.rearmBtn, { kind: 'primary', ic: 'resume', test: 'preos-rearm', onclick: () => askRearm(ctx, true) })]
        : [btn(S.preos.cancelBtn, { kind: 'danger-ghost', ic: 'cancel', test: 'preos-cancel', onclick: () => askCancel(ctx) }),
           btn(S.preos.dismiss, { test: 'preos-dismiss', onclick: dismiss })];
      break;
    }
    case 'missing':
      kind = 'warn'; ic = 'warn'; title = S.preos.bannerQueuedTitle; body = S.preos.bannerMissingBody;
      actions = [btn(S.preos.cancelBtn, { kind: 'danger', ic: 'cancel', test: 'preos-cancel', onclick: () => askCancel(ctx) })];
      break;
    default:
      return null;
  }
  return h('div', { class: `dcard-home preos ${kind}`, 'data-test': `preos-${s.status}` },
    callout(kind, ic, title, body),
    st.preosErr ? callout('danger', 'error', S.preos.statusFailed, st.preosErr) : null,
    h('div', { class: 'j-btns' }, actions));
}

function errCard(ctx) {
  return h('div', { class: 'dcard-home preos danger' },
    callout('danger', 'error', S.preos.statusFailed, ctx.state.preosErr));
}
