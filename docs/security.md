# Security model

| Topic | Design |
|---|---|
| Network exposure | The API is served on the named pipe `\\.\pipe\keeprun`, which refuses remote clients, and on 127.0.0.1. Remote management is planned for v2 with TLS and AD / Entra ID. |
| Desktop app, CLI and MCP | They use the pipe and never read the token. Windows checks the caller's account against the pipe's access list: SYSTEM, Administrators, **Keeprun Users** and the installing user, the same accounts that can read the token. Groups of all users are never admitted. Clients only get read and write access, not the right to create pipe instances. |
| Impostor agents | The agent creates the first pipe instance, so it never shares the name. Clients check that the pipe is owned by SYSTEM or Administrators before sending anything, so a program a user starts while the service is stopped cannot pose as the agent. A program holding the name does not stop the agent: apps keep running and the agent takes the pipe once it is free. A `Global\` mutex, which standard users cannot create, keeps a second agent from starting. |
| Authentication on the port | 256-bit random token in `agent.token`, for scripts. Compared in constant time. |
| Token access | File ACL: SYSTEM, Administrators, the **Keeprun Users** group and the installing user. Inheritance is removed. `keeprun-agent rotate-token` replaces it. |
| Data folder | `C:\ProgramData\Keeprun` is owned by Administrators, with no access inherited from ProgramData. At every start, the agent removes links and anything another user owns. |
| Browser access | CORS allows only the Tauri app origins (plus the Vite dev server in dev). A web page cannot call the API, and it cannot read the token anyway. |
| Secrets | Env values marked secret are encrypted with Windows DPAPI under the agent account before they reach the database. The API returns them to authenticated clients so they can be edited. |
| Process isolation | Each app runs in its own Job Object. Stop or an agent crash ends the whole tree. |
| Service account | LocalSystem. Apps inherit it. Running apps as other accounts is planned (see below). |

## Not in v1

- **Per-app "Run as" account.** It needs stored passwords or gMSA support and
  `CreateProcessAsUser`, which deserve their own design and review. Until then, run apps that
  need fewer rights through a wrapper they already support, or host them on a dedicated VM.
- **Accounts for token callers.** Each app's events, `keeprun events` and `agent.log` name the
  Windows account behind every change made over the pipe (`CONTOSO\jdoe`). Changes made over
  the port show no account (`token holder` in `agent.log`), as every script shares the token.
