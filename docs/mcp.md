# MCP server

`keeprun mcp` runs a [Model Context Protocol](https://modelcontextprotocol.io) server over stdio.
Coding agents and MCP clients such as Claude Code, Claude Desktop, Cursor and VS Code check app
status, read logs and errors, and restart apps with typed tools instead of a shell.

It talks to the local agent over its named pipe as your Windows account, like the CLI, so there
is no token to hand it and no new port or service.
Environment variable values are never returned, only their names.

## Add it to a client

Claude Code, for every project:

```powershell
claude mcp add --scope user keeprun -- keeprun mcp
```

Other clients take the same command in their MCP settings:

```json
{
  "mcpServers": {
    "keeprun": { "command": "keeprun", "args": ["mcp"] }
  }
}
```

The client starts the server in the project folder. Tools that take an app default to the app
whose folder holds that folder, so an agent working in `D:\code\shop` reaches the `shop` app
without naming it.

## Tools

| Tool | What it does |
|---|---|
| `list_apps` | Every app with state, URL, folder, command and current errors |
| `app_status` | State, URL, ports, CPU, memory, restarts, errors, health check, env variable names, tasks, copies running outside Keeprun, `migration_needed` when the database needs migrating, `build_needed` when the code changed since the last build, and the last update with why it stopped |
| `read_logs` | Recent output, with `tail`, `errors_only` (errors and their stack traces, not every stderr line) and `search` |
| `get_errors` | Errors the app printed while running, as a ready fix prompt |
| `list_events` | Started, stopped, crashed, restarted, config changed |
| `free_port` | A free port for a server the agent starts itself, held for 5 minutes so no other agent gets it. `prefer` takes a port the project usually uses. See [Free ports](#free-ports) |
| `who_is_on_port` | Which process listens on a port, its addresses, and the Keeprun app it belongs to, plus the ports `free_port` holds |
| `start_app` | Start, end copies running outside Keeprun, and wait until it runs |
| `stop_app` | Stop the app and its process tree |
| `restart_app` | Restart and wait until it runs. Returns the first output of the new run |
| `add_app` | Add an app from a folder, or clone a Git URL first (`dir`, `branch`). Uses the project's `keeprun.json`, or detection without one; `mode` picks its commands when it names them per mode (default: the user's `keeprun mode`). Never prompts for credentials. `start` defaults to false, and is skipped when a copy of the app already runs outside Keeprun. Only with `--allow-tasks` |
| `migrate_app` | Run the app's migrate task, then restart it. Returns the task output and the new run |
| `update_app` | Bring the app to the newest code, as `keeprun update` does: pull (fast-forward only), run the install, build and migrate steps the change needs, restart. Never prompts for credentials and never discards local changes. Returns what was done, the output and the state. Only with `--allow-tasks` |
| `run_task` | Run a saved task and return its output. Only with `--allow-tasks` |

## Options

```text
keeprun mcp                  Read tools plus start, stop, restart and migrate
keeprun mcp --read-only      Only status, logs, errors, events and ports (free_port only holds a port)
keeprun mcp --allow-tasks    Also run saved tasks (build, migrate, test), update and add apps
keeprun mcp --env dev        Use the dev agent
```

`migrate_app` runs only the app's saved migrate task, and never one that creates, resets or rolls
back migrations. See [Migrations](cli.md#migrations). Adding and updating apps
needs `--allow-tasks`, because the commands and the code of the project then run. Removing apps, changing
variables and running arbitrary commands are not available through MCP. Use the desktop app or
the CLI for those.

`keeprun agent-setup` in an app folder adds this server and the `free-port` skill to Claude Code
and writes a note to the app's `CLAUDE.md` or `AGENTS.md`. Agents that only have a shell use `kr restart` and
`kr migrate` from that note.

## Free ports

Agents start servers of their own: tests, previews, a second worktree. Trying 3000, 3001 and
so on collides with other agents and with the apps Keeprun runs. `free_port` (or `kr port` in a
shell) hands out a port and holds it in the agent service for 5 minutes, so two agents asking
at the same time never get the same one, and an app set to `PORT=auto` skips it too. Ports
other apps are set to are skipped as well.

```json
{ "port": 3002, "held_until": 1765330000, "hold_secs": 300, "source": "keeprun" }
```

`held_until` is Unix time in seconds. RigSweep's `free_port` answers with the same fields, and
asks Keeprun when it runs, so agent instructions work with either. At most 64 ports are held
at once.

`keeprun agent-setup` also adds the `free-port` skill to Claude Code
(`%USERPROFILE%\.claude\skills\free-port\SKILL.md`), which tells agents to take a port
before starting a server. The skill is in the repository at `skills/free-port/SKILL.md` for
other agents.

For agents without MCP, the `keeprun` skill (`skills/keeprun/SKILL.md`, also added by
`agent-setup`) says the same as this server's instructions, with `kr` commands. See
[Coding agents](cli.md#coding-agents).

## Why use it

An agent that starts `npm run dev` itself starts a second copy of an app Keeprun already runs.
The copy fights over the port, and its errors never reach Keeprun. With the MCP server the agent
reads the logs and restarts the app Keeprun runs. The server tells clients this when they
connect.
