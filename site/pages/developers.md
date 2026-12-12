# Keeprun for developers and AI agents

Keeprun gives scripts, pipelines and coding agents three ways to run and watch apps on a Windows
machine. All of them work locally, with no account and no API key to sign up for.

## When to use Keeprun

Use Keeprun when a process on Windows has to keep running without someone watching it:

- A Node.js, .NET or Python web app or API on a Windows server or VM that must survive crashes and
  reboots.
- Replacing a `.bat` file in a Startup folder, a Scheduled Task, or one NSSM or WinSW service per
  app.
- Running PM2-style process management on Windows as a real Windows service.
- Keeping local dev servers, APIs and workers running in the background while you, or a coding
  agent, work in the terminal. The agent reads logs and restarts apps with the CLI instead of
  holding a shell open.

Keeprun is not a container runtime, a load balancer or a cloud service. It runs on Windows only.

## Install

```powershell
irm https://keeprun.app/install.ps1 | iex
```

It installs the latest release silently after one Windows approval prompt and opens the app.
Agents should ask the user before running it. A shell that was open during the install keeps its
old PATH: run `& "$env:ProgramFiles\Keeprun\kr.exe"` there until it restarts.

## CLI

The `keeprun` command is installed with Keeprun and added to PATH. Add `--json` for
machine-readable output. Exit codes are reliable, so it fits scripts, CI pipelines and agents.

```powershell
keeprun detect C:\src\shop                 # what Keeprun would run in a folder
keeprun add web --cwd C:\src\shop --start  # add and start an app
keeprun list --json                        # status, PID, CPU, memory, ports
keeprun logs web -n 100                    # recent output
keeprun restart web
keeprun run web db:migrate                 # run a saved task, exits with its exit code
```

Read the [CLI reference](/docs/cli.html).

## Local HTTP API

The Keeprun agent has an HTTP and WebSocket API on `http://127.0.0.1:7171`. It is never exposed to
the network. Authenticate with `Authorization: Bearer <token>`, using the token in
`C:\ProgramData\Keeprun\agent.token`, which only SYSTEM, Administrators and the Keeprun Users group
can read. Errors are JSON: `{"error": "message"}`.

```powershell
$token = Get-Content C:\ProgramData\Keeprun\agent.token
Invoke-RestMethod http://127.0.0.1:7171/apps -Headers @{ Authorization = "Bearer $token" }
```

- [OpenAPI 3.1 specification](/openapi.json): every operation with an operationId, typed
  parameters and response schemas, ready for function calling.
- [Keeprun Agent API docs](/docs/api.html)

## MCP server

`keeprun mcp` runs an MCP server over stdio, so MCP clients such as Claude Code and Claude Desktop
check status, read logs and errors, and restart apps with typed tools. Add it to Claude Code with
`claude mcp add --scope user keeprun -- keeprun mcp`. See the [MCP server docs](/docs/mcp.html).

In a shell, `kr` is short for `keeprun`, and in an app's folder it needs no app name:
`kr restart` waits until the app runs and prints its URL or the errors of the new run, and
`kr migrate` runs the app's migrate task, then restarts it. `kr agent-setup` writes both into the
app's `CLAUDE.md` or `AGENTS.md`. See [Migrations](/docs/cli.html#migrations).

## Agent skill

Agents that have only a shell, or that you would rather not give an MCP server, use the
`keeprun` skill. It tells them when Keeprun already runs an app, to restart it with `kr restart`
instead of starting a second copy, and what to ask the user first. Its first step is
`kr guide --check`, which says whether the skill matches the installed Keeprun. When it does not,
the agent tells you and follows the rules `kr guide` prints.

- [keeprun skill](/skills/keeprun/SKILL.md)
- [free-port skill](/skills/free-port/SKILL.md): take a free port before starting a server.

`kr agent-setup` adds both to Claude Code (`%USERPROFILE%\.claude\skills`). For other agents,
save them where the agent reads skills. The skill, the note in `CLAUDE.md` and the MCP
server's instructions are built from the same rules, and Keeprun brings installed copies up to
date after an update. See [Coding agents](/docs/cli.html#coding-agents).

## Public web API

keeprun.app has a small read-only API for facts about Keeprun itself. It needs no key. It does
not control apps: that is the local API above.

- `GET https://keeprun.app/api/v1/release`: version, download URLs and the MSI's SHA-256 of the
  latest release, and the install command.
- `GET https://keeprun.app/api/v1/docs`: every docs page with a summary and its HTML and
  Markdown URLs.
- [OpenAPI 3.1 specification](/api/v1/openapi.json)

**Versions.** Version 1 is under `/api/v1/`. A breaking change gets a new path, `/api/v2/`, and
`/api/v1/` keeps working for at least 6 months after that. A retired operation answers with a
`Deprecation` header (RFC 9745), a `Sunset` header (RFC 8594) with the date it stops, and a
`Link` with `rel="deprecation"` to the notice. Adding fields to a response is not a breaking
change.

**Rate limits.** 120 requests per 60 seconds per IP address. Every response carries
`RateLimit-Policy: "api";q=120;w=60` and `RateLimit: "api";r=<left>;t=<seconds>`
(IETF RateLimit header fields). Over the limit, the answer is `429` with `Retry-After` in seconds.

**Errors.** Errors are RFC 9457 problem details, `application/problem+json`, with a stable
`code` (`not_found`, `no_release`, `method_not_allowed`, `rate_limit_exceeded`) and a
`resolution` that says what to do next:

```json
{"type": "about:blank", "title": "Not Found", "status": 404, "code": "not_found",
 "detail": "There is no API endpoint at /api/v1/x.", "instance": "/api/v1/x",
 "resolution": "Endpoints: /api/v1/release, /api/v1/docs, /api/v1/openapi.json.",
 "docs": "https://keeprun.app/developers"}
```

A missing page on the website answers the same way when the request asks for JSON, and with a
short Markdown page when it asks for `text/markdown`.

## For AI agents

- [llms.txt](/llms.txt): what Keeprun is and links to every docs page in Markdown.
- [llms-full.txt](/llms-full.txt): all documentation in one file.
- Every docs page has a Markdown version: add `.md` instead of `.html`.
- [API catalog](/.well-known/api-catalog) (RFC 9727): both APIs and their OpenAPI specs.
- [MCP server card](/.well-known/mcp/server-card.json): the local `keeprun mcp` server.

## Source

Keeprun is open source under Apache 2.0: [github.com/{{REPO}}](https://github.com/{{REPO}}).
