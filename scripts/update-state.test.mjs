// Which update of an app the window shows.
// Usage: node --test scripts/update-state.test.mjs (Node 22.18 or newer reads the .ts directly).
import { test } from "node:test";
import assert from "node:assert/strict";
import { shownUpdate } from "../apps/desktop/src/lib/updateState.ts";

const app = (over = {}) => ({ id: "a", state: "running", update: null, update_owed: false, ...over });
const run = (over = {}) => ({ running: false, started_at: 10, finished_at: 20, commit: "c", commits: 1, done: [], notes: [], ...over });
const shell = (over = {}) => ({ id: "a", running: false, step: null, startedAt: 10, finishedAt: 20, automatic: false, commits: 1, done: ["build"], notes: [], error: null, failed: null, ...over });

test("an update from the command line shows while it runs", () => {
  const u = shownUpdate(app({ update: run({ running: true, step: "build", finished_at: null, done: [{ install: "deps" }, "stop"] }) }), null, true);
  assert.equal(u.step, "build");
  assert.deepEqual(u.done, ["install", "stop"]);
});

test("a success from before the window opened is not news", () => {
  assert.equal(shownUpdate(app({ update: run() }), null, true), null);
  assert.equal(shownUpdate(app({ update: run() }), shell(), true).done[0], "build");
});

test("a failure goes once something else put it right", () => {
  const failed = run({ error: "x", failed: "build" });
  assert.equal(shownUpdate(app({ update: failed, update_owed: true }), null, true).error, "x");
  assert.equal(shownUpdate(app({ update: failed }), null, true), null);
  assert.equal(shownUpdate(app({ update: run({ finished_at: 30 }) }), shell({ error: "x", failed: "build" }), true), null);
  const pull = shell({ error: "x", failed: "pull" });
  assert.equal(shownUpdate(app(), pull, false).error, "x");
  assert.equal(shownUpdate(app(), pull, true), null);
  const down = run({ error: "x", failed: "restart" });
  assert.equal(shownUpdate(app({ update: down, state: "failed" }), null, true).error, "x");
  assert.equal(shownUpdate(app({ update: down }), null, true), null);
});
