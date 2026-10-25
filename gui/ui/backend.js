// Thin dispatch layer: real Tauri backend when present, mock otherwise.
import * as mock from './mock.js';

const T = window.__TAURI__;
export const isMock = !T;

export function invoke(cmd, args) {
  return T ? T.core.invoke(cmd, args) : mock.invoke(cmd, args);
}
export function listen(name, cb) {
  return T ? T.event.listen(name, cb) : mock.listen(name, cb);
}
