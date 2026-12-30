//! Whether a project is ready to run under Keeprun, found before it ships: `keeprun check`.
//!
//! The rules are written once, in `RULES`. The checks name the rule they belong to, and
//! docs/playbook.md is generated from the same list, so the playbook never says something the
//! validator does not. A test fails when it differs; `UPDATE=1 cargo test -p keeprun-core check`
//! rewrites it.
//!
//! These checks only read the folder. `keeprun check --fresh` (crates/cli/src/fresh.rs) goes
//! further: it clones the last commit and really installs, builds and starts it.

use crate::detect::{self, Detection, PROJECT_FILE};
use crate::model::{AppSpec, TaskSpec, UpdateApp};
use crate::{build, git, migrate, update};
use serde::Serialize;
use std::path::Path;

/// One thing a project needs before it ships.
pub struct Rule {
    pub id: &'static str,
    /// The rule itself, as an instruction.
    pub rule: &'static str,
    /// What goes wrong without it.
    pub why: &'static str,
}

pub const RULES: &[Rule] = &[
    Rule {
        id: "project-file",
        rule: "Commit a valid `keeprun.json`. `keeprun init` writes one.",
        why: "Without it Keeprun guesses how to run the app. A file with a mistake in it is \
              ignored as a whole.",
    },
    Rule {
        id: "run",
        rule: "Name the command that starts the app in production in `run`, and only scripts and \
               programs that exist.",
        why: "A server runs exactly that line, with no one there to correct it.",
    },
    Rule {
        id: "install",
        rule: "Commit the lock file, and name an `install` task that installs exactly what it \
               lists: `npm ci`, not `npm install`.",
        why: "`npm install` may rewrite the lock file on the server, and Git then refuses the \
              next pull. Without the task, an update that changes packages cannot install them.",
    },
    Rule {
        id: "build",
        rule: "When the app runs from a build, name a `build` task.",
        why: "A fresh clone has no build, so the first start fails. Without the task, an update \
              restarts the app on the old build.",
    },
    Rule {
        id: "update",
        rule: "A project's own update command goes in the `update` field. A task that is only \
               named `update` is not part of an update.",
        why: "Keeprun would pull and restart, and never run it.",
    },
    Rule {
        id: "port",
        rule: "Name the `port`, and let the app read PORT from the environment.",
        why: "A port fixed in a script ignores what Keeprun sets, so two apps can fight over one \
              port.",
    },
    Rule {
        id: "secrets",
        rule: "Keep `.env` out of Git. Commit a `.env.example` that lists every variable without \
               its value.",
        why:
            "Everyone with access to the repository can read a committed secret, also after it \
              is deleted. Without the example, whoever installs the app has to guess what it needs.",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Will fail on a server. The check fails.
    Problem,
    /// Works, or may work, but is worth fixing.
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// The `id` of the rule in the playbook.
    pub rule: &'static str,
    pub level: Level,
    /// What is wrong and what to do.
    pub text: String,
}

/// The program and the rest of a command. The program may be quoted, as Keeprun saves it.
fn split(command: &str) -> (&str, &str) {
    let c = command.trim();
    match c.strip_prefix('"') {
        Some(r) => r.split_once('"').unwrap_or((r, "")),
        None => c.split_at(c.find(char::is_whitespace).unwrap_or(c.len())),
    }
}

/// A command without the place its program is installed in, so `"C:\...\npm.cmd" run start` and
/// `npm run start` are the same: `npm run start`.
fn plain(command: &str) -> String {
    let (program, rest) = split(command);
    let stem = Path::new(program)
        .file_stem()
        .map_or_else(|| program.into(), |s| s.to_string_lossy())
        .to_ascii_lowercase();
    let rest: Vec<&str> = rest.split_whitespace().collect();
    format!("{stem} {}", rest.join(" ")).trim().to_string()
}

/// The script an explicit `npm run X` names.
fn script_named(command: &str) -> Option<String> {
    let plain = plain(command);
    let mut w = plain.split_whitespace();
    let tool = w.next()?;
    (matches!(tool, "npm" | "pnpm" | "yarn" | "bun")
        && matches!(w.next(), Some("run" | "run-script")))
    .then(|| w.next().map(str::to_string))?
}

fn task_specs(d: &Detection) -> Vec<TaskSpec> {
    d.tasks
        .iter()
        .map(|t| TaskSpec {
            name: t.name.clone(),
            command: t.command.clone(),
        })
        .collect()
}

const NPM_LOCKS: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

/// What is wrong with the project in `dir`, problems first. `mode`: whose commands to check
/// when keeprun.json names commands per mode.
pub fn check(dir: &Path, mode: Option<&str>) -> Result<Vec<Finding>, String> {
    let d = detect::detect_in_mode(dir, mode)?;
    let mut out: Vec<Finding> = vec![];
    let mut add = |rule: &'static str, level: Level, text: String| {
        debug_assert!(RULES.iter().any(|r| r.id == rule));
        out.push(Finding { rule, level, text });
    };
    use Level::{Problem, Warning};

    let (file, notes) = detect::read_project_file(dir);
    for n in &notes {
        let ignored = n.contains("ignored");
        add(
            "project-file",
            if ignored { Problem } else { Warning },
            n.clone(),
        );
    }
    if file.is_none() && notes.is_empty() {
        add(
            "project-file",
            Problem,
            format!("There is no {PROJECT_FILE}. Write one with: keeprun init"),
        );
    }
    // None outside a repository or without Git: then nothing is said about what is committed.
    let tracked = git::tracked(dir, &[PROJECT_FILE, ".env", ".env.*"]).ok();
    match &tracked {
        Some(t) if dir.join(PROJECT_FILE).is_file() && !t.iter().any(|f| f == PROJECT_FILE) => add(
            "project-file",
            Problem,
            format!("{PROJECT_FILE} is not in Git yet, so a clone does not get it. Commit it."),
        ),
        None => add(
            "project-file",
            Warning,
            "The folder is not a Git repository, or Git is not installed: Keeprun cannot update \
             the app."
                .into(),
        ),
        _ => {}
    }

    // The rest of the notes are about commands: a program that is not found, a missing mode.
    for w in d.warnings.iter().filter(|w| !notes.contains(w)) {
        if w.starts_with("Dependencies are not installed") {
            continue; // about this computer, not about the project
        }
        add("run", Warning, w.clone());
    }
    let run = d.suggestions.first().map(|s| s.command.clone());
    if !d.modes.is_empty() && d.mode.is_none() {
        // The note above lists the modes. Which command runs is not known without one.
    } else if run.is_none() {
        add(
            "run",
            Problem,
            format!("Nothing starts the app. Name the command in \"run\" in {PROJECT_FILE}."),
        );
    }
    let pkg = detect::package_json(dir);
    if let Some(pkg) = &pkg {
        let commands = run.iter().map(|c| ("run".to_string(), c.as_str())).chain(
            d.tasks
                .iter()
                .map(|t| (format!("The task {}", t.name), t.command.as_str())),
        );
        for (what, c) in commands {
            if let Some(s) = script_named(c).filter(|s| pkg["scripts"].get(s).is_none()) {
                add(
                    "run",
                    Problem,
                    format!("{what} uses the script \"{s}\", which package.json does not have."),
                );
            }
        }
    }

    let tasks = task_specs(&d);
    let own_update = d.update_task.is_some();
    let install = update::install_task(&tasks);
    let has_packages = pkg.as_ref().is_some_and(|p| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|k| p[*k].as_object().is_some_and(|m| !m.is_empty()))
    });
    if has_packages && !NPM_LOCKS.iter().any(|f| dir.join(f).is_file()) {
        add(
            "install",
            Warning,
            "There is no lock file, so a server may get other package versions than you tested. \
             Install once and commit it."
                .into(),
        );
    }
    let lists_packages = has_packages || dir.join("requirements.txt").is_file();
    if lists_packages && install.is_none() && !own_update {
        add(
            "install",
            Problem,
            "No task installs the packages, so an update that changes them breaks the app. Add \
             an \"install\" task, such as \"npm ci\"."
                .into(),
        );
    }
    if let Some(t) = install.filter(|t| {
        let c = plain(&t.command);
        (c == "npm install" || c == "npm i") && dir.join("package-lock.json").is_file()
    }) {
        add(
            "install",
            Warning,
            format!(
                "The task {} runs \"npm install\", which may rewrite package-lock.json, and Git \
                 then refuses the next pull. Use \"npm ci\".",
                t.name
            ),
        );
    }

    let dev = run.as_deref().is_some_and(|c| build::dev_server(dir, c));
    if dev {
        add(
            "run",
            Warning,
            "\"run\" starts a development server. For production, name the command that runs the \
             built app."
                .into(),
        );
    }
    let has_build_script = pkg
        .as_ref()
        .is_some_and(|p| p["scripts"].get("build").is_some());
    if has_build_script && !dev && !own_update && build::task(&tasks).is_none() {
        add(
            "build",
            Warning,
            "package.json has a build script, and no task runs it: an update restarts the app \
             without building. Add a \"build\" task, unless the start command builds by itself."
                .into(),
        );
    }

    if !own_update {
        if let Some(t) = tasks.iter().find(|t| t.name.eq_ignore_ascii_case("update")) {
            add(
                "update",
                Problem,
                format!(
                    "The task {} is not part of an update: Keeprun pulls and restarts without \
                     running it. Move the command to the \"update\" field.",
                    t.name
                ),
            );
        }
    }

    if d.port.is_none() {
        add(
            "port",
            Warning,
            format!(
                "No port is named. Add \"port\" to {PROJECT_FILE} when the app listens on one."
            ),
        );
    }
    if let Some((name, port)) = run
        .as_deref()
        .and_then(|c| build::npm_script_named(dir, c))
        .and_then(|(name, body)| Some((name, detect::port_in(&body)?)))
    {
        add(
            "port",
            Warning,
            format!(
                "The script \"{name}\" fixes port {port}, so the app ignores the PORT that \
                 Keeprun sets. Read PORT instead."
            ),
        );
    }

    let template = |name: &str| detect::env_template(name);
    for f in tracked
        .iter()
        .flatten()
        .filter(|f| *f != PROJECT_FILE && !template(f))
    {
        add(
            "secrets",
            Problem,
            format!(
                "{f} is in Git. Take it out with: git rm --cached {f}, add it to .gitignore, and \
                 change every secret in it."
            ),
        );
    }
    if d.env_files.iter().any(|f| !f.template) && !d.env_files.iter().any(|f| f.template) {
        add(
            "secrets",
            Warning,
            "There is an env file and no .env.example, so nobody can see which variables the app \
             needs."
                .into(),
        );
    }
    out.sort_by_key(|f| f.level != Problem);
    Ok(out)
}

/// A command as it belongs in keeprun.json: with no path of this computer in it.
fn portable(dir: &Path, command: &str) -> String {
    let (program, rest) = split(command);
    let p = Path::new(program);
    let program = match p.strip_prefix(dir) {
        Ok(rel) => rel.display().to_string(),
        Err(_) if p.is_absolute() => p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| program.to_string()),
        Err(_) => program.to_string(),
    };
    let program = if program.contains(' ') {
        format!("\"{program}\"")
    } else {
        program
    };
    let rest = rest.replace(&format!("{}\\", dir.display()), "");
    format!("{program}{rest}").trim().to_string()
}

/// The text of a keeprun.json for the project in `dir`, from what Keeprun detects: the start
/// command, the install, build and migrate tasks, and the port. Nothing is written.
pub fn init(dir: &Path) -> Result<String, String> {
    let (file, notes) = detect::read_project_file(dir);
    if dir.join(PROJECT_FILE).is_file() {
        return Err(format!(
            "{PROJECT_FILE} exists already. Check it with: keeprun check"
        ));
    }
    if file.is_some() || !notes.is_empty() {
        return Err(
            "package.json has a \"keeprun\" key already. Check it with: keeprun check".into(),
        );
    }
    let d = detect::detect(dir)?;
    let run = d.suggestions.first().ok_or(
        "Nothing that starts the app was found. Write keeprun.json yourself, with the start \
         command in \"run\".",
    )?;
    let specs = task_specs(&d);
    let dev = build::dev_server(dir, &run.command);
    let mut tasks: Vec<(&str, String)> = vec![];
    if let Some(t) = update::install_task(&specs) {
        let c = portable(dir, &t.command);
        // Exactly what the lock file lists, and the file stays as committed.
        let c = match c.as_str() {
            "npm install" if dir.join("package-lock.json").is_file() => "npm ci".into(),
            "pnpm install" => "pnpm install --frozen-lockfile".into(),
            _ => c,
        };
        tasks.push(("install", c));
    }
    if let Some(t) = build::task(&specs).filter(|_| !dev) {
        tasks.push(("build", portable(dir, &t.command)));
    }
    if let Some(t) = migrate::task(&specs) {
        tasks.push(("migrate", portable(dir, &t.command)));
    }
    let text = |s: &str| serde_json::Value::from(s).to_string();
    let mut fields = vec![format!("  \"run\": {}", text(&portable(dir, &run.command)))];
    if !tasks.is_empty() {
        let rows: Vec<String> = tasks
            .iter()
            .map(|(n, c)| format!("    {}: {}", text(n), text(c)))
            .collect();
        fields.push(format!("  \"tasks\": {{\n{}\n  }}", rows.join(",\n")));
    }
    if let Some(p) = d.port {
        fields.push(format!("  \"port\": {p}"));
    }
    Ok(format!("{{\n{}\n}}\n", fields.join(",\n")))
}

/// What keeprun.json says otherwise than the settings of the app added from it: "the start
/// command", "the task build". Keeprun reads the file when an app is added, so a change that
/// came later has no effect until it is applied. Tasks the user added are fine, and so is the
/// port, which the environment may set. Empty when all agree or there is no file.
pub fn drift(dir: &Path, spec: &AppSpec) -> Vec<String> {
    let Some((file, _)) = detect::read_project_file(dir).0 else {
        return vec![];
    };
    let same = |cmds: &detect::Commands, have: &str| cmds.all().any(|c| plain(c) == plain(have));
    let mut out = vec![];
    if file.run.as_ref().is_some_and(|r| !same(r, &spec.command)) {
        out.push("the start command".to_string());
    }
    for (name, cmds) in file.tasks.iter().flatten() {
        let have = spec.tasks.iter().find(|t| t.name == name.trim());
        let differs = match have {
            Some(t) => !same(cmds, &t.command),
            // A task for some modes only may be left out on purpose.
            None => matches!(cmds, detect::Commands::One(c) if !c.trim().is_empty()),
        };
        if differs {
            out.push(format!("the task {}", name.trim()));
        }
    }
    if let Some(u) = &file.update {
        let ok = update::update_task(spec).is_some_and(|t| {
            same(&u.command, &t.command)
                && spec.update_self_restart == (u.restart == detect::UpdateRestart::Itself)
        });
        if !ok {
            out.push("the update command".into());
        }
    }
    out
}

/// The mode of keeprun.json the app was added in: the one whose start command it runs. None
/// when the file names no modes, or the app runs something else.
pub fn mode_of(dir: &Path, spec: &AppSpec) -> Option<String> {
    let modes = detect::detect(dir).ok()?.modes;
    modes.into_iter().find(|m| {
        detect::detect_in_mode(dir, Some(m)).is_ok_and(|d| {
            d.own_commands > 0 && plain(&d.suggestions[0].command) == plain(&spec.command)
        })
    })
}

/// The settings that bring an app in line with its keeprun.json. Tasks the file does not name
/// stay. `d` is what was detected in the app's folder.
pub fn apply(d: &Detection, spec: &AppSpec) -> Result<UpdateApp, String> {
    if d.source.is_none() {
        return Err(d
            .warnings
            .iter()
            .find(|w| w.contains("ignored"))
            .cloned()
            .unwrap_or_else(|| format!("The app's folder has no {PROJECT_FILE}.")));
    }
    let own = task_specs(d);
    // Without tasks in the file, the detected ones are only what Keeprun guesses.
    let from_file = |t: &TaskSpec| {
        d.tasks.iter().any(|x| {
            x.name == t.name && x.detail.as_deref().is_some_and(|s| s.starts_with("From "))
        })
    };
    let mut tasks = spec.tasks.clone();
    for t in own.into_iter().filter(from_file) {
        match tasks.iter_mut().find(|x| x.name == t.name) {
            Some(x) => *x = t,
            None => tasks.push(t),
        }
    }
    Ok(UpdateApp {
        command: (d.own_commands > 0).then(|| d.suggestions[0].command.clone()),
        tasks: Some(tasks),
        update_task: d.update_task.clone(),
        update_self_restart: d.update_task.as_ref().map(|_| d.update_self_restart),
        ..Default::default()
    })
}

/// docs/playbook.md.
pub fn playbook() -> String {
    let mut s = String::from(PLAYBOOK_START);
    for r in RULES {
        s.push_str(&format!("### {}\n\n{} {}\n\n", r.id, r.rule, r.why));
    }
    s.push_str(PLAYBOOK_END);
    s
}

const PLAYBOOK_START: &str = r#"# Playbook: ship an app with Keeprun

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
keeprun update hr-portal                             # install and build the first time
keeprun start hr-portal
```

Later versions: `keeprun update hr-portal`, or let the app
[update on its own](cli.md#updates).

## 1. Describe the app

`keeprun.json` in the project root tells Keeprun how to run it:

```json
{
  "run": "npm run start",
  "tasks": { "install": "npm ci", "build": "npm run build" },
  "port": 3000
}
```

An update pulls, runs `install` when the packages changed, `build`, and `migrate` when a migration
changed, then restarts. A project that does this itself names one command instead:

```json
{ "run": "start.cmd", "update": { "command": "start.cmd update --no-pull", "restart": "self" } }
```

Every field is described under [Project settings file](cli.md#project-settings-file).

## 2. Check it

`keeprun check` reads the folder and lists what will go wrong on a server. It exits with code 1
when there is a problem, so a Git hook or a build server can run it. `--json` is for scripts.

`keeprun check --fresh` proves it. Your own folder has packages, builds and files that a server
does not have. This clones the last commit into a temporary folder, runs the install and build
tasks, starts the app on a free port and waits until it listens. Then it stops the app and removes
the folder. It uses no variables from your `.env`, so it never touches your real data. An app that
cannot start without some gets them with `--env-file <file>`: use one with test values.

To run the quick check before every push, put this in `.git/hooks/pre-push`:

```sh
#!/bin/sh
exec keeprun check
```

## 3. The rules

`keeprun check` names the rule in front of each line.

"#;

const PLAYBOOK_END: &str = r#"## 4. On the server

`keeprun check` runs on your computer, so it cannot see these:

- **The account.** Keeprun runs apps as LocalSystem, not as you. On a network folder, that is the
  server's computer account (`DOMAIN\SERVER$`): give it access there. Use `\\server\folder`, since a
  drive letter does not exist for a service. An app that needs fewer rights gets
  [an account of its own](cli.md#run-as-another-account).
- **The app folder.** Folders directly under a drive are often writable by every user, and
  Keeprun runs what is in them with full rights. The Overview tab warns about it.
- **Access to the repository.** The clone and every pull run as you. A private repository needs a
  Git sign-in on the server with an account that can read it.
- **Data.** Keep the app's data out of Git and in one folder, and back it up before an update that
  migrates. An update that fails keeps the running version, but nothing undoes a migration.
- **`.env`.** Copy `.env.example`, and fill it in on the server.

When `keeprun.json` changes later, Keeprun says so on the app. Use the new settings with
`keeprun set <app> --from-file`.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("keeprun-check-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (f, text) in files {
            std::fs::write(dir.join(f), text).unwrap();
        }
        dir
    }

    fn rules(dir: &Path, level: Level) -> Vec<&'static str> {
        check(dir, None)
            .unwrap()
            .into_iter()
            .filter(|f| f.level == level)
            .map(|f| f.rule)
            .collect()
    }

    const PKG: &str = r#"{"name":"shop","scripts":{"start":"node server.js","build":"vite build","dev":"vite"},"dependencies":{"x":"1"}}"#;

    fn spec(command: &str, tasks: &[(&str, &str)]) -> AppSpec {
        serde_json::from_value(serde_json::json!({
            "id": "shop", "name": "Shop", "cwd": "C:\\apps\\shop", "command": command,
            "tasks": tasks.iter().map(|(n, c)| serde_json::json!({ "name": n, "command": c })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn a_good_project_has_no_problems() {
        let dir = folder(
            "good",
            &[
                ("package.json", PKG),
                ("package-lock.json", "{}"),
                (
                    "keeprun.json",
                    r#"{"run":"npm run start","tasks":{"install":"npm ci","build":"npm run build"},"port":3000}"#,
                ),
            ],
        );
        assert_eq!(rules(&dir, Level::Problem), Vec::<&str>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_task_named_update_is_a_problem() {
        let dir = folder(
            "update",
            &[
                ("package.json", PKG),
                ("package-lock.json", "{}"),
                ("start.cmd", ""),
                (
                    "keeprun.json",
                    r#"{"run":"start.cmd","tasks":{"update":"start.cmd update"},"port":3000}"#,
                ),
            ],
        );
        assert_eq!(rules(&dir, Level::Problem), ["install", "update"]);
        assert!(rules(&dir, Level::Warning).contains(&"build"));
        // Named in the field, it covers installing and building too.
        std::fs::write(
            dir.join("keeprun.json"),
            r#"{"run":"start.cmd","update":"start.cmd update","port":3000}"#,
        )
        .unwrap();
        assert_eq!(rules(&dir, Level::Problem), Vec::<&str>::new());
        assert!(!rules(&dir, Level::Warning).contains(&"build"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_a_broken_file_and_a_missing_script() {
        let dir = folder(
            "broken",
            &[("package.json", PKG), ("keeprun.json", "{\"runs\":1}")],
        );
        assert!(rules(&dir, Level::Problem).contains(&"project-file"));
        std::fs::write(
            dir.join("keeprun.json"),
            r#"{"run":"npm run serve","tasks":{"install":"npm install"},"port":1}"#,
        )
        .unwrap();
        std::fs::write(dir.join("package-lock.json"), "{}").unwrap();
        assert_eq!(rules(&dir, Level::Problem), ["run"]);
        assert!(rules(&dir, Level::Warning).contains(&"install"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_writes_a_file_that_passes() {
        let dir = folder(
            "init",
            &[("package.json", PKG), ("package-lock.json", "{}")],
        );
        let text = init(&dir).unwrap();
        assert_eq!(
            text,
            "{\n  \"run\": \"npm run start\",\n  \"tasks\": {\n    \"install\": \"npm ci\",\n    \"build\": \"npm run build\"\n  }\n}\n"
        );
        std::fs::write(dir.join("keeprun.json"), text).unwrap();
        assert_eq!(rules(&dir, Level::Problem), Vec::<&str>::new());
        assert!(init(&dir).unwrap_err().contains("exists already"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commands_lose_the_paths_of_this_computer() {
        let dir = Path::new(r"C:\my apps\x");
        for (from, to) in [
            (
                r#""C:\Program Files\nodejs\npm.cmd" run start"#,
                "npm run start",
            ),
            (
                r#""C:\my apps\x\.venv\Scripts\python.exe" -m uvicorn main:app --port %PORT%"#,
                r".venv\Scripts\python.exe -m uvicorn main:app --port %PORT%",
            ),
            ("start.cmd", "start.cmd"),
        ] {
            assert_eq!(portable(dir, from), to);
        }
    }

    #[test]
    fn sees_when_the_file_says_something_else() {
        let dir = folder(
            "drift",
            &[
                ("start.cmd", ""),
                (
                    "keeprun.json",
                    r#"{"run":"npm run start","tasks":{"build":"npm run build"}}"#,
                ),
            ],
        );
        let full = r#""C:\Program Files\nodejs\npm.cmd" run start"#;
        let build = r#""C:\Program Files\nodejs\npm.cmd" run build"#;
        // The same commands, with the path Keeprun saved, and a task of the user's own.
        assert!(drift(&dir, &spec(full, &[("build", build), ("mine", "x")])).is_empty());
        assert_eq!(
            drift(&dir, &spec("node x.js", &[])),
            ["the start command", "the task build"]
        );

        std::fs::write(
            dir.join("keeprun.json"),
            r#"{"run":{"demo":"npm run dev","production":"start.cmd"},"update":{"command":"start.cmd update","restart":"self"}}"#,
        )
        .unwrap();
        let mut s = spec("start.cmd", &[("mine", "x")]);
        assert_eq!(drift(&dir, &s), ["the update command"]);
        // Applying the file settles it and keeps the user's own task.
        assert_eq!(mode_of(&dir, &s).as_deref(), Some("production"));
        let d = detect::detect_in_mode(&dir, Some("production")).unwrap();
        let u = apply(&d, &s).unwrap();
        s.command = u.command.unwrap();
        s.tasks = u.tasks.unwrap();
        s.update_task = u.update_task;
        s.update_self_restart = u.update_self_restart.unwrap();
        assert!(drift(&dir, &s).is_empty());
        assert!(s.tasks.iter().any(|t| t.name == "mine"));
        assert_eq!(detect::detect(&dir).unwrap().kind, detect::Kind::Custom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_files_in_git_are_a_problem() {
        let dir = folder(
            "secrets",
            &[
                (".env", "A=1"),
                (".env.example", "A="),
                ("keeprun.json", r#"{"run":"start.cmd"}"#),
                ("start.cmd", ""),
            ],
        );
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
        };
        if git(&["init", "--quiet"]).is_ok() {
            assert_eq!(rules(&dir, Level::Problem), ["project-file"]);
            git(&["add", "-f", "."]).unwrap();
            assert_eq!(rules(&dir, Level::Problem), ["secrets"]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repository_playbook_is_generated() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/playbook.md");
        if std::env::var_os("UPDATE").is_some() {
            std::fs::write(&path, playbook()).unwrap();
        }
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            have == playbook(),
            "docs/playbook.md differs from check.rs. Run: UPDATE=1 cargo test -p keeprun-core check"
        );
    }
}
