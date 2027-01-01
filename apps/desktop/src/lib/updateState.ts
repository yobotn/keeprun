// The update of an app to show: the one this window drives, or the one the agent reports, which
// may come from the command line or from before the window opened. Type imports only, so
// `node --test` runs it without Tauri.
import type { AppUpdate, AppView, UpdateRun } from "./api";

const kind = (step: UpdateRun["done"][number]) => (typeof step === "string" ? step : Object.keys(step)[0]);

const fromAgent = (id: string, r: UpdateRun): AppUpdate => ({
  id,
  running: r.running,
  step: r.step ?? null,
  startedAt: r.started_at,
  finishedAt: r.finished_at ?? null,
  automatic: r.automatic ?? false,
  commits: r.commits ?? 0,
  done: (r.done ?? []).map(kind),
  notes: r.notes ?? [],
  error: r.error ?? null,
  failed: r.failed ?? null,
});

type App = Pick<AppView, "id" | "update" | "update_owed" | "state">;

/** `inSync`: the branch has every commit of its remote, so a pull that failed is over. */
export function shownUpdate(app: App, shell: AppUpdate | null, inSync: boolean): AppUpdate | null {
  if (shell?.running) return shell;
  const run = app.update;
  if (run?.running) return fromAgent(app.id, run);
  // The later one. The agent's counts alone only when it failed: a success is old news.
  const newer = run && run.finished_at && !(shell?.finishedAt && shell.finishedAt >= run.finished_at);
  const last = newer ? (run.error ? fromAgent(app.id, run) : null) : shell;
  if (!last?.error) return last;
  // A failure that something else has put right since.
  if (last.failed === "pull") return inSync ? null : last;
  if (last.failed === "start" || last.failed === "restart") return app.state === "running" ? null : last;
  return last.failed && !app.update_owed ? null : last;
}
