// The updater (gui/src/update.rs): a signed manifest names the newest release.
// The installed copy can update itself (「今すぐ更新」: download, verify, run
// setup, close; setup starts the new GUI); any copy can open the release page.
import { T } from './strings.js';
import { h, btn, callout } from './components.js';
import { icon } from './icons.js';
import { invoke } from './backend.js';

const PREF = 'dm-update-check';
// phase: idle | checking | done | error. install: null | confirm | running | launched | stale | error
let st = { phase: 'idle', result: null, error: null, install: null, installError: null, outcome: null };
const listeners = new Set();

export function enabled() {
  try { return localStorage.getItem(PREF) !== 'off'; } catch { return true; }
}
function setEnabled(on) {
  try { localStorage.setItem(PREF, on ? 'on' : 'off'); } catch { /* the choice just will not stick */ }
}
export const state = () => st;
export const onChange = (f) => listeners.add(f);
const notify = () => listeners.forEach((f) => f(st));
const set = (patch) => { st = { ...st, ...patch }; notify(); };

export async function check() {
  if (st.phase === 'checking' || st.install === 'running' || st.install === 'launched') return;
  set({ phase: 'checking', result: null, error: null });
  try {
    set({ phase: 'done', result: await invoke('check_update') });
  } catch (e) {
    set({ phase: 'error', error: String(e) });
  }
}

// once at startup: did the update the previous GUI started take?
export async function loadOutcome() {
  try {
    const o = await invoke('update_outcome');
    if (o) set({ outcome: o });
  } catch { /* nothing to report */ }
}

export const newer = () => st.phase === 'done' && st.result?.newer === true;
export const failedUpdate = () => st.outcome && !st.outcome.ok;

async function install() {
  set({ install: 'running', installError: null });
  try {
    const r = st.result;
    await invoke('install_update', { expectedVersion: r.latest, expectedManifestSha256: r.manifest_sha256 });
    // the backend exits the app a moment later; setup shows its own progress
    set({ install: 'launched' });
  } catch (e) {
    // A later manifest did not match what this confirmation displayed.  Fetch
    // again and make the user explicitly confirm the newly published release.
    if (String(e).includes('UPDATE_CONFIRMATION_STALE')) {
      set({ install: 'stale', installError: T('更新情報が変わったため、もう一度確認してください。', 'Update information changed; please confirm again.') });
      await check();
    } else {
      set({ install: 'error', installError: String(e) });
    }
  }
}

function outcomeEl() {
  const o = st.outcome;
  if (!o) return null;
  if (o.ok) return callout('ok', 'check', T(`v${o.target} に更新しました`, `Updated to v${o.target}`), null);
  return callout('warn', 'warn', T(`v${o.target} への更新は完了しませんでした`, `The update to v${o.target} did not finish`),
    T(`このバージョンのまま動いています。もう一度「今すぐ更新」を試すか、リリースページからインストーラーを入れてください。${o.log ? `ログ: ${o.log}` : ''}`,
      `This version is still the one running. Try "Update now" again, or run the installer from the release page.${o.log ? ` Log: ${o.log}` : ''}`));
}

function statusEl() {
  if (st.install === 'running') {
    return h('div', { class: 'loading-line upd-line', 'data-test': 'upd-installing' }, icon('spinner', 16, 'spin'),
      T('インストーラーをダウンロードして、署名とハッシュを確かめています…', 'Downloading the installer and checking its signature and hash…'));
  }
  if (st.install === 'launched') {
    return callout('info', 'info', T('インストーラーを起動しました', 'The installer has started'),
      T('disk-manage を閉じます。インストールが終わると新しいバージョンが自動で開きます。', 'disk-manage closes now. The new version opens by itself once the installation is done.'));
  }
  if (st.phase === 'checking') {
    return h('div', { class: 'loading-line upd-line' }, icon('spinner', 16, 'spin'), T('新しいバージョンを確認しています…', 'Checking for a newer version…'));
  }
  if (st.phase === 'error') {
    return callout('warn', 'warn', T('新しいバージョンを確認できませんでした', 'Could not check for a newer version'), st.error);
  }
  if (st.phase === 'done' && st.result.newer) {
    const r = st.result;
    const body = r.auto
      ? T('「今すぐ更新」で、ダウンロードからインストールまで行います。実行中の操作・中断した作業・起動時実行の予約があるときは更新できません。',
        '"Update now" downloads and installs it. It is refused while an operation runs, work is interrupted, or a boot-time run is reserved.')
      : r.manual === 'portable'
        ? T('この disk-manage はインストーラーで入れたものではないため、自動では更新できません。リリースページから入手してください。',
          'This copy of disk-manage was not installed with the installer, so it cannot update itself. Get the new version from the release page.')
        : T('このバージョンは手動での更新が必要です。リリースページからインストーラーをダウンロードして実行してください。',
          'This version must be installed by hand: download the installer from the release page and run it.');
    return callout('info', 'info', T(`新しいバージョン v${r.latest} があります`, `Version ${r.latest} is available`), body);
  }
  if (st.phase === 'done') {
    return callout('ok', 'check', T('最新のバージョンです', 'This is the latest version'), null);
  }
  return null;
}

function confirmEl() {
  const v = st.result.latest;
  return h('div', { class: 'upd-confirm', 'data-test': 'upd-confirm' },
    callout('info', 'backup', T(`v${v} に更新します`, `Update to v${v}`),
      T('インストーラーを github.com からダウンロードし、署名とハッシュを確かめてから実行します。disk-manage はいったん閉じ、インストールが終わると自動で開き直します。',
        'The installer is downloaded from github.com and run after its signature and hash check out. disk-manage closes, and opens again by itself when the installation is done.')));
}

export function openDialog(version) {
  const overlay = h('div', { class: 'overlay' });
  const close = () => {
    if (st.install === 'running' || st.install === 'launched') return;
    if (st.install) set({ install: null, installError: null });
    listeners.delete(paint);
    overlay.remove();
  };
  overlay.addEventListener('click', (e) => { if (e.target === overlay) close(); });
  const paint = () => {
    const busy = st.install === 'running' || st.install === 'launched';
    const sw = h('input', {
      type: 'checkbox', checked: enabled(), 'data-test': 'upd-toggle', disabled: busy,
      onchange: (e) => { setEnabled(e.target.checked); paint(); },
    });
    const confirming = st.install === 'confirm';
    const buttons = confirming
      ? [
        btn(T('更新する', 'Update'), { kind: 'primary', ic: 'backup', test: 'upd-go', onclick: () => install() }),
        btn(T('キャンセル', 'Cancel'), { onclick: () => set({ install: null }) }),
      ]
      : [
        btn(T('今すぐ確認', 'Check now'), { ic: 'refresh', test: 'upd-check', disabled: st.phase === 'checking' || busy, onclick: () => check() }),
        newer() && st.result.auto ? btn(T('今すぐ更新', 'Update now'), {
          kind: 'primary', ic: 'backup', test: 'upd-install', disabled: busy,
          onclick: () => set({ install: 'confirm', installError: null }),
        }) : null,
        newer() ? btn(T('リリースページを開く', 'Open the release page'), {
          kind: st.result.auto ? '' : 'primary', ic: 'arrowR', test: 'upd-open',
          onclick: () => invoke('open_release', { version: st.result.latest }).catch(() => {}),
        }) : null,
        btn(T('閉じる', 'Close'), { onclick: close, disabled: busy }),
      ];
    overlay.replaceChildren(h('div', { class: 'dialog upd-dialog', role: 'dialog', 'data-test': 'upd-dialog' },
      h('div', { class: 'dlg-t' }, icon('info', 18), T('バージョン情報', 'About disk-manage')),
      h('p', { class: 'dlg-p' }, `disk-manage v${version ?? '?'}`),
      outcomeEl(),
      confirming ? confirmEl() : statusEl(),
      (st.install === 'error' || st.install === 'stale') ? callout('warn', 'warn', T('更新できませんでした', 'Could not update'), st.installError) : null,
      h('label', { class: 'upd-pref' },
        h('div', { class: 'sw' }, sw, h('span', { class: 'sw-p' })),
        h('div', {},
          h('div', { class: 'upd-pref-t' }, T('起動時に新しいバージョンを確認する', 'Check for a newer version at startup')),
          h('div', { class: 'upd-pref-d' }, T(
            'github.com から署名付きの更新情報 (1 KB 未満) を読み込み、署名を確かめてからバージョンを比べます。インストールは「今すぐ更新」を押したときだけ行います。',
            'Reads a signed update manifest (under 1 KB) from github.com and checks its signature before comparing versions. Nothing is installed until you press "Update now".')))),
      h('div', { class: 'dlg-b' }, ...buttons)));
  };
  listeners.add(paint);
  paint();
  document.body.append(overlay);
}
