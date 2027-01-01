# Keeprun CLI

`keeprun` talks to the local agent. Add `--env dev` to use the dev agent. `--json` gives
machine-readable output, with secrets masked, for the commands that show something and for start,
stop and restart. The others refuse it.

`kr` is the short name: installed Keeprun puts `kr.exe` next to `keeprun.exe`. In an app's
folder, or a folder inside it, commands that take an app need no app name, and words such as
"the app" are skipped, so `kr restart`, `kr restart the app` and `keeprun restart hr-portal` do
the same thing from `C:\Users\me\apps\hr-portal`.

```text
keeprun status [app]                   The app here: state, URL, errors, each process with
                                       its CPU and memory, and whether its
                                       database needs migrating. Elsewhere: agent,
                                       environment and data folder
keeprun list                           Apps with status, PID, CPU, memory and ports
keeprun detect [folder] [--mode m]     What Keeprun would run in a folder

keeprun init [folder]                  Write keeprun.json from what Keeprun detects
keeprun check [folder] [--mode m]      Is the project ready for a server? Exit code 1 when not
    [--fresh [--env-file f]            Also clone the last commit into a temporary folder,
     [--timeout 180]]                  install, build and start it. See playbook.md

keeprun add [name] [--cwd <folder>]    Add an app. Without a command, the best detected one.
                                       A folder in place of the name (keeprun add .) is --cwd.
                                       If a copy of the app already runs outside Keeprun, it
                                       says so, and --start then leaves the app stopped.
    [-e KEY=VALUE]... [--env-file f]   Variables, and an env file read on every start. Without
    [--no-env-file]                    --env-file the folder's .env is linked, else its first
                                       .env.* file that is not a template like .env.example.
    [-t tag]... [--restart never|on-failure|always] [--no-autostart] [--start]
    [--port n|auto]                    Sets PORT. auto picks a free port on every start.
                                       Defaults to the detected port.
    [--mode m]                         The mode, when keeprun.json names commands per mode.
                                       Defaults to the one set with keeprun mode.
    [-- <command line>]
keeprun add <git url> [name]           Clone the repository, then add it as above. Git uses
    [--dir <folder>] [--branch <b>]    this computer's credentials and may prompt. The clone
                                       goes to <clone folder>\<repo name> unless --dir is given.
keeprun clone-dir [folder|default]     Show or set the clone folder (default %USERPROFILE%\apps).
                                       The desktop app's Preferences set the same folder.
keeprun mode [name|none]               Show or set the mode new apps are added in, e.g. demo on
                                       a developer's machine and production on a server.

keeprun set <app> [--name] [--cwd] [--command] [--restart] [--max-restarts n] [--watch-errors false]
                  [--autostart true|false] [--tags a,b] [--port n|auto, 0 removes it]
                  [--env-file .env.local, none unlinks it]
                  [--health /health, none removes it] [--health-restart true|false]
                  [--before-start <task>, none turns it off]
                  [--auto-update now|03:00|none] [--stop-to-build true|false]
                  [--update-task <task>, none turns it off] [--update-self-restart true|false]
                  [--run-as NetworkService|LocalService|DOMAIN\name$, none for LocalSystem]
                  [--from-file [--mode m]]  Use what the project's keeprun.json says now
keeprun env <app>                      Show variables (secrets masked, --reveal to show), the
                                       env file keys, and keys changed since the app started
keeprun env <app> -e K=V [--secret]    Set variables
keeprun env <app> --unset K            Remove a variable
keeprun env <app> --import .env        Copy a file's values into Keeprun

keeprun start|restart <app> [--no-wait]  Waits until the app runs, then prints its URL, or the
                                       errors and output of a run that did not stay up
                                       (exit code 1)
keeprun stop <app>
keeprun migrate <app> [--no-restart]   Run the app's migrate task, then restart the app, or
                                       start it when it failed on the missing migration
keeprun migrate <app> --dismiss        The database is up to date: clear the notice
keeprun tasks <app>                    The app's commands as you type them (kr start,
                                       kr build), and the last run
keeprun tasks <app> --add <name> -- <command>
keeprun tasks <app> --rm <name>
keeprun run <app> <task>               Run a saved task. Shows output, exits with its exit code.
keeprun run <app> -- <command line>    Run a command once in the app folder with the app env
kr <task>                              Run a saved task of the app in the current folder.
                                       Built-in commands win: a task named update runs only
                                       with kr run update.
keeprun logs <app> [-n 200] [-f]       Recent lines of this run, -f to follow
                   [--previous]        The run before this one, such as after a crash
keeprun update <app> [--no-restart]    Bring it to the newest code: fast-forward its Git
    [--no-migrate]                     branch, then run its install task when dependencies
                                       changed, its build task when it has one, its migrate
                                       task when migrations changed, and restart it. An app
                                       with its own update command runs that instead. Never
                                       merges. `keeprun pull` is the same command.
keeprun issue <app>                    Errors the app printed while running, as a prompt for a coding agent
keeprun issue <app> --clear            Dismiss them
keeprun events [app] [-n 30]           Started, stopped, crashed, restarted, config changed, and by whom
keeprun port [--prefer 5173] [--for x]  A free port for a server you start yourself. Prints
                                       only the number and holds it for 5 minutes, so no
                                       other agent gets it. See mcp.md#free-ports
keeprun ports [port]                   Who listens on which port: process, PID, address and
                                       the Keeprun app, plus the ports held by keeprun port
keeprun mcp [--read-only] [--allow-tasks]  MCP server for coding agents, see mcp.md
keeprun agent-setup <app> [--no-mcp]   Tell coding agents to use Keeprun: a note in the app's
                                       CLAUDE.md or AGENTS.md, and the keeprun and free-port
                                       skills and the MCP server in Claude Code when it is
                                       installed. --no-mcp skips only the MCP server
keeprun guide [--check <hash>]         What coding agents are told, see Coding agents below.
                                       --check says whether a skill is up to date
keeprun rm <app>                       Remove a stopped app
```

Examples:

```powershell
keeprun add --cwd C:\Users\me\apps\hr-portal --tag finance --start
keeprun add reports --cwd C:\Users\me\apps\reports -e PORT=8080 -- python -m uvicorn main:app --port 8080
keeprun add https://github.com/acme/hr-portal.git --branch main --start
keeprun add git@github.com:acme/api.git api --dir C:\Users\me\apps\api
keeprun env hr-portal -e DB_PASSWORD=... --secret
keeprun logs hr-portal -f
keeprun run hr-portal db:migrate
kr restart                                  # the app in the current folder
kr migrate                                  # migrate, then restart
$env:PORT = kr port; npm run dev            # a server of your own on a free, held port
keeprun list --json | ConvertFrom-Json | Where-Object state -eq failed
```

## Coding agents

Agents with only a shell use Keeprun through `kr`. Three texts tell them how: the note
`agent-setup` writes to an app's `CLAUDE.md` or `AGENTS.md`, the `keeprun` skill, and the MCP
server's instructions. All three are built from one list of rules in
`crates/core/src/agent_rules.rs`, so they always agree, and `kr guide` prints them.

The skill is `skills/keeprun/SKILL.md` in the repository, for agents other than Claude Code.
It names the rules it was made with, and its first step is `kr guide --check <hash>`. When
the installed Keeprun tells agents something else, the agent says so to the user and follows
what `kr guide` prints.

Installed copies follow Keeprun on their own. After an update, the next `kr` command or the
desktop app brings the skills in `%USERPROFILE%\.claude\skills` and the note in every app
folder that has one up to date. It adds no note or skill that was not there.

## Project settings file

`keeprun.json` in the project root says how to run the project, by the same names in every
language. It is the one place for these commands: nobody has to know which `.bat` file or script
does what. `keeprun init` writes it.

```json
{
  "run": "npm run start",
  "install": "npm ci",
  "build": "npm run build",
  "migrate": "npm run db:migrate",
  "tasks": { "seed": "node seed.js" },
  "port": 3000
}
```

| Field | Meaning | When it runs |
|---|---|---|
| `run` | Starts the app. | Every start, restart and reboot |
| `install` | Installs the packages. | In an update, when they changed |
| `build` | Builds the app. | In every update |
| `migrate` | Applies pending database migrations. | In an update, when one was added or changed |
| `update` | The project's own way to update, in place of the three above. See [Your own update command](#your-own-update-command). | In every update |
| `tasks` | Any other command, by name. | Only when you run it |
| `port` | The port the app listens on. Sets PORT, unless the linked env file sets PORT: the file wins, so editing it there takes effect. | |

All fields are optional. With a file, the app's tasks are the ones it names. What Keeprun finds in
the project otherwise is listed apart, and never runs by itself. A command Keeprun does not know,
or a step under `tasks`, is an error that says what to change.

**Programs.** A first word that is a file in the project folder (`start.cmd`) stays as written. Any
other program is looked up on PATH and saved with its full path, so it works for the service. In a
Python project, `python`, `pip` and the programs of its packages (`uvicorn`, `alembic`) are those
of its virtual environment: `.venv`, `venv` or `env`. `"install": "pip install -r requirements.txt"`
makes `.venv` when there is none. `uv sync` works too.

**Later changes.** An update reads the pulled file and takes over what changed in it: a new `build`
command runs in that same update, and a task the file no longer has goes. A command you changed in
Keeprun stays, until the file changes that same command. The port and the account the app runs as
never change this way. When the file has a mistake, the update stops before it runs anything, and
the app keeps running as it was. `keeprun set <app> --from-file` takes over everything in the file
now, and is how an app added before the project had one starts to follow it. When the file is
deleted, the app keeps its settings.

`keeprun check` finds mistakes in the file before it ships. The [playbook](playbook.md) has the
rules.

### What a task is for

`run`, `install`, `build` and `migrate` mean the same in every project. A task can say what it does:

```json
{
  "run": "node server.js",
  "tasks": {
    "import": { "command": "npm run import", "about": "Rebuilds the database from output/raw" },
    "seed": "node seed.js"
  }
}
```

The desktop app, `keeprun tasks <app>` and the MCP server show the text next to the task. An update
takes over a changed text like a changed command.

### Commands per mode

The same project often runs one way on a developer's machine and another on a server. Every
command, also the `command` of `update`, can name one per mode instead of one for all:

```json
{
  "run": { "demo": "npm run dev", "production": "start.cmd" },
  "install": "npm ci",
  "tasks": { "seed": { "demo": "npm run seed" } }
}
```

Mode names are yours: `demo`, `production`, `staging`. Keeprun takes the commands of the mode
given with `keeprun add --mode <name>`, or else of the mode set once for your account with
`keeprun mode <name>` (also used by the desktop app and the MCP server). A plain string is the
command for every mode. A step or task with no command for the mode is left out, and `keeprun add` says
so. When the file names several modes and none is chosen, `keeprun add` stops and lists them: it
never picks one for you, because the wrong one can, say, point an app at its production
database. A file that names only one mode needs no choice. `keeprun detect` shows the modes and
the one in use. The app stays in its mode: an update takes that mode's commands from the file.

## Tasks

Tasks are one-off commands such as migrations, seeds or installs. `keeprun add` and the desktop
app save the ones they detect (for example `db:migrate` and `seed` from `package.json`,
`manage.py migrate` for Django) but never run them on start. A task runs in the app folder with
the app's environment, secrets included, under the agent account. It does not start or stop the
app. One task runs at a time per app. Ctrl+C during `keeprun run` stops the task.

Task output also appears in `keeprun logs`, marked as task output.

Under the installed service the agent account is LocalSystem, not you. It has none of your
account's Git sign-in, SSH keys, npm login or per-user programs. Keeprun checks every 10 seconds
for what would make a task or a start fail under that account, and shows it on the app's
Overview tab and as `notices` in the API before anything runs:

- **The folder is gone or not reachable.** A drive letter mapped for your own account does not
  exist for the service.
- **A command's program is not found.** The first word of the app's command or of a saved task
  is not in the app folder or on the service's PATH.
- **Git refuses the repository.** Another account owns the folder, so `git` in a task fails
  with "dubious ownership". Shown for apps with their own update command, or a command that
  names `git`, with the `git config --system --add safe.directory` line that fixes it.
- **The app's own account has too few rights on the folder.** Shown with the `icacls` line that
  gives it access. Keeprun never changes access rights itself.
- **Another program holds the app's port**, while the app does not run.
- **Every user can change the folder**, which the service runs as LocalSystem. **Dismiss** moves
  this one to the **Dismissed** line on the Overview tab, for you on this computer. It changes
  nothing about the access, and shows again when the folder or the group does.

## Run as another account

Under the installed service, an app runs as LocalSystem, with full control of the computer. An app
that needs less gets another account, under **Runs as** in Settings or with `keeprun set`:

```powershell
keeprun set hr-portal --run-as NetworkService
keeprun set hr-portal --run-as CONTOSO\hr-portal$
keeprun set hr-portal --run-as none                 # back to LocalSystem
```

| Account | On this computer | On network folders |
|---|---|---|
| LocalSystem (default) | Full control | The computer's account, `DOMAIN\SERVER$` |
| `NetworkService` | Few rights, shared by every program that uses it | The computer's account, `DOMAIN\SERVER$` |
| `LocalService` | Few rights, shared by every program that uses it | None |
| `DOMAIN\name$` | Few rights, of its own | Its own account |

`DOMAIN\name$` is a group managed service account (gMSA): Windows keeps its password, so nobody
types or stores one. A domain administrator creates it and allows the server to use it. Then
`Install-ADServiceAccount` runs once on the server. Accounts with a password are not supported.
Keeprun has no automatic test for managed accounts, as they need a domain.

- **The folder.** The account needs access to the app folder. Keeprun shows the command that gives
  it when it is missing.
- **Going back.** The access stays when the app gets another account. `keeprun set` prints the
  command that takes it away, such as `icacls "C:\apps\web" /remove:g "*S-1-5-20"`. Run it: until
  then, the old account can still change what the app runs.
- **Tasks, the task before start and `keeprun run`** use the same account. Otherwise an app that can
  change its own folder could have a task run its code with more rights.
- **Programs and settings.** The account has its own profile, so npm's cache starts empty, and
  a program installed for one user only is not found.
- **When the sign-in fails**, the app does not start. It never falls back to LocalSystem.
- `keeprun.json` cannot set it: a repository does not choose its own rights.

## Migrations

Keeprun never migrates on its own: an app that crashes on start would run its migrations again
on every restart. It tells you when a migration is needed, and runs it when you ask.

- **When one is needed.** The Overview tab, `keeprun status` and the MCP server's `app_status`
  show it when the app prints an error that means the schema is behind, such as Django's
  "You have 3 unapplied migration(s)", `relation "users" does not exist` from PostgreSQL, Prisma's
  "does not exist in the current database" or SQLite's `no such table`. They also show migration
  files added since the last successful migrate run, for example after a pull. The first check
  of an app records the files it has. A migration applied from a terminal still shows: dismiss
  it with `keeprun migrate <app> --dismiss` or **Dismiss**.
- **The migrate task** is the saved task named `migrate`, or else the first one whose name or
  command applies migrations: `prisma migrate deploy`, `manage.py migrate`, `alembic upgrade`,
  `dotnet ef database update`, `knex migrate:latest` and similar. A task that creates, resets or
  rolls back migrations (`prisma migrate dev`, `makemigrations`, `migrate:rollback`) is never
  picked. `keeprun tasks <app>` names the one it uses.
- **Migrate and restart.** `keeprun migrate <app>`, **Migrate and restart** on the Overview tab
  and the MCP tool `migrate_app` run that task with its output, then restart the app. When the
  task fails, the app is left as it is.
- **On update.** `keeprun update` and **Update and restart** run the migrate task before the
  restart when the pull changed a migration. See [Updates](#updates).
- **Before every start.** For a dev app whose database should always be current,
  `keeprun set <app> --before-start migrate` (or **Task before start** in Settings) runs the
  task before each start, restart and agent start. The app starts only when it succeeds. It does
  not run when Keeprun restarts the app after a crash.

## Updates

One chain brings an app to the newest code, the same from the CLI, the Overview tab and the
schedule an app opts into: pull, install, build, migrate, restart. It stops at the first step
that fails. Keeprun never merges, rebases, commits or
pushes: the pull is a fast-forward, and a branch with local changes or its own commits is
reported, not touched.

- **What runs.** `keeprun update <app>` and **Update and restart** fast-forward the branch,
  then run `install` when a lockfile or other dependency list changed, `build` when the app has
  one, `migrate` when a migration changed, and restart the app when it runs. The Tasks tab and
  `keeprun tasks <app>` show which commands these are. Each task shows in the app's task log. Git runs as you, with your credentials, in the
  desktop app or the CLI. The steps after the pull run in the agent, so
  closing the terminal or the desktop app does not stop them.
- **After a failed step.** The app runs on as it was. Keeprun knows the commit of the last update
  that finished, so the next `keeprun update`, or **Try again** on the Git row, runs everything
  that is still owed, the install and the migration included. An app that does not stay up on
  the new code is a failed update too.
- **Your own command instead.** A project that knows how it updates names one command, and
  Keeprun runs that in place of install, build and migrate. See
  [Your own update command](#your-own-update-command).
- **The build task** is `build` in `keeprun.json`. For an app without the file, it is the saved
  task named `build`, or else the first one whose name or
  command says it builds: `npm run build`, `dotnet build`, `vite build` and similar. Watchers,
  dev servers and checks (`build:watch`, `build:dev`, `lint`) are never picked. The Add app
  dialog saves an app's `build` script as a task. A development server (`npm run dev`,
  `next dev`, a watcher, or an npm script that runs one) builds as it runs: an update never
  runs its build task, and its build is never behind.
- **Build needed.** When a build task ran through Keeprun, Keeprun remembers the commit it
  built. When the checked-out commit differs later, after a pull from Keeprun or from a
  terminal, the Overview tab, `keeprun status` and the MCP server's `app_status` say the build
  is behind the code, and offer **Build and restart**. The first look at an app only records
  the commit: Keeprun cannot know what was built before it. An app built from a terminal still
  shows the notice: **Dismiss** marks it as built. An app without a build task, or whose
  folder is not a Git repository, has no build notice.
- **Automatic updates** are off, and a setting of each app: `keeprun set <app> --auto-update
  now`, `--auto-update 03:00` or `none`, or **Automatic updates** in Settings. With `now`, the
  app updates as soon as a check finds new commits on its remote branch. With a time of day,
  it updates within the hour after that time when there are new commits or the build is
  behind the code, once a day, which is
  the right choice for a production app: a predictable window, and a restart that bothers
  nobody. The agent does the work, so nobody has to be signed in: it checks such apps every 15
  minutes, as the account the app runs as. The Events tab and the Overview tab say what an
  update did or why it stopped, and the desktop app sends a Windows notification while it runs.
  Git must be installed for all users of the computer.
- **Automatic updates from a private repository.** The agent has no Git sign-in. Give the app a
  read-only access token for its repository, such as a fine-grained GitHub token with read access
  to **Contents**, as the secret variable `KEEPRUN_GIT_TOKEN`: in the app's Settings, or with
  `keeprun env <app> --secret --set KEEPRUN_GIT_TOKEN=<token>`. It is stored encrypted, like every
  secret. Keeprun sends it only to the host of the app's remote, over https, and does not pass it
  to the app or its tasks. A host that wants a user name too takes `name:token`. Without a token,
  or with an SSH remote, the app says so on its Overview tab, and the desktop app does its
  updates while it runs, with your sign-in.
- **While it builds.** A .NET, Rust or Go app is stopped for its build and started again, since
  Windows locks a program that runs. Any other app keeps running during the build and restarts once
  the chain is done, so a failed step leaves it on the code it runs. Some tools, Next.js among
  them, write the new build over the files the running app serves, which breaks it until the
  build ends, and leaves it broken when the build fails. For such an app turn on **Stop the app
  while an update builds it** in Settings, or `keeprun set <app> --stop-to-build true`: the
  update stops the app before the build and starts it again afterwards, also when the build
  fails. The app is down for the build, so pair it with a timed update at a quiet hour. A build
  task that writes next to the running build (Next.js: `NEXT_DIST_DIR`) avoids the downtime.

### Your own update command

Keeprun decides when an update runs, and the project can decide how. Name the command in
`keeprun.json`:

```json
{ "run": "start.cmd", "update": { "command": "start.cmd update --no-pull", "restart": "self" } }
```

| Field | Meaning |
|---|---|
| `command` | Runs after the pull, in place of the install, build and migrate tasks. One command, or one [per mode](#commands-per-mode). |
| `restart` | `keeprun` (the default): Keeprun restarts the app when the command succeeded. `self`: the command puts the new code live itself, such as a build beside the running app that is then swapped in. Keeprun does not restart the app. |

`"update": "deploy.cmd"` is short for a command after which Keeprun restarts the app. For an app
that is in Keeprun already, pick one of its saved tasks under **How an update runs** in Settings, or:

```powershell
keeprun set hr-portal --update-task update --update-self-restart true
```

- **Same triggers, same log.** `keeprun update`, **Update and restart** and automatic updates all
  run it. Its output is in the app's log, and a notification says how an automatic update ended.
  When it exits with an error, the update stops there and Keeprun does not restart the app.
- **Leave the pull to Keeprun.** Keeprun pulls first. The
  command then runs in the agent, as LocalSystem, where Git has no credentials and refuses
  repositories another account owns. A script that also pulls needs a way to skip that part.
- **Behind the code.** Keeprun remembers the commit the command last succeeded on. When the
  checkout moves on another way, the app shows as behind, as with a build task.
- **Nothing is guessed.** No install, build or migrate step is added, and none is reported as
  missing. `--no-migrate` is refused, and `--no-restart` too with `"restart": "self"`, since the
  command decides both. **Stop the app while an update builds it** still works: the app is
  stopped for the command and started afterwards.

Exit code is 1 on any error, with the message on stderr. `keeprun run` exits with the task's
exit code.
