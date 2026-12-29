// The one state of an app's code, from which the Overview draws its build and update labels:
// work running, the remote ahead, a build behind the checkout, or up to date. Every label on the
// screen reads this value, so two of them can never disagree. Pure, with type imports only, so
// `node --test` runs it without Tauri.
import type { AppUpdate, AppView, GitStatus } from "./api";
import type { Key } from "./i18n/en";

export type CodeState =
  /** Something runs: an update the shell drives, or a task in the agent. `step` names it. */
  | { kind: "busy"; step: string; task: string | null; since: number }
  /** Nothing runs and the remote has commits to pull. */
  | { kind: "behind"; commits: number }
  /** Nothing runs, nothing to pull, and the checked-out commit was not built yet. */
  | { kind: "build-stale" }
  /** Nothing runs and the local commit equals the remote one. */
  | { kind: "up-to-date" }
  /** Ahead, diverged, merged, gone, no upstream, no Git: the Git row says which. */
  | { kind: "other" };

export interface CodeInputs {
  app: Pick<AppView, "task" | "build" | "migration" | "update_task">;
  /** Null until read, or outside a Git repository. */
  git: Pick<GitStatus, "sync" | "behind"> | null;
  /** The shell's last update of this app. */
  progress: Pick<AppUpdate, "running" | "step" | "startedAt" | "finishedAt" | "done"> | null;
  /** A task the user just started from a notice, before the agent reports it. */
  pending?: { task: string; since: number } | null;
  now: number;
}

/** The label of each `step` of busy work. A step not listed is a task, shown by its name. */
export const stepKeys: Record<string, Key> = {
  pull: "git.stepPull",
  install: "git.stepInstall",
  stop: "git.stepStop",
  build: "git.stepBuild",
  migrate: "git.stepMigrate",
  update: "git.stepUpdate",
  start: "git.stepStart",
  restart: "git.stepRestart",
};

/** After an update that built, or ran the project's own update command, the app list can be one poll behind: do not show its old build state. */
export const SETTLE_MS = 3000;

export function codeState({ app, git, progress, pending, now }: CodeInputs): CodeState {
  const task = app.task?.running ? app.task : null;
  // The update runs its steps one after the other. Between two of them the agent reports no
  // task, so the update decides, not the task.
  if (progress?.running) {
    return { kind: "busy", step: progress.step ?? "pull", task: task?.name ?? null, since: task?.started_at ?? progress.startedAt };
  }
  if (task || (pending && !(app.task && app.task.started_at >= pending.since))) {
    const name = task?.name ?? pending?.task ?? null;
    const step =
      name && name === app.update_task ? "update" : name && name === app.build?.task ? "build" : name && name === app.migration?.task ? "migrate" : "task";
    return { kind: "busy", step, task: name, since: task?.started_at ?? pending?.since ?? now };
  }
  if (git?.sync === "behind" && git.behind > 0) return { kind: "behind", commits: git.behind };
  const brought = !!progress && (progress.done.includes("build") || progress.done.includes("update"));
  const settling = brought && !!progress?.finishedAt && now - progress.finishedAt < SETTLE_MS;
  if (app.build?.stale && !settling) return { kind: "build-stale" };
  if (git?.sync === "in_sync") return { kind: "up-to-date" };
  return { kind: "other" };
}
