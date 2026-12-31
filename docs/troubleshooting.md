# Troubleshooting

**"Cannot reach the Keeprun service at \\.\pipe\keeprun."**
Start **Keeprun Agent** in `services.msc`, or run `net start KeeprunAgent` as Administrator.
If it stops right away, read `C:\ProgramData\Keeprun\agent.log`.

**"Your Windows account may not use the Keeprun agent."**
An Administrator runs `net localgroup "Keeprun Users" <you> /add`. Sign out and in again.

**"Another program is posing as the Keeprun agent."**
A program other than the service created the pipe `\\.\pipe\keeprun`, so Keeprun did not
connect. Restart **Keeprun Agent**. If the message stays, `agent.log` says the pipe is held:
find the program with Sysinternals `handle -a \pipe\keeprun` and end it.

**"Cannot read the agent token at C:\ProgramData\Keeprun\agent.token."**
A script that uses the port needs the token. Run it as a member of Keeprun Users or as
Administrator.

**"Port 3000 is in use by node.exe (PID 4120)."**
Another process holds the port set in `PORT`. Stop it (`taskkill /PID 4120`) or change `PORT`
in the Environment tab.

**"Another copy is running outside Keeprun."**
Something else started the same app, for example `npm run dev` in a terminal or a coding
agent. Keeprun checks every 10 seconds for a process outside Keeprun that listens on a port and
runs a file from the app folder. Once Keeprun has seen the app run, only processes that run
the app's own command or hold its port count, so dev tools such as Prisma Studio or Storybook
started from the folder are left alone. Click **End it** on the Overview tab, or start the app in
Keeprun, which ends the copy first. **Tell coding agents** adds a note to the app's
`CLAUDE.md` (or `AGENTS.md`) so agents use `keeprun logs` and `keeprun restart` instead of
starting their own copy.

**An app works in my terminal but not in Keeprun.**
The service runs as LocalSystem with the machine PATH. Use full paths in the command (the
detector does this), and set variables your terminal profile normally sets in the
Environment tab. `keeprun detect <folder>` shows the paths Keeprun would use.

**"Cannot sign in as CONTOSO\web-app$."**
The app is set to run as a managed service account this server may not use. On the server, as
administrator, run `Test-ADServiceAccount web-app`. When it says False, a domain administrator
allows the server to use the account, then `Install-ADServiceAccount web-app` runs on the server.

**Dependencies are not installed (no `node_modules`).**
The Add dialog offers "Install dependencies first": it runs the app's `install` task, then
starts the app when the install succeeds. For an app already added, run the `install` task in
the Tasks tab. A `keeprun.json` without `install` has none: add it there.

**"keeprun.json was ignored because it is not valid."**
The message names the field. `install`, `build`, `migrate` and `update` go next to `run`, not under
`tasks`. `keeprun check` in the project folder shows every mistake. Until it is fixed, the app keeps
running and does not update.

**An app is Failed.**
It crashed more times in a row than "Max restarts" allows. Read the Logs tab, fix the cause,
then click Start. To retry forever, set Max restarts to 0.

**The restart count starts over ("attempt 1 of 5" again).**
A run that lasted more than 60 seconds resets the count, even if it then failed: the limit is
for crash loops. A start or restart by hand resets it too. The log says which one happened.

**A first `npm ci` or `npm install` fails with ECONNRESET.**
The service runs apps as LocalSystem, whose npm cache starts empty, so the first install
downloads every package. Keeprun gives npm more retries with longer waits
(`npm_config_fetch_retries=6`, timeouts of 20 to 120 seconds) unless the app's environment sets
them. On a slow or flaky connection, run the install once as a task before starting the app.

**A secret shows an error after moving the database.**
DPAPI secrets can only be decrypted by the account (and machine) that encrypted them. The agent
leaves such an app out of the list, and `agent.log` names it. Move the database back to the
computer it came from, or remove the app there and add it again here.

**Run the agent in a terminal to debug.**
```powershell
net stop KeeprunAgent
keeprun-agent run --env prod     # Administrator terminal. Ctrl+C stops it and its apps.
net start KeeprunAgent
```
