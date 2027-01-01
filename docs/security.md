# Security model

| Topic | Design |
|---|---|
| Network exposure | The API is served on the named pipe `\\.\pipe\keeprun`, which refuses remote clients, and on 127.0.0.1. Remote management is planned for v2 with TLS and AD / Entra ID. |
| Desktop app, CLI and MCP | They use the pipe and never read the token. Windows checks the caller's account against the pipe's access list: SYSTEM, Administrators, **Keeprun Users** and the installing user, the same accounts that can read the token. Groups of all users are never admitted. Clients only get read and write access, not the right to create pipe instances. |
| Impostor agents | The agent creates the first pipe instance, so it never shares the name. Clients check that the pipe is owned by SYSTEM or Administrators before sending anything, so a program a user starts while the service is stopped cannot pose as the agent. A program holding the name does not stop the agent: apps keep running and the agent takes the pipe once it is free. A `Global\` mutex, which standard users cannot create, keeps a second agent from starting. |
| Authentication on the port | 256-bit random token in `agent.token`, for scripts. Compared in constant time. |
| Token access | File ACL: SYSTEM, Administrators, the **Keeprun Users** group and the installing user. Inheritance is removed. `keeprun-agent rotate-token` replaces it. |
| Who gets access | Whoever may use the agent can make it run any program as LocalSystem, so members of **Keeprun Users** and the installing user are as powerful as administrators. The group saves an elevation prompt. It is not a lower level of rights. |
| Data folder | `C:\ProgramData\Keeprun` is owned by Administrators, with no access inherited from ProgramData. At every start, the agent removes links and anything another user owns. |
| Browser access | CORS allows only the Tauri app origins (plus the Vite dev server in dev). A web page cannot call the API, and it cannot read the token anyway. |
| Secrets | Env values marked secret are encrypted with Windows DPAPI under the agent account before they reach the database. The API returns them to authenticated clients so they can be edited. |
| Process isolation | Each app runs in its own Job Object. Stop or an agent crash ends the whole tree. |
| Service account | LocalSystem. Apps inherit it, unless they are set to [run as another account](cli.md#run-as-another-account): NetworkService, LocalService or a managed service account. No passwords are stored. |
| Apps with their own account | The agent starts a helper that signs in and creates the process with that account's token, environment and desktop, inside the app's job. The app shares no console with the agent and gets only its output handles. The app's tasks use the same account. A failed sign-in starts nothing. |
| Limits of the built-in accounts | NetworkService and LocalService are shared: programs that use the same one can reach each other's processes and files. Windows also lets services impersonate callers, which known attacks turn into full control. They limit mistakes and simple attacks. Use a managed service account to keep apps apart, and a separate server for code you do not trust. |
| Write access for an app's account | The command Keeprun suggests lets the account change the whole app folder, its `.git` too. Updates and Git checks you ask for run as the signed-in user, and automatic updates as the app's own account. Keeprun turns off hooks, fsmonitor and ext transports for its own Git commands, but other settings in `.git\config`, such as a credential helper, can still name a program, and Git in your own terminal runs hooks. For an app you do not trust, give write access only to its data folder. The access stays after the app gets another account, until it is [taken away](cli.md#run-as-another-account). |

## Not in v1

- **Run as an account with a password.** Keeprun would have to store it. Use a managed service
  account.
- **Accounts for token callers.** Each app's events, `keeprun events` and `agent.log` name the
  Windows account behind every change made over the pipe (`CONTOSO\jdoe`). Changes made over
  the port show no account (`token holder` in `agent.log`), as every script shares the token.
