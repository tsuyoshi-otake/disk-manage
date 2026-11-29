// The update check (gui/src/update.rs): a signed manifest names the newest
// release; the GUI only says so and opens the release page. Nothing is
// downloaded or installed here.
import { T } from './strings.js';
import { h, btn, callout } from './components.js';
import { icon } from './icons.js';
import { invoke } from './backend.js';

const PREF = 'dm-update-check';
let st = { phase: 'idle', result: null, error: null }; // idle | checking | done | error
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

export async function check() {
  if (st.phase === 'checking') return;
  st = { phase: 'checking', result: null, error: null };
  notify();
  try {
    st = { phase: 'done', result: await invoke('check_update'), error: null };
  } catch (e) {
    st = { phase: 'error', result: null, error: String(e) };
  }
  notify();
}

export const newer = () => st.phase === 'done' && st.result?.newer === true;

function statusEl() {
  if (st.phase === 'checking') {
    return h('div', { class: 'loading-line upd-line' }, icon('spinner', 16, 'spin'), T('新しいバージョンを確認しています…', 'Checking for a newer version…'));
  }
  if (st.phase === 'error') {
    return callout('warn', 'warn', T('新しいバージョンを確認できませんでした', 'Could not check for a newer version'), st.error);
  }
  if (st.phase === 'done' && st.result.newer) {
    return callout('info', 'info', T(`新しいバージョン v${st.result.latest} があります`, `Version ${st.result.latest} is available`),
      T('リリースページからインストーラーをダウンロードして実行してください。実行中の操作や中断した作業があるときは、それを終えてから更新してください。',
        'Download the installer from the release page and run it. Finish any running or interrupted operation before updating.'));
  }
  if (st.phase === 'done') {
    return callout('ok', 'check', T('最新のバージョンです', 'This is the latest version'), null);
  }
  return null;
}

export function openDialog(version) {
  const overlay = h('div', { class: 'overlay' });
  const close = () => { listeners.delete(paint); overlay.remove(); };
  overlay.addEventListener('click', (e) => { if (e.target === overlay) close(); });
  const paint = () => {
    const sw = h('input', {
      type: 'checkbox', checked: enabled(), 'data-test': 'upd-toggle',
      onchange: (e) => { setEnabled(e.target.checked); paint(); },
    });
    overlay.replaceChildren(h('div', { class: 'dialog', role: 'dialog', 'data-test': 'upd-dialog' },
      h('div', { class: 'dlg-t' }, icon('info', 18), T('バージョン情報', 'About disk-manage')),
      h('p', { class: 'dlg-p' }, `disk-manage v${version ?? '?'}`),
      statusEl(),
      h('label', { class: 'upd-pref' },
        h('div', { class: 'sw' }, sw, h('span', { class: 'sw-p' })),
        h('div', {},
          h('div', { class: 'upd-pref-t' }, T('起動時に新しいバージョンを確認する', 'Check for a newer version at startup')),
          h('div', { class: 'upd-pref-d' }, T(
            'github.com から署名付きの更新情報 (1 KB 未満) を読み込み、署名を確かめてからバージョンを比べます。ダウンロードやインストールは自動では行いません。',
            'Reads a signed update manifest (under 1 KB) from github.com and checks its signature before comparing versions. Nothing is downloaded or installed automatically.')))),
      h('div', { class: 'dlg-b' },
        btn(T('今すぐ確認', 'Check now'), { ic: 'refresh', test: 'upd-check', disabled: st.phase === 'checking', onclick: () => check() }),
        newer() ? btn(T('リリースページを開く', 'Open the release page'), {
          kind: 'primary', ic: 'arrowR', test: 'upd-open',
          onclick: () => invoke('open_release', { version: st.result.latest }).catch(() => {}),
        }) : null,
        btn(T('閉じる', 'Close'), { onclick: close }))));
  };
  listeners.add(paint);
  paint();
  document.body.append(overlay);
}
