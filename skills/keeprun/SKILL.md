---
name: keeprun
description: Keeprun runs the user's apps on this Windows computer (dev servers, APIs, workers) and keeps them running. Use it to start, restart, update or add an app, when an app crashed, fails or prints errors, to read an app's logs, and before running `npm run dev` or any server in a project folder, which Keeprun may already run.
---

<!-- keeprun skill, generated from Keeprun's crates/core/src/agent_rules.rs. Rules 555d7d84cd02. -->

# Keeprun

## First: is this skill up to date?

Run `kr guide --check 555d7d84cd02` once per session.

- It prints `Up to date.`: follow this skill.
- It prints that the skill is out of date: tell the user what it says, and follow the rules
  it prints instead of the ones below.
- `kr` is not found: try `keeprun guide --check 555d7d84cd02`. When neither runs, Keeprun is not
  installed here. Tell the user and offer to install it; only with their yes, run
  `irm https://keeprun.app/install.ps1 | iex` in PowerShell. Windows asks them to approve
  it once. It installs silently and opens the Keeprun app. Your shell keeps its old PATH:
  until the session restarts, run `& "$env:ProgramFiles\Keeprun\kr.exe"`. Without a yes,
  stop.
- Any other error (`guide` is not a command): Keeprun is older than this skill. Tell the
  user to update Keeprun, and check a command with `kr <command> --help` before using it.

## Apps

Keeprun runs the user's apps on this Windows computer: dev servers, APIs, workers. `kr` is
short for `keeprun`. In an app's folder, or a folder inside it, commands need no app name;
elsewhere add the app id. `kr list` shows every app, `kr status` the app here, and
`--json` gives the output of status, list, logs and the like as JSON. Every command:
`kr --help`. How a project installs, builds and runs stands in its `keeprun.json`: change
commands there, and check them with `kr check`.

## Rules

Before starting a project's server, run `kr status` in its folder. When Keeprun runs the
app:
Do not start it yourself (`npm run dev` or similar): a second copy fights over the port, its
errors never reach Keeprun, and Keeprun ends it.

- Restart, e.g. after changing code, config or dependencies: `kr restart`. It waits
  until the app runs and prints its URL, or the errors of the new run.
- Database migrations: `kr migrate` runs the app's migrate task, then restarts it.
  `kr status` says when a migration is needed.
- New commits on the remote: `kr update` pulls (fast-forward only), then runs the
  project's own update command, or else the install, build and migrate tasks the
  change needs, and restarts. `kr status` says when the build is behind the code.
- Port and address: Keeprun sets PORT. Read it and HOST (defaults 3000 and
  0.0.0.0), never fix a port in scripts or code (`next start -p 3000` ignores
  PORT), and stop with an error when the port is taken. `kr status` says when
  the app listens elsewhere.
- A server of your own (tests, a preview, a second worktree): take its port from
  `kr port` (prints the number; `$env:PORT = kr port`), never try 3000, 3001...
  Keeprun holds it for 5 minutes. `kr ports 3000` says what holds a port.
- Errors as a fix prompt: `kr issue`
- Logs: `kr logs` (add `-f` to follow)
- Installed as a service, Keeprun runs the app as LocalSystem, not as you. Programs
  that refuse administrator rights (postgres.exe; pg_ctl works) and per-user installs
  or logins fail there even when they work in your terminal.
- Only when the user asks: remove apps (`kr rm`), change or show variables
  (`kr env`), add apps (`kr add`) or run commands in an app (`kr run`). Never print
  secret values.
