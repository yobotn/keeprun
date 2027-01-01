// Client for the local Keeprun agent API, plus desktop-side commands. Every call goes through
// the desktop shell, which talks to the agent over its named pipe: the webview holds no token.
import { Channel, invoke } from "@tauri-apps/api/core";
import { intlLocale, t } from "./i18n/index.svelte";

export type Env = "dev" | "prod";
export type AppState = "stopped" | "starting" | "running" | "stopping" | "exited" | "restarting" | "failed";
export type LogStream = "stdout" | "stderr" | "system";
export type RestartPolicy = "never" | "on-failure" | "always";
export type EventKind =
  | "added"
  | "config-changed"
  | "started"
  | "start-failed"
  | "stopped"
  | "exited"
  | "crashed"
  | "restarted"
  | "failed"
  | "task-started"
  | "task-finished"
  | "task-failed"
  | "updated"
  | "update-failed";

export interface Stats {
  cpu_percent: number;
  memory_bytes: number;
  processes: number;
  ports: number[];
  /** Of those, the ports only this computer can open: every socket on them is at 127.0.0.1 or ::1. */
  local_only?: number[];
  /** The address other computers on the network reach the app at. Missing without a network. */
  lan_ip?: string | null;
  /** The app's own port, the one to open. Missing from agents before 0.7.2. */
  main_port?: number | null;
  /** Every listening port, with the process that holds it and what it is for. */
  uses?: PortUse[];
  /** Every process of the app with its own share, largest memory first. Missing from agents before 0.14. */
  tree?: ProcUse[];
}

/** One process of an app's tree and what it uses. */
export interface ProcUse {
  pid: number;
  /** Executable file name, e.g. "chrome.exe". Empty when Windows does not say. */
  name: string;
  cpu_percent: number;
  memory_bytes: number;
}

/** A port the app's process tree listens on, and who holds it. */
export interface PortUse {
  port: number;
  pid: number;
  /** Executable file name, e.g. "postgres.exe". Empty when Windows does not say. */
  process: string;
  kind: "app" | "database" | "internal" | "other";
  local_only: boolean;
}

/** The port to open a running app at: its own port, or for an older agent, the first. While
 * it is starting, building or compiling and the agent names no port, none: the ports open then are
 * often a build tool's. */
export function mainPort(app: AppView): number | null {
  if (app.state !== "running") return null;
  const main = app.stats?.main_port ?? null;
  if (main === null && app.phase && app.phase !== "ready") return null;
  return app.stats?.main_port ?? app.stats?.ports[0] ?? null;
}

/** The app runs, but not on the port it is set to: its command or code sets its own. */
export interface PortMismatch {
  /** PORT, or the port picked for PORT=auto. */
  wanted: number;
  /** The ports it listens on instead. */
  listening: number[];
  /** What sets the other port, when Keeprun can tell: the package.json script (null for the command itself) and its text. */
  pinned_by?: { script: string | null; text: string } | null;
}

export interface AppSpec {
  id: string;
  name: string;
  cwd: string;
  command: string;
  env: Record<string, string>;
  secrets: string[];
  tags: string[];
  autostart: boolean;
  restart: RestartPolicy;
  max_restarts: number;
  tasks: TaskSpec[];
  /** Kept but switched off: cannot start, never autostarts. */
  disabled: boolean;
  /** Watch the output for errors while the app runs. */
  watch_errors: boolean;
  /** Env file read on every start, relative to `cwd` or absolute. `env` overrides it. */
  env_file?: string | null;
  /** HTTP check while the app runs: a path on its port such as "/health", or a local URL. */
  health_check?: string | null;
  /** Restart when the health check fails 3 times in a row. */
  health_restart?: boolean;
  /** Saved task run before every start, e.g. "migrate". The app starts only when it succeeds. */
  before_start?: string | null;
  /** Update on new commits without being asked: "now", or a time of day "HH:MM". Null: only on click. */
  auto_update?: string | null;
  /** Stop the app before an update builds it, and start it again afterwards. */
  stop_to_build?: boolean;
  /** Saved task that is the project's own update command. An update runs it in place of install, build and migrate. */
  update_task?: string | null;
  /** The update command puts the new code live itself: Keeprun does not restart the app after it. */
  update_self_restart?: boolean;
  /** Windows account the app and its tasks run as, e.g. "NT AUTHORITY\\NetworkService". Null: LocalSystem. */
  run_as?: string | null;
  /** What the app took from its keeprun.json. Null: it does not follow the file. */
  project?: Applied | null;
}

/** Commands of a keeprun.json as they stand in it, by name: "run", "install", the tasks. */
export interface Applied {
  mode?: string;
  commands: Record<string, string>;
  update_restarts: boolean;
  /** What the tasks are for, by name. */
  about?: Record<string, string>;
}

/** The build against the checked-out commit, for an app with a build task in a Git folder. */
export interface BuildStatus {
  /** The saved task that builds the app. */
  task: string;
  /** The commit checked out now. */
  commit: string;
  /** The commit the last build through Keeprun came from. Null when the app was never built. */
  built_commit: string | null;
  built_at: number | null;
  /** The code moved on since the build: run the task, then restart. */
  stale: boolean;
}

/** A change the pull brought that no task of the app takes care of. */
export type UpdateNote = "no_install_task" | "no_migrate_task";

/** An update of one app by the desktop shell: running, or how it ended. Sent as the `app-update` event. */
export interface AppUpdate {
  id: string;
  running: boolean;
  /** The step running now: "pull", "install", "stop", "build", "migrate", "start" or "restart". */
  step: string | null;
  startedAt: number;
  finishedAt: number | null;
  /** Started by the schedule, not a click. */
  automatic: boolean;
  commits: number;
  /** Steps that ran: "install", "build", "migrate", "restart". */
  done: string[];
  notes: UpdateNote[];
  error: string | null;
  /** The step that failed. */
  failed: string | null;
  /** Git refused the pull because of local changes. Absent from older shells. */
  blocked?: PullBlocked | null;
}

/** The running or last update of an app, as the agent keeps it: every step after the pull. */
export interface UpdateRun {
  running: boolean;
  step?: string | null;
  started_at: number;
  finished_at?: number | null;
  commit: string;
  commits: number;
  /** "restart", or with the task it ran: { build: "build" }. */
  done: (string | Record<string, string>)[];
  notes: UpdateNote[];
  error?: string | null;
  failed?: string | null;
  /** Started by the agent's own schedule. */
  automatic?: boolean;
}

/** Local changes that stopped a pull. */
export interface PullBlocked {
  /** Tracked files with local changes, relative to the repository root. */
  files: string[];
  /** Only files tools rewrite by themselves (package-lock.json, tsconfig.json), unstaged: discarding is offered. */
  toolsOnly: boolean;
}

/** Why Keeprun thinks the app's database needs migrating. */
export interface MigrationStatus {
  /** An output line of the current run that says so. The strong signal. */
  error: string | null;
  /** Migration files added since the last successful migrate run. */
  new_files: string[];
  /** Saved task that applies migrations. Null when the app has none. */
  task: string | null;
}

/** Last health check of the current run. */
export interface HealthStatus {
  ok: boolean;
  /** e.g. "200 in 12 ms" or "Nothing answers on port 3000". */
  detail: string;
  checked_at: number;
  /** Failed checks in a row. */
  failures: number;
}

/** The linked env file as the agent sees it. Keys only: values may be secret. */
export interface EnvFileStatus {
  keys: string[];
  port: number | null;
  /** Keys changed since the running process started. Restart to apply. */
  changed: string[];
  /** Why the file cannot be read, e.g. it was deleted. */
  error: string | null;
}

/** Errors an app printed while it kept running, e.g. a dev server whose build broke. */
export interface AppIssue {
  first_at: number;
  last_at: number;
  /** Times the first error was printed. */
  count: number;
  /** The first error line. */
  summary: string;
  /** Output around the first occurrence, with repeats removed. */
  excerpt: string[];
  /** A cause Keeprun recognises in the error, with a fix it offers. */
  hint?: "reserved-port" | null;
}

export interface IssueReport {
  issue: AppIssue | null;
  /** Text for a coding agent, when there is an issue. */
  prompt: string | null;
  /** Text for a coding agent, when the app ignores its port or listens only on this computer. */
  port_prompt?: string | null;
}

export interface TaskSpec {
  name: string;
  command: string;
  /** What it is for, in the project's words. */
  about?: string;
}

export interface TaskRun {
  name: string | null;
  command: string;
  running: boolean;
  started_at: number;
  finished_at: number | null;
  exit_code: number | null;
}

export interface AppView extends AppSpec {
  state: AppState;
  pid: number | null;
  exit_code: number | null;
  started_at: number | null;
  restarts: number;
  next_restart_at: number | null;
  /** The port picked for PORT=auto on the current or last run. */
  auto_port?: number | null;
  stats: Stats | null;
  task: TaskRun | null;
  issue: AppIssue | null;
  env_file_status: EnvFileStatus | null;
  /** Copies of the app running outside Keeprun, e.g. `npm run dev` by a coding agent. */
  outside: OutsideCopy[];
  health: HealthStatus | null;
  migration: MigrationStatus | null;
  /** Null without a build task or a Git repository. Absent from older agents. */
  build?: BuildStatus | null;
  /** The saved tasks an update runs, by step. With "update", that one in place of the others. */
  steps?: Partial<Record<"install" | "build" | "migrate" | "update", string>>;
  /** The running or last update. */
  update?: UpdateRun | null;
  /** The checked-out commit is not the one the app was last updated to. */
  update_owed?: boolean;
  /** With automatic updates: whether the agent does them, or the desktop app while it runs. */
  service_updates?: boolean | null;
  /** The agent pulls the app's repository now. */
  pulling?: boolean;
  port_mismatch?: PortMismatch | null;
  /** Where a running app is in starting up. Missing when it does not run, or nothing tells. */
  phase?: RunPhase | null;
  /** What will make a start or a task fail, found before anyone clicks. Absent from older agents. */
  notices?: Notice[];
  /** Why the app is Failed when it did not crash its way there: its start or before-start task failed. */
  failure?: string | null;
  /** Folder, command or environment changed since this run started: it runs on the old ones. */
  restart_needed?: boolean;
}

/** Something about the folder, a command or the port that will make a start or a task fail. */
export interface Notice {
  kind: "folder_missing" | "folder_open" | "folder_access" | "git_owner" | "program_missing" | "port_in_use" | "project_file" | "secret_unreadable" | "auto_update";
  /** What is wrong and what to do. From the agent, in English. */
  text: string;
  /** A command that fixes it, to copy into a terminal. */
  fix?: string | null;
}

/** `GET /health`. */
export interface AgentHealth {
  ok: boolean;
  env: string;
  version: string;
}

/** The task of this run failed: it ended with an exit code other than 0. Stopped by a user is not failed. */
export function taskFailed(app: AppView): boolean {
  const run = app.task;
  return !!run && !run.running && run.exit_code !== null && run.exit_code !== 0;
}

/** Starting: its port does not answer yet. Building: its start command makes a production build. Compiling: a dev server compiles. Ready: it serves. */
export type RunPhase = "starting" | "building" | "compiling" | "ready";

/** The phase of a running app that is not serving yet: starting, building or compiling. */
export function busyPhase(app: AppView): Exclude<RunPhase, "ready"> | null {
  if (app.state !== "running" || app.disabled) return null;
  return app.phase && app.phase !== "ready" ? app.phase : null;
}

/** The URLs other computers on the network open a running app at. */
export function lanUrls(app: AppView): string[] {
  const s = app.stats;
  const p = mainPort(app);
  if (p === null || !s?.lan_ip || s.local_only?.includes(p)) return [];
  const host = s.lan_ip.includes(":") ? `[${s.lan_ip}]` : s.lan_ip;
  return [`http://${host}:${p}`];
}

/** The running app listens, but only this computer can open it. */
export function localOnly(app: AppView): boolean {
  const p = mainPort(app);
  return p !== null && !!app.stats?.local_only?.includes(p);
}

/** Git state of an app folder, read as the signed-in user. */
export interface GitStatus {
  /** Null on a detached HEAD. */
  branch: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  /** Changed and untracked files. */
  changed: number;
  commit: { hash: string; subject: string; author: string; time: number } | null;
  /** How the branch compares with its remote, as of the last fetch. */
  sync: GitSync;
  /** The remote's default branch, e.g. "origin/main". */
  default_branch: string | null;
}

export type GitSync =
  | "in_sync"
  | "behind"
  | "ahead"
  | "diverged"
  | "merged"
  | "gone"
  | "no_upstream"
  | "no_remote"
  | "detached";

/** The last fetch of a folder. Sent as the `git-checked` event after each one. */
export interface GitChecked {
  cwd: string;
  /** Unix ms of the last successful fetch. */
  at: number | null;
  /** Why the last fetch failed. Null when it worked. */
  error: string | null;
  status: GitStatus | null;
}

export interface GitPulled {
  commits: number;
  /** A lockfile or other dependency list changed. */
  dependencies: boolean;
  /** A migration was added or changed. */
  migrations: boolean;
  status: GitStatus;
}

export interface OutsideCopy {
  pid: number;
  name: string;
  ports: number[];
}

export type NewApp = Omit<AppSpec, "id" | "disabled" | "watch_errors" | "run_as"> & { watch_errors?: boolean };
/** Words `kr` keeps for itself: a task with such a name runs with `kr run`. */
const KR_WORDS = new Set(
  "status list ls detect init check add set env remove rm start stop restart migrate logs issue events tasks run update pull port ports agent-setup setup-agent guide clone-dir mode mcp help".split(" "),
);

/** What to type in the app's folder to run a saved task, e.g. `kr build`. */
export const taskCommand = (name: string) =>
  /\s/.test(name) ? `kr run "${name}"` : KR_WORDS.has(name) ? `kr run ${name}` : `kr ${name}`;

/** `env_file: ""` unlinks the env file, `before_start: ""` and `update_task: ""` turn them off, `run_as: ""` is LocalSystem. */
export type UpdateApp = Partial<NewApp> & { disabled?: boolean; run_as?: string };

/** PORT the app gets: set in Keeprun, else from its env file. */
export function appPort(app: AppView): string | null {
  const port = app.env.PORT ?? (app.env_file_status?.port ? String(app.env_file_status.port) : null);
  if (isAutoPort(port)) return app.auto_port ? String(app.auto_port) : null;
  return port;
}

/** PORT=auto: Keeprun picks a free port on every start. */
export function isAutoPort(port: string | null | undefined): boolean {
  return port?.trim().toLowerCase() === "auto";
}

export interface LogLine {
  ts: number;
  stream: LogStream;
  text: string;
  /** Output of a task rather than the app. */
  task?: boolean;
  /** Error or warning by the text of the line; null for other lines. Absent from older agents. */
  level?: "error" | "warn" | null;
  /** The first line of a run, or of a task: the output shown before it goes. */
  new_run?: boolean;
}

/** An error line, or a line of the trace under one. Older agents only tell the stream. */
export const isErrorLine = (l: LogLine) => (l.level === undefined ? l.stream === "stderr" : l.level === "error");

export interface AppEvent {
  id: number;
  app_id: string;
  ts: number;
  kind: EventKind;
  message: string;
  /** The Windows account whose request caused the event, `DOMAIN\\name`. */
  user?: string;
}

export interface Suggestion {
  label: string;
  command: string;
  detail: string | null;
  /** Short task name, e.g. "db:migrate". */
  name: string;
}

export interface Detection {
  kind: "node" | "dotnet" | "python" | "custom";
  name: string;
  suggestions: Suggestion[];
  tasks: Suggestion[];
  /** Detected one-off commands that the project file's tasks replaced. Absent from older versions. */
  found_tasks?: Suggestion[];
  port: number | null;
  /** `.env` and `.env.*` files in the folder. `.env` first, templates last. */
  env_files: EnvFile[];
  warnings: string[];
  /** "keeprun.json" when the project has one and its settings were used. */
  source: string | null;
  /** Modes the project file names commands for, e.g. "demo" and "production". */
  modes?: string[];
  /** The mode whose commands were used: the one set with `keeprun mode`. None when the
   * project file names several and no mode is set. */
  mode?: string | null;
  /** The task in `tasks` that is the project's own update command. */
  update_task?: string | null;
  update_self_restart?: boolean;
  /** How many of the first `suggestions` come from the project file. The rest were detected. */
  own_commands?: number;
  /** Set when the dependencies are not installed yet: the task in `tasks` that installs them. */
  install_task?: string | null;
  /** The project file's commands as they stand in it. Saved with the app, so updates follow the file. */
  project?: Applied | null;
}

export interface EnvFile {
  /** File name, e.g. ".env.local". */
  name: string;
  vars: Record<string, string>;
  /** A placeholder file such as `.env.example`. Never selected by default. */
  template: boolean;
}

export interface Connection {
  env: Env;
  /** The port scripts use, with the token. Keeprun itself talks over the pipe. */
  baseUrl: string;
  pipe: string;
  dataDir: string;
  version: string;
}

export class ApiError extends Error {}

let conn: Connection | null = null;

export async function connection(refresh = false): Promise<Connection> {
  if (!conn || refresh) {
    conn = await invoke<Connection>("agent_connection");
  }
  return conn;
}

/** The message for an agent that could not be reached. */
function unreachable(code: string, c: Connection): string {
  switch (code) {
    case "not-running":
      return t(c.env === "dev" ? "error.unreachableDev" : "error.unreachableProd", { url: c.pipe });
    case "denied":
      return t("error.denied");
    case "not-agent":
      return t("error.notAgent");
    default:
      return code;
  }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const c = await connection();
  let res: { status: number; body: string };
  try {
    res = await invoke("agent_request", { method, path, body: body ?? null });
  } catch (e) {
    // Settings may have changed, e.g. the environment. Read them again on the next call.
    conn = null;
    throw new ApiError(unreachable(String(e), c));
  }
  if (res.status < 200 || res.status >= 300) {
    let msg = `${res.status}`;
    try {
      msg = JSON.parse(res.body).error ?? msg;
    } catch {
      // Not JSON: keep the status.
    }
    throw new ApiError(msg);
  }
  return res.status === 204 || !res.body ? (undefined as T) : JSON.parse(res.body);
}

type LogEvent = { kind: "open" } | { kind: "line"; data: string } | { kind: "close" };

/**
 * An app's live log lines, carried over the pipe by the desktop shell. Shaped like the
 * WebSocket it replaces: `onopen`, `onmessage` with `data`, `onclose`, `close()`. Events that
 * arrive before a handler is set wait for it.
 */
export class LogFeed {
  #id: Promise<number>;
  #waiting: LogEvent[] = [];
  #handlers: {
    open?: () => void;
    message?: (e: { data: string }) => void;
    close?: () => void;
  } = {};
  #closed = false;

  constructor(app: string) {
    const channel = new Channel<LogEvent>();
    channel.onmessage = (e) => this.#dispatch(e);
    this.#id = invoke<number>("agent_logs", { app, channel });
  }

  #dispatch(e: LogEvent) {
    if (this.#closed) return;
    const h = e.kind === "open" ? this.#handlers.open : e.kind === "line" ? this.#handlers.message : this.#handlers.close;
    if (!h) {
      this.#waiting.push(e);
      return;
    }
    if (e.kind === "line") this.#handlers.message!({ data: e.data });
    else (h as () => void)();
  }

  #flush() {
    const w = this.#waiting;
    this.#waiting = [];
    w.forEach((e) => this.#dispatch(e));
  }

  set onopen(f: () => void) {
    this.#handlers.open = f;
    this.#flush();
  }
  set onmessage(f: (e: { data: string }) => void) {
    this.#handlers.message = f;
    this.#flush();
  }
  set onclose(f: () => void) {
    this.#handlers.close = f;
    this.#flush();
  }

  close() {
    if (this.#closed) return;
    this.#closed = true;
    this.#handlers = {};
    this.#waiting = [];
    this.#id.then((id) => invoke("agent_logs_close", { id })).catch(() => {});
  }
}

const enc = encodeURIComponent;

export const api = {
  list: () => call<AppView[]>("GET", "/apps"),
  health: () => call<AgentHealth>("GET", "/health"),
  /** Ids of saved apps the agent could not load. They are missing from the list. Older agents reject. */
  unreadable: () => call<string[]>("GET", "/unreadable"),
  get: (id: string) => call<AppView>("GET", `/apps/${enc(id)}`),
  add: (app: NewApp) => call<AppView>("POST", "/apps", app),
  update: (id: string, u: UpdateApp) => call<AppView>("PATCH", `/apps/${enc(id)}`, u),
  remove: (id: string) => call<void>("DELETE", `/apps/${enc(id)}`),
  start: (id: string) => call<AppView>("POST", `/apps/${enc(id)}/start`),
  stop: (id: string) => call<AppView>("POST", `/apps/${enc(id)}/stop`),
  restart: (id: string) => call<AppView>("POST", `/apps/${enc(id)}/restart`),
  /** With `restart`, the agent restarts the app once the task succeeds, or starts it if it ended or failed.
   * With `start`, it starts an app that is not running once the task succeeds, also one never started. */
  runTask: (id: string, task: { name?: string; command?: string; restart?: boolean; start?: boolean }) =>
    call<AppView>("POST", `/apps/${enc(id)}/tasks/run`, task),
  stopTask: (id: string) => call<AppView>("POST", `/apps/${enc(id)}/tasks/stop`),
  issue: (id: string) => call<IssueReport>("GET", `/apps/${enc(id)}/issue`),
  clearIssue: (id: string) => call<AppView>("DELETE", `/apps/${enc(id)}/issue`),
  /** The database is up to date: forget the new migration files and errors seen so far. */
  dismissMigration: (id: string) => call<AppView>("DELETE", `/apps/${enc(id)}/migration`),
  /** The app is built, e.g. from a terminal: the checked-out commit counts as built. */
  dismissBuild: (id: string) => call<AppView>("DELETE", `/apps/${enc(id)}/build`),
  endOutside: (id: string) => call<AppView>("POST", `/apps/${enc(id)}/outside/end`),
  events: (id: string, limit = 100) => call<AppEvent[]>("GET", `/apps/${enc(id)}/events?limit=${limit}`),
  /** Output of the run before the current one. */
  previousLogs: (id: string) => call<LogLine[]>("GET", `/apps/${enc(id)}/logs/recent?run=previous&tail=${config.logMaxLines}`),
  async logSocket(id: string): Promise<LogFeed> {
    return new LogFeed(id);
  },
};

export const desktop = {
  /** `mode`: whose commands of keeprun.json to use. Without it, the mode set with `keeprun mode`. */
  detect: (path: string, mode?: string) => invoke<Detection>("detect", { path, mode: mode ?? null }),
  /** Whether text is a Git remote URL (https, ssh, git@) rather than a folder. */
  isGitUrl: (text: string) => invoke<boolean>("is_git_url", { text }),
  /** The folder new clones go in. Shared with `keeprun clone-dir`. */
  cloneDir: () => invoke<string>("clone_dir"),
  /** Save the clone folder, "" for the default. Returns the folder now used. */
  setCloneDir: (dir: string) => invoke<string>("set_clone_dir", { dir }),
  /** `<clone folder>\<repo name>` for a URL, or null when no name can be read from it. */
  cloneDest: (url: string) => invoke<string | null>("clone_dest", { url }),
  /** Clone a repository. Rejects with Git's own message. Returns the folder. */
  cloneRepo: (url: string, dest: string, branch: string | null) => invoke<string>("clone_repo", { url, dest, branch }),
  readEnvFile: (path: string) => invoke<Record<string, string>>("read_env_file", { path }),
  looksSecret: (key: string) => invoke<boolean>("looks_secret", { key }),
  /** Change the agent port. In prod, Windows asks for administrator approval. */
  setAgentPort: (port: number) => invoke<string>("set_agent_port", { port }),
  /** Show the notification area icon, and hide to it on close. */
  setTrayEnabled: (enabled: boolean) => invoke<void>("set_tray_enabled", { enabled }),
  setTrayText: (text: TrayText) => invoke<void>("set_tray_text", { text }),
  /** Ids of apps whose errors wait while a coding agent still works in their folder. */
  agentWaiting: () => invoke<string[]>("agent_waiting"),
  /** Open a source file from app output at a line. Rejects with `not-found`, `not-local` or `no-editor`. */
  openInEditor: (cwd: string, path: string, line: number, col: number | undefined, editor: string) =>
    invoke<void>("open_in_editor", { cwd, path, line, col: col ?? null, editor }),
  /** CLAUDE.md or AGENTS.md in the app folder when it tells coding agents to use Keeprun. */
  agentNoteFile: (cwd: string) => invoke<string | null>("agent_note_file", { cwd }),
  /** Add that note. Returns the file name. */
  addAgentNote: (cwd: string, appId: string) => invoke<string>("add_agent_note", { cwd, appId }),
  /** Null when the folder is not in a Git repository. Rejects with the reason when it is one and Git cannot read it. */
  gitStatus: (cwd: string) => invoke<GitStatus | null>("git_status", { cwd }),
  /** Fetch without asking for credentials, then the state. */
  gitFetch: (cwd: string) => invoke<GitStatus>("git_fetch", { cwd }),
  /** The last fetch of a folder, by the UI or the background check. */
  gitChecked: (cwd: string) => invoke<GitChecked | null>("git_checked", { cwd }),
  /** Commits to pull per folder, as of the last fetch. */
  gitBehind: () => invoke<Record<string, number>>("git_behind"),
  /** Background checks: minutes between them (0: off), notifications, and their text. */
  setGitWatch: (minutes: number, notify: boolean, text: GitWatchText) => invoke<void>("set_git_watch", { minutes, notify, text }),
  /** Bring the app to the newest code: pull, then the tasks the change needs, then a restart. Git may ask for credentials. */
  updateApp: (id: string) => invoke<AppUpdate>("update_app", { id }),
  /** After a pull stopped on changes tools made: `git checkout --` those files, then update again. The shell refuses when a person's edit is among them. */
  discardAndUpdate: (id: string) => invoke<AppUpdate>("discard_and_update", { id }),
  /** Open a terminal in the folder. Rejects with `not-found` when the folder is gone. */
  openTerminal: (cwd: string) => invoke<void>("open_terminal", { cwd }),
  /** The last update of the app since the desktop app started, running or ended. */
  appUpdate: (id: string) => invoke<AppUpdate | null>("app_update", { id }),
  /** Fast-forward only. Rejects with Git's message when it cannot. */
  gitPull: (cwd: string) => invoke<GitPulled>("git_pull", { cwd }),
  /** The saved task that applies database migrations, as `kr migrate` picks it. */
  /** Folder Keeprun was started with from the Explorer menu, once. */
  takeLaunchFolder: () => invoke<string | null>("take_launch_folder"),
};

/** Notification text for background checks and automatic updates, in the UI language. */
export interface GitWatchText {
  /** "{name} has new commits" */
  title: string;
  /** "New commits on {upstream}: {count}. Open Keeprun to pull." */
  body: string;
  /** "{name} updated" */
  updatedTitle: string;
  /** "{name} could not be updated" */
  failedTitle: string;
  /** Words of the update summary: commits ("New commits: {count}."), install ("installed"), build, migrate, update, restart, up_to_date. And why an app that updates on its own cannot: diverged, detached, gone, no_upstream. */
  words: Record<string, string>;
}

export interface TrayText {
  show: string;
  quit: string;
  summary: string;
  noApps: string;
  unreachable: string;
  /** Count to text, e.g. 1 -> "1 app failed". */
  failed: Record<number, string>;
  restarting: Record<number, string>;
  errors: Record<number, string>;
  /** "1 app not responding": its health check fails. */
  unhealthy: Record<number, string>;
  /** "Copy fix prompt for {name}" */
  copyPrompt: string;
  copied: string;
  /** Notification when Quit waits for the update of an app to end. */
  quitWaits: string;
  /** Notification when an app stops running for good: "{name} is not running". */
  notRunning: string;
  notRunningBody: string;
}

export const config = {
  appEnv: import.meta.env.VITE_APP_ENV as Env,
  pollMs: Number(import.meta.env.VITE_STATUS_POLL_MS ?? 1000),
  logMaxLines: Number(import.meta.env.VITE_LOG_MAX_LINES ?? 5000),
};

// Intl.DurationFormat is in WebView2 (Chromium 129+). TypeScript does not type it yet.
type DurationFormat = { format(d: Record<string, number>): string };
const DurationFormatCtor = (Intl as unknown as { DurationFormat?: new (l: string, o: object) => DurationFormat })
  .DurationFormat;

export function formatDuration(ms: number): string {
  let s = Math.max(0, Math.floor(ms / 1000));
  const d = Math.floor(s / 86400);
  s %= 86400;
  const h = Math.floor(s / 3600);
  s %= 3600;
  const m = Math.floor(s / 60);
  s %= 60;
  // Two most significant units, like "2d 3h" or "4m 10s".
  const parts: Record<string, number> = d ? { days: d, hours: h } : h ? { hours: h, minutes: m } : m ? { minutes: m, seconds: s } : { seconds: s };
  if (DurationFormatCtor) {
    try {
      return new DurationFormatCtor(intlLocale(), { style: "narrow" }).format(parts);
    } catch {
      // Fall through to the plain format.
    }
  }
  if (d) return `${d}d ${h}h`;
  if (h) return `${h}h ${m}m`;
  if (m) return `${m}m ${s}s`;
  return `${s}s`;
}

export function formatBytes(b: number): string {
  const nf = (v: number, digits: number) =>
    new Intl.NumberFormat(intlLocale(), { maximumFractionDigits: digits, minimumFractionDigits: digits }).format(v);
  if (b >= 1024 ** 3) return `${nf(b / 1024 ** 3, 1)} GB`;
  return `${nf(Math.round(b / 1024 ** 2), 0)} MB`;
}

export function formatTime(ts: number, withDate = false): string {
  const d = new Date(ts);
  const loc = intlLocale();
  const time = d.toLocaleTimeString(loc, { hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
  if (!withDate) return time;
  const today = new Date().toDateString() === d.toDateString();
  return today ? time : `${d.toLocaleDateString(loc, { month: "short", day: "numeric" })} ${time}`;
}

/** "2 minutes ago", "now", in the UI language. */
export function timeAgo(ts: number, now = Date.now()): string {
  const s = Math.round((ts - now) / 1000);
  const rtf = new Intl.RelativeTimeFormat(intlLocale(), { numeric: "auto" });
  if (Math.abs(s) < 45) return rtf.format(0, "second");
  const m = Math.round(s / 60);
  if (Math.abs(m) < 60) return rtf.format(m, "minute");
  const h = Math.round(m / 60);
  if (Math.abs(h) < 24) return rtf.format(h, "hour");
  return rtf.format(Math.round(h / 24), "day");
}

/** "5 minutes", in the UI language. */
export function formatMinutes(n: number): string {
  return new Intl.NumberFormat(intlLocale(), { style: "unit", unit: "minute", unitDisplay: "long" }).format(n);
}

export function formatDate(ts: number | string): string {
  return new Date(ts).toLocaleDateString(intlLocale(), { year: "numeric", month: "short", day: "numeric" });
}

export function isActive(s: AppState): boolean {
  return s === "running" || s === "starting" || s === "stopping" || s === "restarting";
}

export function stateText(s: AppState): string {
  return t(`state.${s}`);
}

/** Split a tag list on Latin, Arabic and CJK commas. */
export function splitTags(text: string): string[] {
  return text
    .split(/[,،，、]/)
    .map((t) => t.trim())
    .filter(Boolean);
}

/** Compare Windows paths: case, slash style and a trailing slash do not matter. */
export function samePath(a: string, b: string): boolean {
  const norm = (p: string) => p.trim().replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase();
  return norm(a) === norm(b);
}

export function appUrl(app: AppView): string | null {
  const port = mainPort(app) ?? (appPort(app) ? Number(appPort(app)) : null);
  return port ? `http://localhost:${port}` : null;
}
