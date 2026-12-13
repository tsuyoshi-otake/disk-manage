import assert from 'node:assert/strict';
import { acceptsRunEvent, acceptsRunExit, activeRunRoute, runInFlight } from '../gui/ui/run-id.mjs';

const clone = { id: 41, kind: 'clone', exit: null, error: null };
assert.equal(runInFlight(clone), true);
assert.equal(activeRunRoute(clone), 'clone/run');
assert.equal(acceptsRunEvent(clone, { run_id: 41, event: 'done' }), true);
assert.equal(acceptsRunEvent(clone, { run_id: 42, event: 'done' }), false,
  'a delayed completion from another run must not complete the visible clone');
assert.equal(acceptsRunEvent(clone, { event: 'progress' }), false,
  'unidentified delayed events must not mutate the visible run');
const failing = { ...clone, error: 'device removed' };
assert.equal(runInFlight(failing), true);
assert.equal(acceptsRunExit(failing, { run_id: 41 }), true);
assert.equal(acceptsRunExit(failing, { run_id: 42 }), false);
const finished = { ...clone, exit: 0 };
assert.equal(runInFlight(finished), false);
assert.equal(acceptsRunEvent(finished, { run_id: 41, event: 'progress' }), false);
assert.equal(acceptsRunExit(finished, { run_id: 41, code: 0 }), false);
console.log('run-id regression: ok');
