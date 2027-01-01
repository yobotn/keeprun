# Keeprun

Run and manage internal apps on Windows. Pick a folder, click Run, and it stays up.

Status: M0 to M3 built, plus the MCP server, Git updates (pull, install, build, migrate, restart, on a schedule), health checks, outside-copy detection, adding apps from a Git URL and the `keeprun.json` project file. Next: pilot with existing customers, then v1.1. Last updated 2026-12-09.

---

## 1. Product

**Problem.** Companies host internal apps (dashboards, APIs, Node and .NET tools) on Windows Server VMs and locked-down Windows desktops. Today they keep them running with NSSM, Task Scheduler, PM2 workarounds and RDP sessions. Docker Desktop often cannot run there (no nested virtualization, licensing cost). Existing tools such as Servy work but are hard to use.

**Users.**
- Primary: IT and platform teams hosting internal apps on Windows Server.
- Secondary: developers on Windows who run many local projects (`npm run dev` and similar).

**Promise.** From install to the first running app in under 60 seconds.

**Out of scope for v1.** Public deployment, Linux hosts, running a container engine.

### Competitive landscape

| Tool | What it does | Gap Keeprun fills |
|---|---|---|
| Servy | Runs any app as a Windows service, has a GUI | Complex setup, no stack detection, no proxy or deploy |
| NSSM, WinSW | Service wrappers | No UI, NSSM barely maintained |
| PM2 on Windows | Node process manager | No real service support on Windows, no UI without paid PM2 Plus |
| Runny, GCE, startall | Run npm scripts | Local dev only, no service, small projects |
| Rancher Desktop, Podman Desktop | Container engines | Need WSL2 or Hyper-V |
| Docker Offload | Cloud container engine for VDI | Containers only, paid, cloud |
| Coolify, Dokploy | Self-hosted app platforms | Linux and Docker only |

---

## 2. Writing and design rules

- No emojis in UI, docs, installer, commit messages or logs. The one exception is the root README.md, which is the marketing page.
- No em dashes. Use periods, commas or plain hyphens.
- No filler words ("seamless", "powerful", "unlock", "supercharge", "effortless", "robust").
- UI copy is short and literal: "Start", "Stop", "Restart", "Open folder", "Copy URL".
- Error messages say what happened and what to do next. Example: "Port 3000 is in use by node.exe (PID 4120). Stop it or choose another port."
- Icons come from one SVG set (Lucide). Never emoji.
- CI runs a text lint that fails on emojis or em dashes in UI strings, docs and commit messages.

---

## 3. Architecture

```
+------------------------+   localhost HTTP + WebSocket   +--------------------------+
|  Desktop UI            | <----------------------------> |  Agent                   |
|  Tauri 2 + Svelte      |   token auth, TLS later        |  Windows service         |
|  runs as normal user   |                                |  LocalSystem by default  |
+------------------------+                                +------------+-------------+
                                                                       |
                         +-------------------+------------------+------+------------+
                         |                   |                  |                   |
                    Supervisor           Log store          Detector             SQLite
                    Job Objects          rotating files     package.json,        apps, env,
                    restart policy       + live stream      .csproj, venv        events
```

### Agent (Rust)
- `windows-service`: runs as a Windows service, starts on boot.
- `tokio` + `axum`: local HTTP API and WebSocket for live logs and status.
- `windows-rs`: Job Objects, listening ports (GetExtendedTcpTable), process info.
- `rusqlite`: apps, environment, events.
- Owns every managed process. Closing the UI never stops apps.

### Process control
- Each app runs inside its own Windows Job Object with kill-on-close. Stop kills the full process tree (npm, cmd, node children). No zombies.
- Restart policy: on crash, with exponential backoff and a max retry count, then marked "Failed".
- Graceful stop: send Ctrl+C / Ctrl+Break first, wait a timeout, then terminate the job.

### Desktop UI (Tauri 2 + Svelte + Tailwind)
- Pure client of the agent API. No admin rights for daily use.
- Same API later serves remote management of several servers.

### Accounts
- Agent runs as LocalSystem by default.
- Each app can override "Run as" (a specific account) in Settings.

### Data locations
- Config and DB: `C:\ProgramData\Keeprun\`
- Logs: `C:\ProgramData\Keeprun\logs\<app>\`

---

## 4. v1 scope (MVP)

1. **Add app.** Pick a folder, detect its type, review suggested settings, save.
   - Node: npm, pnpm, yarn scripts from `package.json`, or `node file.js`.
   - .NET: `dotnet run` or a published dll / exe.
   - Python: detect venv, run a script or module (uvicorn, flask, etc).
   - Custom: any executable or command line.
2. **Run.** Start, stop, restart. Optional start on boot. Restart on crash with backoff.
3. **Logs.** Live stdout and stderr with search, pause, copy, clear. Rotation by size.
4. **Environment.** Editor with `.env` import. Secret values masked.
5. **Health.** Status, PID, CPU, RAM, uptime, listening ports, "Open in browser".
6. **Events.** Started, stopped, crashed, restarted, config changed.
7. **CLI.** `keeprun list`, `keeprun start <app>`, `keeprun logs <app> -f`.
8. **Installer.** MSI that installs the agent service and the UI. Silent install for Intune / SCCM.

---

## 5. UX

- **Layout.** Sidebar with apps (grouped by tag, status dot) plus a detail view with tabs: Overview, Logs, Environment, Settings, Events.
- **Command palette (Ctrl+K).** Jump to an app, start, stop, restart, open logs, add app.
- **Empty state.** One clear "Add your first app" action that opens the Add dialog, where the user chooses a folder on this computer or a Git repository.
- **Keyboard first.** Every action has a shortcut. Log view fully keyboard driven.
- **Themes.** Light, dark, follow system.
- **Quality bar.** Linear, Raycast, GitHub Desktop.

```
+---------------------------------------------------------------+
| Keeprun            [ Add app ]             Search (Ctrl+K)  [S] |
+--------------+------------------------------------------------+
| APPS         |  hr-portal                  Running   :3001    |
| * hr-portal  |  Overview | Logs | Environment | Settings | Events
| * sales-api  |  ----------------------------------------------  |
| o reports    |  CPU 3%    RAM 142 MB    Uptime 4d 2h          |
| ! legacy-bot |  Folder   D:\apps\hr-portal     [Open folder]  |
|              |  Command  npm run start                        |
|              |  URL      http://localhost:3001  [Open]        |
|              |                                                |
|              |  [Stop]  [Restart]                             |
|              |                                                |
|              |  Recent events                                 |
|              |  10:42  Restarted after crash (exit code 1)    |
|              |  09:00  Started                                |
+--------------+------------------------------------------------+
```

---

## 6. Milestones

| Phase | Content | Estimate |
|---|---|---|
| M0 Spike | Agent as a service, starts `npm run dev` in a Job Object, streams logs to a basic UI. Pilot with existing customers. | 1 week |
| M1 Core | Detector, SQLite, start / stop / restart, restart policy, boot start, CLI | 2 weeks |
| M2 UI | Full layout, tabs, log view, env editor, command palette, themes | 2 weeks |
| M3 Ship | MSI, code signing, auto-update, docs site, public beta | 1 week |
| v1.1 | Reverse proxy, internal hostnames, HTTPS with company certificate | 2 to 3 weeks |
| v1.2 | Deploy from Git, zip or network share, rollback | 2 weeks |
| v2 | Multi-server, AD / Entra ID login, roles, audit log, Docker connector (remote, Podman, WSL, Offload) | later |

### M0 task list

1. Cargo workspace: `crates/agent`, `crates/core`, `apps/desktop`, `crates/cli`.
2. Agent runs in console mode (dev) and as a Windows service (install / uninstall commands).
3. Spawn a command in a Job Object with kill-on-close, capture stdout and stderr.
4. Graceful stop (Ctrl+Break), then terminate the job after a timeout.
5. Axum API: `GET /apps`, `POST /apps/{id}/start`, `POST /apps/{id}/stop`, WebSocket `/apps/{id}/logs`.
6. Token auth for the local API (token file readable by Administrators and the UI user).
7. Minimal Tauri + Svelte UI: list apps, start / stop, live log panel.
8. Test: `npm run dev` on a Vite project, stop it, confirm no leftover node.exe.
9. CI: build, test, text lint (no emojis, no em dashes).

---

## 7. Open source and business model

**License.** Apache 2.0. Fully open source. No closed or paid-only features in the code.

**Revenue comes from support.**

| Offer | Includes |
|---|---|
| Support plan (yearly, per company) | SLA response times, private ticket channel, upgrade help |
| Enterprise plan | Support plan plus signed LTS builds, early security advisories, named contact |
| Onboarding / migration | Fixed price. Move apps off NSSM, Task Scheduler or scripts. |
| Sponsored features | Customer funds a feature, it ships to everyone |

Enterprises pay for accountability, not for code. A clone of the repo does not include the support relationship.

**First customers.** Existing customer base acts as pilot users from M0.

---

## 8. Risks

| Risk | Mitigation |
|---|---|
| Antivirus flags an unsigned agent running as SYSTEM | Code signing from the first release (Azure Trusted Signing) |
| LocalSystem cannot find user-installed Node or Python | Detector stores full absolute paths. Per-app "Run as" override. |
| npm on Windows spawns `cmd` chains that are hard to stop | Job Objects with kill-on-close. Covered by M0 test. |
| Rust slows development | Tight v1 scope. UI logic in Svelte, Rust side small and focused. |
| Servy improves its UI | Compete on onboarding speed, detection, proxy and deploy |
| Local API abuse by other users on the machine | Token auth, bind to 127.0.0.1 only, token file ACL |

---

## 9. Brand

- Name: **Keeprun**
- CLI: `keeprun`
- Domain: `keeprun.app` (website and update manifest). Repository: `github.com/yobotn/keeprun`.
- To verify: trademark search (USPTO / EUIPO).

## 10. Decisions made during the build

| Decision | Why |
|---|---|
| Detector runs in the UI and CLI (user context), not in the agent | LocalSystem cannot see per-user tool installs. Detected commands use absolute paths, and the agent puts that tool folder first on PATH at start, so `npm.cmd` finds `node.exe`. |
| Desired state works like Docker "unless-stopped" | Apps a user started come back after a reboot or agent crash. Apps a user stopped stay stopped. Agent shutdown does not change desired state. |
| Restart policy: on-failure by default, backoff 1s to 60s, Failed after 5 in a row, reset after 60s stable | A crash loop must not burn CPU or flood logs, and a long-running app that crashes once a week must never reach Failed. |
| Failed apps get one more bounded retry cycle when the agent starts | After a reboot the dependency that caused the crash (database, network share) is often back. |
| Ports come from the OS (GetExtendedTcpTable over the job's processes) | "Open in browser" must be right even when the port is set in code, not in `PORT`. |
| Port check before start | Gives the plan's error ("Port 3000 is in use by node.exe (PID 4120)") instead of an app crash loop. |
| Secret env values encrypted with DPAPI | The database sits in ProgramData. Clear-text passwords there fail most security reviews. |
| "Keeprun Users" local group for token access | The UI runs non-elevated, where UAC hides Administrators membership. A group is manageable by IT with `net localgroup`. |
| Agent service has SCM recovery actions | If the agent crashes, Windows restarts it, and it restarts the apps. |
| `keeprun-agent install` is idempotent and adds the CLI to PATH | Installers call it on every install and upgrade. PATH is edited in Rust, not NSIS, to avoid truncation. |
| Desktop binary named `keeprun-desktop.exe` | `Keeprun.exe` and the CLI `keeprun.exe` would collide on a case-insensitive file system. |
| Deferred: per-app "Run as" | Needs stored passwords or gMSA and `CreateProcessAsUser`. Own design, v1.1. |
| Auto-update in the desktop app, user approved | The app checks `keeprun.app/latest.json`, shows an Update button, and runs the signed MSI or setup.exe after UAC approval. The service never updates itself. IT can turn it off or use a mirror with `HKLM\SOFTWARE\Policies\Keeprun` (`DisableUpdates`, `UpdateUrl`), also settable at install. Publishing a GitHub release is the rollout switch. |
| Website on GitHub Pages | `site/` plus `docs/` rendered to HTML, deployed by Actions. Download links and the update manifest come from the latest published release, so the site has no version to edit. |
| App port is the PORT variable | One source of truth. A Port field edits it, detected Python commands read `%PORT%`, ASP.NET Core gets `ASPNETCORE_URLS`, and two apps cannot share a port. |
| Code signing wired, not configured | `KEEPRUN_SIGN_COMMAND` feeds Tauri's `signCommand`. Needs the certificate (open item 3). |
| Tasks separate from the run command | Detected one-off scripts (install, build, migrate, seed) were offered as ways to run the app. They are now saved as tasks and only run on demand, from the Tasks tab or `keeprun run`. One task at a time per app, never restarted. |
| Port changed with `keeprun-agent set-port` | One command checks the port is free, writes `config.toml` and restarts the service. UI and CLI read the same file. Installers take `KEEPRUN_PORT` (MSI) or `/PORT=` (NSIS). |
| MSI Repair enabled | The Tauri template sets `ARPNOREPAIR`. Repair is the normal fix for a broken service registration, so the fragment clears it. |
| Agent drops `NoDefaultCurrentDirectoryInExePath` for apps | Hardened servers set it, which stops `start.bat` in the app folder from being found. |
| Copies of an app started outside Keeprun are shown, and ended on start | A coding agent running `npm run dev` itself starts a second copy that holds the port and prints errors Keeprun never sees. A copy is a process outside every Keeprun job that listens on a port and runs from the app folder (a file there on its command line, or node.exe and similar started there). Ending them silently every 10 seconds made agents restart them, so the agent only reports them; Start ends them, and **End it** on demand. A fingerprint of Keeprun's own copy (command lines and ports of its listening processes, saved next to the logs) keeps dev tools from the same folder, such as Prisma Studio, out of it. |
| Log pane depends on the app id, not the polled app object | The app list is a new object every second. Reading the id through it reconnected the log socket every second, which redrew the pane and replayed the buffer. A replay now only adds lines not shown yet. |
| `keeprun mcp` is part of the CLI, over stdio | Reuses the CLI's token and API client, so no new port or service. Tools default to the app whose folder holds the client's current folder. Env values are never returned. |
| Git runs in the desktop app and CLI, and in the agent for automatic updates only | The service account has none of the user's credentials, so an update a person asks for pulls as that person. An automatic one must not wait for someone to sign in: the agent starts Git in a process with the account of the app, with a read-only token from the app's secrets for a private repository. Pull is fast-forward only. A lockfile change runs the app's `install` task before the restart. |
| Health checks are plain HTTP to this machine | No client library or TLS in the agent. A check that still fails after its one automatic restart stops restarting, since the check itself is likely wrong. |
| Migrations are flagged, never run on their own | Running them on every start would repeat them on every crash restart and slow every boot. The agent flags a migration from errors in the output (unapplied migrations, missing tables and columns) and from migration files added since the last successful migrate run, which can be dismissed. The migrate task is picked by name and command, never one that creates, resets or rolls back. `keeprun migrate`, Migrate and restart, MCP `migrate_app` and pull run it on demand; an opt-in task before start covers dev apps, and is skipped on crash restarts. |
| `kr`, and commands without an app name | Coding agents spend turns finding app ids and restarting by hand. Install copies the CLI to `kr.exe` (skipped when another `kr` is on PATH), commands default to the app whose folder holds the current folder, `restart` waits and prints the URL or the new errors, and `agent-setup` writes the CLAUDE.md or AGENTS.md note and adds the MCP server. |
| Free ports for coding agents (0.10.0): `free_port` (MCP), `kr port`, `kr ports` | Agents start servers of their own (tests, previews, worktrees) and guess 3000, 3001... colliding with each other and with the apps. The agent service hands out a port and holds it for 5 minutes, at most 64 at once, in memory: each agent session runs its own `keeprun mcp`, so only the service can keep two of them apart. Held ports are skipped by `PORT=auto` too, and ports other apps are set to are never handed out. `who_is_on_port` names process, PID, addresses and the Keeprun app, never other processes' command lines. RigSweep answers `free_port` with the same fields and asks Keeprun when it runs. `agent-setup` installs a `free-port` skill (shared with RigSweep) into Claude Code, replacing only a copy it wrote. |
| Project settings file: `keeprun.json`, or a `"keeprun"` key in `package.json` | Detection guessed `npm run start` for projects whose real entry point is `start.cmd`. Fields `run`, `tasks`, `port`. `keeprun.json` wins and the dialog says when both exist. `run` goes first and the detected commands stay as alternatives; `tasks`, when present, replace the detected ones, so a detected install does not run beside the script's own. A first word that is a file in the project is kept, any other is resolved on PATH, since the agent runs as LocalSystem. No hidden `.keeprun` file. Tasks run on demand only. |
| A project's own update command: `update` in keeprun.json, `update_task` and `update_self_restart` on the app (2026-12-15) | Keeprun decides when an update runs, never how. An app whose `start.cmd update` builds beside the running app and swaps the builds got a plain restart from **Update and restart**, so it built with the app down. The fixed chain (install, build, migrate) is now only the default. A task merely named `update` is not picked up: what runs on a schedule must be named on purpose. Keeprun still does the pull, as the user, since the agent's account has no Git credentials. `restart: "self"` exists because only the project knows whether its command puts the code live. |
| Add from a Git URL, clone folder in `%APPDATA%\Keeprun\user.json` | The CLI and MCP need the clone folder too, so it cannot live in the desktop app's localStorage, and the agent's `config.toml` needs elevation. Default `%USERPROFILE%\apps`. Clones use the machine's Git credentials and store no tokens: the dialog and CLI may prompt, MCP never does. MCP `add_app` needs `--allow-tasks`, since a project's `keeprun.json` names commands that then run. A clone goes into a missing or empty folder only. `keeprun add <url> [name] --dir --branch` keeps the old `keeprun add <name>` form working. |
| `kr <task>` runs a saved task | Built-in commands win, so a task named `update` runs with `kr run update`. An unknown word says it is neither a command nor a task. |
| The agent owns its data folder | A security review (2026-12-09) found that `C:\ProgramData\Keeprun` inherited ProgramData's rule that any user can create files there. That let a user plant the token before install, junction a log folder, or read every app's logs. At install and every start, the agent makes the folder owned by Administrators with a protected ACL (SYSTEM and Administrators full, Keeprun Users read, `config.toml` readable by all), then removes links and anything another user owns. The legacy `apps.json` import, used only by the unreleased M0 agent, is gone. |
| `rotate-token` instead of revocation by group | Removing a user from Keeprun Users does not take back a token they read. `keeprun-agent rotate-token` writes a new one and restarts the agent. Real per-user revocation comes with the named pipe (open item 4). |
| MSI repair grants nobody | A standard user can start a repair of a per-machine MSI without elevation, and the install action runs as LocalSystem with `KEEPRUN_USER`. Repair now runs `install --no-grant` without the port, and `[LogonUser]` is the default only on first install. |
| Warn, don't refuse, when other users can change an app folder | Apps run as LocalSystem, so a folder that Users or Authenticated Users can modify (any folder under a drive root) lets them run code as LocalSystem. Refusing would break existing apps without a migration path, so each start logs a warning, and examples and the clone default now use the user's profile. Running apps under their own accounts (open item 5) is the real fix. |
| `keeprun check` and the playbook come from one list | Rules in a document drift from what the tool enforces. `RULES` in `crates/core/src/check.rs` holds both, a test keeps `docs/playbook.md` equal to it, and `--fresh` proves a clone installs, builds and starts, since a developer folder hides a missing build. |

## 11. Open items

1. Trademark search for Keeprun. Domain (`keeprun.app`) and repository (`yobotn/keeprun`) are set. docs/releasing.md covers changing the domain.
2. Support plan pricing and SLA times.
3. Code signing provider and certificate.
4. **Named-pipe IPC with per-user identity** (security review, 2026-12-09). Replace the loopback port and the shared token for local clients with a named pipe whose ACL admits SYSTEM, Administrators and Keeprun Users, and identify each caller from the pipe. This ends token theft by another process listening on the port while the agent is down, makes removing someone from the group revoke them at once, and gives the audit log a user. The desktop app's Rust side proxies for the webview, which then holds no credential. **Shipped in 0.9.0:** `\\.\pipe\keeprun` with the token file's access list (groups of all users left out), owner checked by clients, a `Global\` mutex for one agent, pipe retried if squatted, CLI/MCP/desktop/tray on the pipe, webview proxied with no token and no `connect-src` to 127.0.0.1, changes logged with the Windows user. Each app event records the account (Events tab, `keeprun events`).
5. **Apps under their own accounts, not LocalSystem.** A per-app virtual account (`NT SERVICE\Keeprun-<id>`) or a configured user, with LocalSystem as an explicit, admin-only choice per app. Changes behaviour for apps that rely on SYSTEM rights, so it needs a migration and a release note.
6. **Release signing key** (done 2026-12-09). The updater key is a secret of the `release` environment, which only `v*` tags can use, and the installers job runs in it. Still to do once others get write access: a tag ruleset so only admins can create `v*` tags.
7. Run the elevated parts of the data-folder lockdown on a test VM before the next release: pre-created folder, planted token, junction under `logs`, existing install upgrade. The release smoke test checks owner and ACL after install.
8. **Named commands for demo and production in keeprun.json** (2026-12-14). Keeprun already finds the commands in package.json; keeprun.json is where a project names which one runs where. Today it has only `run` (one string), `tasks` and `port`, so a project cannot say "demo runs `npm run dev`, production runs `start.cmd`". Seen on a Next.js app: `kr add` on a developer machine picked the detected `start.cmd`, the project's production launcher, which built for production and switched the app to its empty production database, so the developer's login stopped working. Wanted: a run command per environment, for example `"run": { "demo": "npm run dev", "production": "start.cmd" }`, with tasks per environment the same way. `kr add` picks the one for the Keeprun environment it runs in (dev or prod), `kr detect` shows both and which is used, and a plain string keeps working as one command for every environment.
9. **Issues seen on the same first run** (2026-12-14).
   - `kr add .` takes `.` as the app name and fails with "App name needs at least one letter or digit." A path given as the name should mean the folder.
   - Apps run as LocalSystem, whose npm cache is empty, so a first `npm ci` downloads every package. On a slow connection it failed twice with ECONNRESET after 13 and 22 minutes. Reuse a shared package cache or the adding user's, or retry install steps on network errors.
   - `kr issue` said "No errors" right after a run had exited on `npm error ECONNRESET`, because the next restart attempt had already started. It should show the errors of the last failed run until a run succeeds.
   - `kr logs` printed lines of older runs after the newest run's "Started" line, so it was hard to tell which run failed.
   - The restart counter printed "attempt 1 of 5" for two failures in a row, once with a `kr restart` in between. Check whether a manual restart should reset it, and say so in the log.
   - While the app was still building, `kr status` reported "Running on http://localhost:61708", a port of a helper process, and only later the real port 3000. Prefer the configured PORT and say "starting" until it listens.
   - `kr add` stopped a copy of the app that was already running outside Keeprun without asking. Say so before adding, or ask.
