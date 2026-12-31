// Which lines a log view shows when a run or a task begins.
// Usage: node --test scripts/log-lines.test.mjs (Node 22.18 or newer reads the .ts directly).
import { test } from "node:test";
import assert from "node:assert/strict";
import { addLines, currentRun } from "../apps/desktop/src/lib/logLines.ts";

const app = (text, new_run) => ({ text, new_run });
const task = (text, new_run) => ({ text, task: true, new_run });
const texts = (lines) => lines.map((l) => l.text).join(" ");

test("a new run drops the output of the run before, not the task", () => {
  const shown = [app("old", true), task("built", true)];
  assert.equal(texts(addLines(shown, [app("late"), app("new", true), app("more")])), "built new more");
});

test("a new task drops the task before, not the app", () => {
  const shown = [task("one", true), app("running", true)];
  assert.equal(texts(addLines(shown, [task("two", true), app("request")])), "running two request");
});

test("without a new run, lines are added", () => {
  assert.equal(texts(addLines([app("a", true)], [app("b")])), "a b");
  assert.equal(texts(addLines([], [app("b")])), "b");
});

test("the current run leaves out a task that ended before it began", () => {
  assert.equal(texts(currentRun([task("old", true), app("start", true), task("migrate", true)])), "start migrate");
  assert.equal(texts(currentRun([task("migrate", true), app("cut")])), "migrate cut");
});
