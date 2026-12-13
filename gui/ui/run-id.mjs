// The event stream is asynchronous.  Keep this small policy module browser-
// and Node-compatible so delayed-event behavior has a fast regression test.
export function runInFlight(run) {
  // A CLI error can precede process exit. Keep the slot until exit arrives.
  return !!run && run.exit == null;
}

export function activeRunRoute(run) {
  return run.kind === 'recscan' ? 'recover/scan' : `${run.kind}/run`;
}

export function acceptsRunEvent(run, payload) {
  return !!run && run.exit == null && !run.error && payload.run_id === run.id;
}

export function acceptsRunExit(run, payload) {
  return !!run && run.exit == null && payload.run_id === run.id;
}
