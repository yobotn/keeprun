---
name: free-port
description: Get a free TCP port before starting any server or process that listens on a port (dev server, preview, test server, mock API, a second worktree), and find out what holds a port when one is "already in use" (EADDRINUSE). Use it instead of guessing 3000, 3001, 3002 or killing whatever holds the port.
---

<!-- free-port skill, shared by Keeprun and RigSweep. Keep both copies the same. -->

# Free ports

Several agents and apps share this Windows computer. Guessing a port, or ending whatever
holds one, breaks the other agents' servers and the user's own apps. Ask for a port instead.

## Before starting a server

1. Get a port. Use the first one that is available:
   - MCP tool `free_port` (Keeprun or RigSweep server). Pass `prefer` when the project
     usually takes a port, e.g. `{"prefer": 5173}`.
   - Shell: `kr port` (Keeprun) or `rigsweep --free-port` (RigSweep). Both print only the
     number; add `--json` for the full answer.
2. The answer is `{port, held_until, hold_secs, source}`. The port is held for you for
   `hold_secs` (5 minutes): no other agent gets it meanwhile. Start the server within that time.
3. Pass the port to the server: `PORT=<port>` in its environment, or the framework's flag
   (`--port <port>`, `-p <port>`). In PowerShell: `$env:PORT = kr port; npm run dev`.
4. Use the URL with that port in tests and in what you tell the user.

Do not scan for ports yourself, and do not change a project's fixed port in its files to
make room. If `free_port` fails, say so and stop.

## When a port is taken

- MCP tool `who_is_on_port` (Keeprun) or `port_owner` (RigSweep), or `kr ports <port>` /
  `rigsweep --port <port>` in a shell, says which process holds it.
- If Keeprun runs that process as an app, do not end it and do not start a second copy.
  Restart it with `kr restart <app>` (or `restart_app`) when it needs new code.
- Do not end a process you did not start. Take another port with `free_port`, or ask the user.

## Not for apps Keeprun runs

An app Keeprun runs gets its port from Keeprun (the PORT variable). Do not start it
yourself; its note in CLAUDE.md or AGENTS.md says how to restart it.
