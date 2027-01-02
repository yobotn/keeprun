// The prompt the Overview copies for a coding agent: everything it warns about.
// Usage: node --test scripts/fix-prompt.test.mjs (Node 22.18 or newer reads the .ts directly).
import { test } from "node:test";
import assert from "node:assert/strict";
import { fixPrompt, hasProblems } from "../apps/desktop/src/lib/fixPrompt.ts";

const app = (over = {}) => ({ id: "shop", name: "Shop", cwd: "C:\\apps\\shop", command: "npm start", state: "running", issue: null, migration: null, ...over });
const none = { issue: null, prompt: null };
const file = { kind: "project_file", text: "The folder has a keeprun.json that this app does not use:", fix: "keeprun set shop --from-file" };
const migration = { error: "Error: no such column: load", new_files: [], task: null };

test("nothing wrong: no prompt", () => {
  assert.equal(hasProblems(app(), []), false);
  assert.equal(fixPrompt(app(), none, []), null);
});

test("warnings without an error in the output make a prompt of their own", () => {
  assert.equal(hasProblems(app({ migration }), [file]), true);
  const p = fixPrompt(app({ migration }), none, [file]);
  for (const part of ["C:\\apps\\shop", "npm start", "no such column: load", "no migrate task", "`keeprun set shop --from-file`", "keeprun logs shop", "ask before you run it"]) assert.ok(p.includes(part), part);
});

test("errors, port and warnings are one prompt", () => {
  const a = app({ issue: { summary: "x" }, migration, port_mismatch: { wanted: 1, listening: [2] } });
  const p = fixPrompt(a, { issue: a.issue, prompt: "ERRORS\n", port_prompt: "PORT\n" }, [file]);
  assert.ok(p.startsWith("ERRORS\n\nPORT\n\nKeeprun also warns"), p);
  assert.equal(p.match(/^- /gm).length, 2);
});

test("only errors: the agent's prompt as it is", () => {
  assert.equal(fixPrompt(app({ issue: { summary: "x" } }), { issue: {}, prompt: "ERRORS\n", port_prompt: "only this computer" }, []), "ERRORS\n");
});

test("a failed start, a stale build, the env file, health and a copy outside are named", () => {
  const p = fixPrompt(
    app({
      failure: "The task\nbuild failed",
      build: { task: "build", commit: "bbbbbbbbb", built_commit: "aaaaaaaaa", stale: true },
      env_file: ".env",
      env_file_status: { keys: [], changed: ["KEY"], error: null },
      health: { ok: false, detail: "HTTP 503", failures: 3 },
      outside: [{ pid: 7, name: "node.exe", ports: [3000] }],
    }),
    none,
    [],
  );
  for (const part of ["The task build failed", "aaaaaaa, checked out bbbbbbb", ".env changed since the app started (KEY)", "3 times in a row: HTTP 503", "node.exe (PID 7, port 3000)"]) assert.ok(p.includes(part), part);
});
