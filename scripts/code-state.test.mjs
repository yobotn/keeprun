// The one code state the Overview draws its build and update labels from.
// Usage: node --test scripts/code-state.test.mjs (Node 22.18 or newer reads the .ts directly).
import { test } from "node:test";
import assert from "node:assert/strict";
import { codeState, SETTLE_MS } from "../apps/desktop/src/lib/codeState.ts";

const now = 1_000_000;
const build = { task: "build", commit: "b2", built_commit: "a1", built_at: 1, stale: true };
const app = (over = {}) => ({ task: null, build: null, migration: null, ...over });
const task = (name, running = true, started_at = now - 5000) => ({
  name,
  command: `npm run ${name}`,
  running,
  started_at,
  finished_at: running ? null : now - 100,
  exit_code: running ? null : 0,
});
const update = (over = {}) => ({ running: true, step: "pull", startedAt: now - 9000, finishedAt: null, done: [], ...over });
const inSync = { sync: "in_sync", behind: 0 };
const behind = { sync: "behind", behind: 3 };

test("a build in progress is the only state: no behind, no build-behind notice", () => {
  // The update pulled, so Git is in sync, the checkout is not built yet, and the build runs.
  const s = codeState({ app: app({ build, task: task("build") }), git: inSync, progress: update({ step: "build" }), now });
  assert.deepEqual(s, { kind: "busy", step: "build", task: "build", since: now - 5000 });
  // Still busy with Git behind: the fetch before the pull said so.
  assert.equal(codeState({ app: app({ build, task: task("build") }), git: behind, progress: update({ step: "build" }), now }).kind, "busy");
});

test("between two update steps the agent runs no task, and the update is still busy", () => {
  const s = codeState({ app: app({ build }), git: inSync, progress: update({ step: "restart" }), now });
  assert.deepEqual(s, { kind: "busy", step: "restart", task: null, since: now - 9000 });
});

test("a build started from the notice is busy before the agent reports it", () => {
  const pending = { task: "build", since: now - 500 };
  assert.equal(codeState({ app: app({ build }), git: inSync, progress: null, pending, now }).kind, "busy");
  // Reported and finished: the pending click no longer counts.
  const done = app({ build: { ...build, stale: false }, task: task("build", false, now - 400) });
  assert.equal(codeState({ app: done, git: inSync, progress: null, pending, now }).kind, "up-to-date");
});

test("a build run from the Tasks tab is busy too", () => {
  assert.deepEqual(codeState({ app: app({ build, task: task("build") }), git: inSync, progress: null, now }).step, "build");
  assert.deepEqual(codeState({ app: app({ task: task("lint") }), git: behind, progress: null, now }), {
    kind: "busy",
    step: "task",
    task: "lint",
    since: now - 5000,
  });
});

test("the project's own update command is an update, not a build", () => {
  const own = { update_task: "update", build: { ...build, task: "update" } };
  assert.equal(codeState({ app: app({ ...own, task: task("update") }), git: inSync, progress: null, now }).step, "update");
  // A task only named update is any other task.
  assert.equal(codeState({ app: app({ task: task("update") }), git: inSync, progress: null, now }).step, "task");
  // It just ended: the app list may still say the app is behind.
  const ended = update({ running: false, finishedAt: now - 100, done: ["update"] });
  assert.equal(codeState({ app: app(own), git: inSync, progress: ended, now }).kind, "up-to-date");
});

test("behind only when nothing runs and the remote has commits", () => {
  assert.deepEqual(codeState({ app: app(), git: behind, progress: null, now }), { kind: "behind", commits: 3 });
  // The update covers the build, so behind wins over a stale build.
  assert.equal(codeState({ app: app({ build }), git: behind, progress: null, now }).kind, "behind");
  assert.notEqual(codeState({ app: app(), git: { sync: "behind", behind: 0 }, progress: null, now }).kind, "behind");
});

test("up to date when nothing runs and the local commit equals the remote", () => {
  assert.deepEqual(codeState({ app: app(), git: inSync, progress: null, now }), { kind: "up-to-date" });
  const ended = update({ running: false, step: null, finishedAt: now - 60_000, done: ["build", "restart"] });
  assert.deepEqual(codeState({ app: app(), git: inSync, progress: ended, now }), { kind: "up-to-date" });
});

test("a stale build shows when nothing runs and nothing is to pull", () => {
  assert.deepEqual(codeState({ app: app({ build }), git: inSync, progress: null, now }), { kind: "build-stale" });
  assert.deepEqual(codeState({ app: app({ build }), git: null, progress: null, now }), { kind: "build-stale" });
});

test("right after an update that built, a poll that lags does not bring the notice back", () => {
  const ended = (ago) => update({ running: false, step: null, finishedAt: now - ago, done: ["build", "restart"] });
  assert.equal(codeState({ app: app({ build }), git: inSync, progress: ended(500), now }).kind, "up-to-date");
  assert.equal(codeState({ app: app({ build }), git: inSync, progress: ended(SETTLE_MS + 1), now }).kind, "build-stale");
});

test("other Git states are left to the Git row", () => {
  for (const sync of ["ahead", "diverged", "merged", "gone", "no_upstream", "no_remote", "detached"]) {
    assert.deepEqual(codeState({ app: app(), git: { sync, behind: 0 }, progress: null, now }), { kind: "other" });
  }
});
