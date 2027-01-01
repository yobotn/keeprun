# Keeprun Agent API

Local HTTP and WebSocket API. The desktop app, CLI and MCP server use the named pipe
`\\.\pipe\keeprun` (dev: `keeprun-dev`), where Windows checks the caller's account and no token
is needed. Scripts use `127.0.0.1:7171` (prod) or `:7181` (dev), where every route except
`/health` needs the token from `<data>\agent.token`:

- HTTP: `Authorization: Bearer <token>`
- WebSocket: `?token=<token>` (browsers cannot set headers on WebSockets)

Errors return `{"error": "..."}` with 400, 401, 404, 409 or 500.

The main calls are also described in the [OpenAPI 3.1 specification](https://keeprun.app/openapi.json).
The table below is the complete list.

| Method | Path | Body or query | Returns |
|---|---|---|---|
| GET | `/health` | | `{ok, env, version}` |
| GET | `/apps` | | `AppView[]` |
| POST | `/apps` | `NewApp` | `AppView`, 201 |
| GET | `/apps/{id}` | | `AppView` |
| PATCH | `/apps/{id}` | any `NewApp` fields, and `disabled` | `AppView`. 409 when disabling a running app. |
| DELETE | `/apps/{id}` | | 204. App must be stopped. |
| POST | `/apps/{id}/start` | | `AppView`. 409 if running or disabled, 400 with the reason if it cannot start (port in use, missing folder). |
| POST | `/apps/{id}/stop` | | `AppView` |
| POST | `/apps/{id}/restart` | | `AppView` |
| POST | `/apps/{id}/outside/end` | | `AppView`. Ends the copies listed in `outside`. Starting the app ends them too. |
| POST | `/apps/{id}/tasks/run` | `{name}` (saved task) or `{command}`, `restart: true` to restart the app when it succeeds, `start: true` to start an app that is not running when it succeeds | `AppView` with `task`. Returns once started. 409 if a task is running. |
| DELETE | `/apps/{id}/migration` | | `AppView`. The database is up to date: clears `migration` without running anything. |
| DELETE | `/apps/{id}/build` | | `AppView`. The app is built, e.g. from a terminal: the checked-out commit counts as built. |
| POST | `/apps/{id}/tasks/stop` | | `AppView`. Ends the task's process tree. |
| POST | `/apps/{id}/update` | `{commits, dependencies, migrations, restart, migrate, settings?}`, all optional: what a pull changed | `{started, app}`. Runs the steps the checked-out code needs, see `update` in the app. Call it after the pull: the agent pulls by itself for automatic updates only. `started` is false when nothing is owed. 409 while a task or an update runs. |
| GET | `/apps/{id}/logs/recent` | `?tail=200`, `&run=previous` for the run before this one | `LogLine[]` |
| WS | `/apps/{id}/logs` | `?token=` | Buffered lines, then live `LogLine` JSON messages |
| GET | `/apps/{id}/issue` | | `{issue, prompt, port_prompt?}`: errors the app printed while running, and a prompt for a coding agent, both null when there are none. `port_prompt`: a prompt for an app that does not use its port. |
| DELETE | `/apps/{id}/issue` | | `AppView`. Dismisses the issue; a new error starts a new one. |
| GET | `/apps/{id}/events` | `?limit=100` | `Event[]`, newest first |
| GET | `/events` | `?limit=100` | `Event[]` for all apps |
| POST | `/ports/free` | `{prefer?, for?}` (body optional) | `FreePort`: a free port held for 5 minutes. Skips held ports, ports in use, ports Windows reserves and ports other apps are set to. 409 when none is free or 64 are held. |
| GET | `/unreadable` | | `string[]`: ids of saved apps the agent could not load, for example a secret it cannot decrypt. They are missing from `/apps`. The reason is in `agent.log`. |
| GET | `/ports` | `?port=3000` | `PortsReport`: every listening process, or only those on one port, and the held ports |

## Types

```ts
FreePort = { port: number; held_until: number; hold_secs: number; source: "keeprun" }  // held_until: Unix seconds
PortsReport = {
  listening: { port: number; pid: number; process: string; addresses: string[];
               local_only: boolean; app?: string; folder?: string }[];  // app and folder: Keeprun apps only
  held: { port: number; held_until: number; for?: string }[];
}
NewApp = {
  name: string; cwd: string; command: string;
  env?: Record<string, string>; secrets?: string[]; tags?: string[];
  autostart?: boolean;                               // default true
  restart?: "never" | "on-failure" | "always";       // default "on-failure"
  max_restarts?: number;                             // default 5, 0 = no limit
  watch_errors?: boolean;                            // default true
  env_file?: string | null;                          // e.g. ".env.local", read on every start;
                                                     // env overrides it. PATCH "" unlinks it.
  update_task?: string | null;                       // saved task an update runs in place of install,
                                                     // build and migrate. PATCH "" turns it off.
  update_self_restart?: boolean;                     // that task restarts the app itself; default false
  project?: Applied | null;                          // what the app took from its keeprun.json
  tasks?: { name: string; command: string; about?: string }[]; // saved one-off commands, and what each is for
}
// The commands as they stand in keeprun.json: "run", "install", "build", "migrate", "update" and
// the tasks. An update compares the file with them. PATCH with no commands: the app no longer
// follows the file.
Applied = { mode?: string; commands: Record<string, string>; update_restarts?: boolean;
            about?: Record<string, string> }              // what the tasks are for, by name
AppView = NewApp & {
  id: string;
  disabled: boolean;                                 // switched off: cannot start, never autostarts
  state: "stopped" | "starting" | "running" | "stopping" | "exited" | "restarting" | "failed";
  pid: number | null; exit_code: number | null; started_at: number | null;   // ms
  restarts: number; next_restart_at: number | null;
  auto_port?: number;                                // the port picked for PORT=auto
  stats: { cpu_percent: number; memory_bytes: number; processes: number; ports: number[];
           local_only?: number[];                    // of those, the ports only this computer can open
           lan_ip?: string; main_port?: number;      // where other computers reach it, and the app's own port
           uses?: { port: number; pid: number; process: string; kind: "app" | "database" | "internal" | "other"; local_only: boolean }[];
           tree?: { pid: number; name: string; cpu_percent: number; memory_bytes: number }[] } | null;  // each process, largest memory first
  task: TaskRun | null;                              // the running or last task
  phase?: "starting" | "building" | "compiling" | "ready";
  port_mismatch?: { wanted: number; listening: number[]; pinned_by?: object };  // it runs, but not on the port it is set to
  issue: AppIssue | null;                            // errors while running, see below
  env_file_status: EnvFileStatus | null;             // null without a linked env file
  health_check?: string;                             // "/health" or a local http:// URL; PATCH "" removes it
  health_restart: boolean;                           // restart after 3 failed checks in a row
  health: HealthStatus | null;                       // last check of the current run
  outside: OutsideCopy[];                            // copies running outside Keeprun
  before_start?: string;                             // saved task run before every start; PATCH "" turns it off
  auto_update?: string;                              // "now" or "03:00": update on new commits; PATCH "" turns it off
  run_as?: string;                                   // account the app and its tasks run as, e.g. "NT AUTHORITY\\NetworkService";
                                                     // absent for LocalSystem. Set it with PATCH, "" goes back
  stop_to_build: boolean;                            // stop the app while an update builds it
  migration: MigrationStatus | null;                 // the database seems to need migrating
  build: BuildStatus | null;                         // null without a build task or update_task, or a Git folder
  steps: Record<string, string>;                     // the saved tasks an update runs: install, build, migrate, update
  deployed?: string;                                 // commit of the last update that finished
  update_owed?: boolean;                             // the checked-out commit is another one: POST /update runs the steps
  update?: UpdateRun;                                // the running or last update
  service_updates?: boolean;                         // with auto_update: the agent does the updates; false: the desktop app, while it runs
  pulling?: boolean;                                 // the agent pulls the repository now
  notices?: Notice[];                                // what will make a start or a task fail, checked every 10 seconds
  failure?: string;                                  // why the app is "failed" when its start or before-start task failed. Absent after crashes in a row
  restart_needed?: boolean;                          // folder, command or environment changed since this run started
}
// kind: "folder_missing" | "folder_open" | "folder_access" | "git_owner" | "program_missing" | "port_in_use"
//       | "secret_unreadable" (enter its value again)
//       | "auto_update" (automatic updates do not run, or only while the desktop app does)
//       | "project_file" (keeprun.json changed since the last update, is not used, or is not valid).
// text says what is wrong and what to do. fix is a command for a terminal, when one fixes it.
Notice = { kind: string; text: string; fix?: string }
// step: "install", "stop", "build", "migrate", "update", "start" or "restart".
UpdateRun = { running: boolean; step: string | null; started_at: number; finished_at: number | null;
              commit: string; commits: number; failed: string | null; error: string | null; tries: number;
              done: (string | Record<string, string>)[];     // steps that finished, with their task
              notes: ("no_install_task" | "no_migrate_task")[]; automatic?: boolean }
TaskRun = { name: string | null; command: string; running: boolean; started_at: number;
            finished_at: number | null; exit_code: number | null }
// stale: the checked-out commit is not the one the last build through Keeprun came from.
BuildStatus = { task: string; commit: string; built_commit: string | null; built_at: number | null; stale: boolean }
// error: an output line of this run that says the schema is behind (strong). new_files:
// migrations added since the last successful migrate run (soft). task: the migrate task.
MigrationStatus = { error: string | null; new_files: string[]; task: string | null }
// A copy of the app started outside Keeprun, e.g. `npm run dev` by a coding agent: a process
// that listens on a port and runs a file from the app folder. Checked every 10 seconds.
OutsideCopy = { pid: number; name: string; ports: number[] }
// Checked every 10 s while the app runs, from 20 s after it starts. 2xx or 3xx within 5 s passes.
HealthStatus = { ok: boolean; detail: string; checked_at: number; failures: number }
// Keys only, never values. changed: keys that differ from what the running process got,
// so a restart applies them. error: the file cannot be read; the app starts without it.
EnvFileStatus = { keys: string[]; port: number | null; changed: string[]; error: string | null }
// First error and its output once, repeats only raise count. Cleared by a new run, a
// successful request or build after the errors stop, or 15 minutes without a new error.
AppIssue = { first_at: number; last_at: number; count: number; summary: string; excerpt: string[]; hint?: "reserved-port" }
// level is judged by the text, not the stream: "error" for an error and the stack trace or
// code frame under it, "warn" for a warning, null otherwise. Tools print notices to stderr too.
LogLine = { ts: number; stream: "stdout" | "stderr" | "system"; text: string; level: "error" | "warn" | null;
            task?: boolean; new_run?: boolean }  // task output, and the first line of a run or a task
Event = { id: number; app_id: string; ts: number; kind: string; message: string; user?: string }
```

Event kinds: `added`, `config-changed`, `started`, `start-failed`, `stopped`, `exited`,
`crashed`, `restarted`, `failed`, `task-started`, `task-finished`, `task-failed`, `updated`,
`update-failed`.
