# Playbook: ship an app with Keeprun

From a project on your computer to an app that runs on a server and updates itself. It works the
same for every app, and one command checks it.

## The short version

```powershell
keeprun init             # once: writes keeprun.json from what Keeprun detects
keeprun check            # finds mistakes in seconds, changes nothing
keeprun check --fresh    # clones your last commit, installs, builds and starts it
git push
```

On the server:

```powershell
keeprun add https://github.com/acme/hr-portal.git    # clone and add
keeprun update hr-portal                             # installs and builds, also the first time
keeprun start hr-portal
```

Later versions: `keeprun update hr-portal`, or let the app
[update on its own](cli.md#updates).

## 1. Describe the app

`keeprun.json` in the project root tells Keeprun how to run it:

```json
{
  "run": "npm run start",
  "install": "npm ci",
  "build": "npm run build",
  "migrate": "npm run db:migrate",
  "port": 3000
}
```

The same names for every language: no `.bat` files, and nothing to look up in each project. Leave
out what the app does not need.

| | Node | Python | .NET |
|---|---|---|---|
| `run` | `npm run start` | `python -m uvicorn main:app --port %PORT%` | `publish\Api.exe` |
| `install` | `npm ci` | `pip install -r requirements.txt` | |
| `build` | `npm run build` | | `dotnet publish -c Release -o publish` |
| `migrate` | `npm run db:migrate` | `alembic upgrade head` | `dotnet ef database update` |

In a Python project, `python`, `pip` and the programs of its packages are those of its virtual
environment. `install` makes `.venv` when there is none.

`run` starts the app, on every start, restart and reboot. The others run in an update: it pulls,
runs `install` when the packages changed, `build` always, and `migrate` when a migration changed,
then restarts the app. Any other command goes under `tasks` and runs only when you ask for it. A
project that updates itself names one command instead of the three:

```json
{ "run": "start.cmd", "update": { "command": "start.cmd update --no-pull", "restart": "self" } }
```

Every field is described under [Project settings file](cli.md#project-settings-file).

## 2. Check it

`keeprun check` reads the folder and lists what will go wrong on a server. It exits with code 1
when there is a problem, so a Git hook or a build server can run it. `--json` is for scripts.

`keeprun check --fresh` proves it. Your own folder has packages, builds and files that a server
does not have. This clones the last commit into a temporary folder, runs `install` and `build`, starts the app on a free port and waits until it listens. Then it stops the app and removes
the folder. It uses no variables from your `.env`, so it never touches your real data. An app that
cannot start without some gets them with `--env-file <file>`: use one with test values.

To run the quick check before every push, put this in `.git/hooks/pre-push`:

```sh
#!/bin/sh
exec keeprun check
```

## 3. The rules

`keeprun check` names the rule in front of each line.

### project-file

Commit a valid `keeprun.json`. `keeprun init` writes one. Without it Keeprun guesses how to run the app. A file with a mistake in it is ignored as a whole.

### run

Name the command that starts the app in production in `run`, and only scripts and programs that exist. A server runs exactly that line, with no one there to correct it.

### install

Commit the lock file, and name an `install` command that installs exactly what it lists: `npm ci`, not `npm install`. `npm install` may rewrite the lock file on the server, and Git then refuses the next pull. Without the command, an update that changes packages cannot install them.

### build

When the app runs from a build, name a `build` command, and let `run` only start the app. A fresh clone has no build, so the first start fails. Without the command, an update restarts the app on the old build. An app that builds in `run` builds again after every crash and reboot, and is down for as long. It also hides a failed build: Keeprun then reports the update as done. An app that watches for new commits and rebuilds itself does the work of an update twice: leave that out under Keeprun.

### steps

Name the steps next to `run`: `install`, `build` and `migrate`, or one `update` command that does all of them. `tasks` is for every other command, with an `about` text when its name does not say what it does. An update runs the steps by their names. It never runs anything under `tasks`. People and coding agents see the text next to the task before they run it.

### port

Name the `port`, and let the app read PORT from the environment. A port fixed in a script ignores what Keeprun sets, so two apps can fight over one port.

### secrets

Keep `.env` out of Git. Commit a `.env.example` that lists every variable without its value. Everyone with access to the repository can read a committed secret, also after it is deleted. Without the example, whoever installs the app has to guess what it needs.

## 4. On the server

`keeprun check` runs on your computer, so it cannot see these:

- **The account.** Keeprun runs apps as LocalSystem, not as you. On a network folder, that is the
  server's computer account (`DOMAIN\SERVER$`): give it access there. Use `\\server\folder`, since a
  drive letter does not exist for a service. An app that needs fewer rights gets
  [an account of its own](cli.md#run-as-another-account).
- **The app folder.** Folders directly under a drive are often writable by every user, and
  Keeprun runs what is in them with full rights. The Overview tab warns about it.
- **Access to the repository.** The clone and every pull you ask for run as you. A private
  repository needs a Git sign-in on the server with an account that can read it. For
  [automatic updates](cli.md#updates) with nobody signed in, it needs a read-only access token.
- **Data.** Keep the app's data out of Git and in one folder, and back it up before an update that
  migrates. An update that fails keeps the running version, but nothing undoes a migration.
- **`.env`.** Copy `.env.example`, and fill it in on the server.

When `keeprun.json` changes later, the next update uses what changed in it. A command you changed
in Keeprun stays, until the file changes that same command. For an app that was added before the
project had a `keeprun.json`, run `keeprun set <app> --from-file` once.
