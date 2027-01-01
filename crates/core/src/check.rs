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
use crate::model::{AppSpec, Applied, TaskSpec, UpdateApp};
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
        rule: "Commit the lock file, and name an `install` command that installs exactly what it \
               lists: `npm ci`, not `npm install`.",
        why: "`npm install` may rewrite the lock file on the server, and Git then refuses the \
              next pull. Without the command, an update that changes packages cannot install them.",
    },
    Rule {
        id: "build",
        rule: "When the app runs from a build, name a `build` command, and let `run` only start \
               the app.",
        why: "A fresh clone has no build, so the first start fails. Without the command, an \
              update restarts the app on the old build. An app that builds in `run` builds again \
              after every crash and reboot, and is down for as long. It also hides a failed build: \
              Keeprun then reports the update as done. An app that watches for new commits and \
              rebuilds itself does the work of an update twice: leave that out under Keeprun.",
    },
    Rule {
        id: "steps",
        rule: "Name the steps next to `run`: `install`, `build` and `migrate`, or one `update` \
               command that does all of them. `tasks` is for every other command, with an `about` text \
               when its name does not say what it does.",
        why: "An update runs the steps by their names. It never runs anything under `tasks`. People and \
              coding agents see the text next to the task before they run it.",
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

const NPM_LOCKS: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

/// What is wrong with the project in `dir`, problems first. `mode`: whose commands to check
/// when keeprun.json names commands per mode. None: those of every mode.
pub fn check(dir: &Path, mode: Option<&str>) -> Result<Vec<Finding>, String> {
    let modes = match (mode, detect::read_project_file(dir).0) {
        (None, Some(p)) => p.modes(),
        _ => vec![],
    };
    if modes.len() < 2 {
        return check_mode(dir, mode);
    }
    let each: Vec<(String, Vec<Finding>)> = modes
        .into_iter()
        .map(|m| {
            let found = check_mode(dir, Some(&m))?;
            Ok((m, found))
        })
        .collect::<Result<_, String>>()?;
    let everywhere = |f: &Finding| each.iter().all(|(_, found)| found.contains(f));
    let mut out: Vec<Finding> = each[0]
        .1
        .iter()
        .filter(|f| everywhere(f))
        .cloned()
        .collect();
    for (m, found) in &each {
        out.extend(found.iter().filter(|f| !everywhere(f)).map(|f| Finding {
            text: format!("Mode {m}: {}", f.text),
            ..f.clone()
        }));
    }
    out.sort_by_key(|f| f.level != Level::Problem);
    Ok(out)
}

fn check_mode(dir: &Path, mode: Option<&str>) -> Result<Vec<Finding>, String> {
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
            // The error names a step that stands under "tasks".
            if n.contains("under \"tasks\"") {
                "steps"
            } else {
                "project-file"
            },
            if ignored { Problem } else { Warning },
            n.clone(),
        );
    }
    if !dir.join(PROJECT_FILE).is_file() {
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
        if ["Dependencies are not installed", "No virtual environment"]
            .iter()
            .any(|s| w.starts_with(s))
        {
            continue; // about this computer, not about the project
        }
        // A mode the file does not have: nothing of it can be checked.
        let level = if w.contains("names no mode") {
            Problem
        } else {
            Warning
        };
        add("run", level, w.clone());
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
        let commands = run
            .iter()
            .map(|c| ("\"run\"".to_string(), c.as_str()))
            .chain(
                d.tasks
                    .iter()
                    .map(|t| (format!("\"{}\"", t.name), t.command.as_str())),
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

    let tasks = d.task_specs();
    let own_update = d.update_task.is_some();
    // Without a file, what Keeprun would guess.
    let install = match &file {
        Some(_) => tasks.iter().find(|t| t.name == "install"),
        None => update::install_task(&tasks),
    };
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
    let lists_packages = has_packages
        || ["requirements.txt", "uv.lock"]
            .iter()
            .any(|f| dir.join(f).is_file());
    if lists_packages && install.is_none() && !own_update {
        add(
            "install",
            Problem,
            "Nothing installs the packages, so an update that changes them breaks the app. Add \
             \"install\", such as \"npm ci\" or \"pip install -r requirements.txt\"."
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
                "\"{}\" runs \"npm install\", which may rewrite package-lock.json, and Git then \
                 refuses the next pull. Use \"npm ci\".",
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
    let builds = tasks.iter().any(|t| t.name == "build") || build::task(&tasks).is_some();
    let script = run
        .as_deref()
        .and_then(|c| build::script_that_builds(dir, c));
    if let Some(script) = script.filter(|_| !dev && !own_update && !builds) {
        add(
            "build",
            Warning,
            format!(
                "{script} seems to build the app when it starts. An update then stops the app \
                 before the build, so it is down for that long, and Keeprun cannot tell that a \
                 build failed. Make the build a command of its own, name it in \"build\", and \
                 let \"run\" only start the app."
            ),
        );
    } else if has_build_script && !dev && !own_update && !builds {
        add(
            "build",
            Warning,
            "package.json has a build script, and nothing runs it: an update restarts the app \
             without building. Add \"build\"."
                .into(),
        );
    }
    if run.as_deref().is_some_and(|c| builds_first(dir, c)) {
        add(
            "build",
            Warning,
            "\"run\" builds before it starts the app, so every restart takes as long as a build, \
             also after a crash. Move that part to \"build\"."
                .into(),
        );
    }

    if file.is_some() && !own_update && !tasks.iter().any(|t| t.name == "migrate") {
        let found: Vec<TaskSpec> = d
            .found_tasks
            .iter()
            .map(|t| TaskSpec {
                name: t.name.clone(),
                command: t.label.clone(),
                about: None,
            })
            .collect();
        if let Some(t) = migrate::task(&found) {
            add(
                "steps",
                Warning,
                format!(
                    "The project has \"{}\", which applies migrations, and an update does not run \
                     it. Add \"migrate\", unless the app migrates when it starts.",
                    t.command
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

/// Whether a start command builds first: `npm run build && npm start`, itself or in the script
/// it names. `node build/index.js` runs a build.
fn builds_first(dir: &Path, command: &str) -> bool {
    let body = build::npm_script_named(dir, command).map(|(_, body)| body);
    [Some(command.to_string()), body]
        .into_iter()
        .flatten()
        .any(|c| {
            let parts: Vec<&str> = c.split("&&").collect();
            parts[..parts.len() - 1]
                .iter()
                .any(|p| p.split_whitespace().any(|w| w == "build" || w == "publish"))
        })
}

/// A command as it belongs in keeprun.json: with no path of this computer in it, and `python`
/// and `pip` for those of the virtual environment, which Keeprun finds again.
fn portable(dir: &Path, command: &str) -> String {
    let command = match command.strip_prefix("(if not exist ") {
        Some(rest) => rest.split_once(") && ").map_or(command, |(_, c)| c),
        None => command,
    };
    let (program, rest) = split(command);
    let p = Path::new(program);
    let scripts = p.parent().is_some_and(|d| d.ends_with("Scripts"));
    let program = match p.strip_prefix(dir) {
        Ok(_) if scripts && p.ends_with("python.exe") => "python".to_string(),
        Ok(rel) => rel.display().to_string(),
        Err(_) if p.is_absolute() => p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| program.to_string()),
        Err(_) => program.to_string(),
    };
    if let ("python", Some(args)) = (program.as_str(), rest.strip_prefix(" -m pip ")) {
        return format!("pip {args}").trim().to_string();
    }
    let program = if program.contains(' ') {
        format!("\"{program}\"")
    } else {
        program
    };
    let rest = rest.replace(&format!("{}\\", dir.display()), "");
    format!("{program}{rest}").trim().to_string()
}

/// The text of a keeprun.json for the project in `dir`, from what Keeprun detects: the start
/// command, install, build and migrate, and the port. Nothing is written.
pub fn init(dir: &Path) -> Result<String, String> {
    if dir.join(PROJECT_FILE).is_file() {
        return Err(format!(
            "{PROJECT_FILE} exists already. Check it with: keeprun check"
        ));
    }
    let d = detect::detect(dir)?;
    if let Some(note) = d.warnings.iter().find(|w| w.contains("\"keeprun\" key")) {
        return Err(note.clone());
    }
    let run = d.suggestions.first().ok_or(
        "Nothing that starts the app was found. Write keeprun.json yourself, with the start \
         command in \"run\".",
    )?;
    let specs = d.task_specs();
    let dev = build::dev_server(dir, &run.command);
    let mut run = portable(dir, &run.command);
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
    // `dotnet run` builds on every start. The build step publishes the program: run that.
    if d.kind == detect::Kind::Dotnet && run.starts_with("dotnet run ") {
        let exe = format!(r"publish\{}.exe", d.name);
        run = if exe.contains(' ') {
            format!("\"{exe}\"")
        } else {
            exe
        };
    }
    let text = |s: &str| serde_json::Value::from(s).to_string();
    let mut fields = vec![format!("  \"run\": {}", text(&run))];
    fields.extend(tasks.iter().map(|(n, c)| format!("  \"{n}\": {}", text(c))));
    if let Some(p) = d.port {
        fields.push(format!("  \"port\": {p}"));
    }
    Ok(format!("{{\n{}\n}}\n", fields.join(",\n")))
}

/// Where an app and the keeprun.json in its folder stand apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    /// The app does not take its settings from the file.
    NotUsed,
    /// The file changed since the app last took its settings: "the start command", "build".
    /// The next update applies it.
    Changed(Vec<String>),
    /// An update cannot use the file: it is not valid, or lacks the app's mode.
    Unusable(String),
}

/// The app's mode is not in the file any more, or the file now has modes and none is chosen.
fn mode_lost(modes: &[String], now: &Applied, old: &Applied, id: &str) -> Option<String> {
    if modes.is_empty() || now.mode.is_some() {
        return None;
    }
    let what = match &old.mode {
        Some(m) => format!("has no mode \"{m}\" any more"),
        None if old.commands.contains_key("run") => "names commands per mode now".to_string(),
        // Added with a command of its own, and no mode, on purpose.
        None => return None,
    };
    Some(format!(
        "{PROJECT_FILE} {what}. Its modes: {}. Choose one: keeprun set {id} --from-file --mode {}",
        modes.join(", "),
        modes[0]
    ))
}

/// Names of the commands that differ between what the app took and what the file says now.
fn changes(old: &Applied, now: &Applied) -> Vec<String> {
    let mut names: Vec<&String> = old
        .commands
        .keys()
        .chain(now.commands.keys())
        .filter(|n| {
            old.commands.get(*n) != now.commands.get(*n)
                || old.about.get(*n) != now.about.get(*n)
                || (*n == "update" && old.update_restarts != now.update_restarts)
        })
        .collect();
    names.sort();
    names.dedup();
    names.into_iter().cloned().collect()
}

/// Whether the keeprun.json in `dir` says something else than what the app took from it. Reads
/// one file: the agent asks every few seconds.
pub fn drift(dir: &Path, spec: &AppSpec) -> Option<Drift> {
    let (file, notes) = detect::read_project_file(dir);
    let Some(file) = file else {
        let note = notes.into_iter().find(|n| n.contains("ignored"))?;
        return Some(Drift::Unusable(note));
    };
    let Some(old) = &spec.project else {
        let empty = file.run.is_none() && file.applied(None).commands.is_empty();
        return (!empty).then_some(Drift::NotUsed);
    };
    let now = file.applied(old.mode.as_deref());
    if let Some(e) = mode_lost(&file.modes(), &now, old, &spec.id) {
        return Some(Drift::Unusable(e));
    }
    let names: Vec<String> = changes(old, &now)
        .into_iter()
        .map(|n| {
            if n == "run" {
                "the start command".into()
            } else {
                n
            }
        })
        .collect();
    (!names.is_empty()).then_some(Drift::Changed(names))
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

/// The settings the app takes from its keeprun.json after a pull: only what changed in the file
/// since the last time, so a command changed in Keeprun stays until the file has a new one.
/// None when nothing changed, or the app does not follow the file. An error when the file
/// cannot be used: the update stops before it does anything on a guess.
pub fn sync(dir: &Path, spec: &AppSpec) -> Result<Option<UpdateApp>, String> {
    let Some(old) = &spec.project else {
        return Ok(None);
    };
    let (file, notes) = detect::read_project_file(dir);
    let Some(file) = file else {
        return match notes.into_iter().find(|n| n.contains("ignored")) {
            Some(n) => Err(format!("{n} Fix it, push, and update again.")),
            // Deleted: the app keeps its settings, and they are the user's from now on.
            None => Ok(Some(UpdateApp {
                project: Some(Applied::default()),
                ..Default::default()
            })),
        };
    };
    let now = file.applied(old.mode.as_deref());
    if let Some(e) = mode_lost(&file.modes(), &now, old, &spec.id) {
        return Err(e);
    }
    if now == *old {
        return Ok(None);
    }
    let d = detect::detect_in_mode(dir, old.mode.as_deref())?;
    Ok(Some(settings(dir, &d, spec, &changes(old, &now), false)))
}

/// The settings that bring an app in line with everything its keeprun.json says, for
/// `keeprun set --from-file`. Tasks the user added stay. `d` is what was detected in `dir`.
pub fn apply(dir: &Path, d: &Detection, spec: &AppSpec) -> Result<UpdateApp, String> {
    let Some(now) = &d.project else {
        return Err(d
            .warnings
            .iter()
            .find(|w| w.contains("ignored"))
            .cloned()
            .unwrap_or_else(|| format!("The app's folder has no {PROJECT_FILE}.")));
    };
    let old = spec.project.clone().unwrap_or_default();
    let mut names: Vec<String> = old
        .commands
        .keys()
        .chain(now.commands.keys())
        .cloned()
        .collect();
    names.sort();
    names.dedup();
    Ok(settings(dir, d, spec, &names, true))
}

/// The settings that take over the commands `names` from the file: new and changed ones are
/// saved, and those the file no longer has go, unless the user changed them or runs them
/// before every start. `all`: also over what the user changed.
fn settings(dir: &Path, d: &Detection, spec: &AppSpec, names: &[String], all: bool) -> UpdateApp {
    let old = spec.project.clone().unwrap_or_default();
    let now = d.project.clone().unwrap_or_default();
    let installed = old.commands.contains_key("install");
    let mut u = UpdateApp {
        project: Some(now.clone()),
        ..Default::default()
    };
    let mut tasks = spec.tasks.clone();
    let found = d.task_specs();
    for name in names {
        if name == "run" {
            u.command = (d.own_commands > 0).then(|| d.suggestions[0].command.clone());
            continue;
        }
        if let Some(t) = found.iter().find(|t| &t.name == name) {
            match tasks.iter_mut().find(|x| &x.name == name) {
                Some(x) => {
                    // Only its text changed: a command the user changed stays.
                    if all || old.commands.get(name) != now.commands.get(name) {
                        x.command.clone_from(&t.command);
                    }
                    x.about.clone_from(&t.about);
                }
                None => tasks.push(t.clone()),
            }
            if name == "update" {
                u.update_task = Some(name.clone());
                u.update_self_restart = Some(d.update_self_restart);
            }
            continue;
        }
        let Some(was) = old.commands.get(name) else {
            continue;
        };
        let was = detect::resolve(dir, was, installed);
        let before = tasks.len();
        if spec.before_start.as_ref() != Some(name) {
            tasks.retain(|t| &t.name != name || plain(&t.command) != plain(&was));
        }
        if tasks.len() < before && spec.update_task.as_ref() == Some(name) {
            u.update_task = Some(String::new());
            u.update_self_restart = Some(false);
        }
    }
    if tasks != spec.tasks {
        u.tasks = Some(tasks);
    }
    u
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

"#;

const PLAYBOOK_END: &str = r#"## 4. On the server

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
                    r#"{"run":"npm run start","install":"npm ci","build":"npm run build","port":3000}"#,
                ),
            ],
        );
        assert_eq!(rules(&dir, Level::Problem), Vec::<&str>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_step_under_tasks_is_a_problem() {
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
        assert!(rules(&dir, Level::Problem).contains(&"steps"));
        let text = check(&dir, None).unwrap()[0].text.clone();
        assert!(text.contains("Move it out, next to \"run\""), "{text}");
        std::fs::write(
            dir.join("keeprun.json"),
            r#"{"run":"start.cmd","tasks":{"go":"start.cmd update"},"port":3000}"#,
        )
        .unwrap();
        assert_eq!(rules(&dir, Level::Problem), ["install"]);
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
            r#"{"run":"npm run serve","install":"npm install","port":1}"#,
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
            "{\n  \"run\": \"npm run start\",\n  \"install\": \"npm ci\",\n  \"build\": \"npm run build\"\n}\n"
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
                "python -m uvicorn main:app --port %PORT%",
            ),
            (
                r#"(if not exist .venv\Scripts\python.exe C:\Python\python.exe -m venv .venv) && "C:\my apps\x\.venv\Scripts\python.exe" -m pip install -r requirements.txt"#,
                "pip install -r requirements.txt",
            ),
            ("start.cmd", "start.cmd"),
        ] {
            assert_eq!(portable(dir, from), to);
        }
    }

    /// The app after `u` was saved, as the agent does.
    fn saved(s: &AppSpec, u: UpdateApp) -> AppSpec {
        let mut s = s.clone();
        s.command = u.command.unwrap_or(s.command);
        s.tasks = u.tasks.unwrap_or(s.tasks);
        if let Some(t) = u.update_task {
            s.update_task = (!t.is_empty()).then_some(t);
        }
        s.update_self_restart = u.update_self_restart.unwrap_or(s.update_self_restart);
        if let Some(p) = u.project {
            s.project = (p != Applied::default()).then_some(p);
        }
        s
    }

    fn task<'a>(s: &'a AppSpec, name: &str) -> Option<&'a str> {
        s.tasks
            .iter()
            .find(|t| t.name == name)
            .map(|t| t.command.as_str())
    }

    #[test]
    fn a_changed_text_of_a_task_leaves_its_command_alone() {
        let dir = folder("about", &[("a.cmd", ""), ("b.cmd", "")]);
        let write = |about: &str| {
            let text = format!(
                r#"{{ "run": "a.cmd", "tasks": {{ "t": {{ "command": "a.cmd", "about": "{about}" }} }} }}"#
            );
            std::fs::write(dir.join("keeprun.json"), text).unwrap();
        };
        write("one");
        let d = detect::detect(&dir).unwrap();
        let mut s: AppSpec = serde_json::from_value(serde_json::json!({
            "id": "x", "name": "x", "cwd": dir, "command": "a.cmd"
        }))
        .unwrap();
        s = saved(&s, apply(&dir, &d, &s).unwrap());
        assert_eq!(s.tasks[0].about.as_deref(), Some("one"));
        assert!(sync(&dir, &s).unwrap().is_none());

        s.tasks[0].command = "b.cmd".into();
        write("two");
        assert!(drift(&dir, &s).is_some());
        s = saved(&s, sync(&dir, &s).unwrap().unwrap());
        assert_eq!(s.tasks[0].about.as_deref(), Some("two"));
        assert_eq!(s.tasks[0].command, "b.cmd");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_follows_the_file_and_keeps_what_the_user_changed() {
        let dir = folder("sync", &[("start.cmd", ""), ("a.cmd", ""), ("b.cmd", "")]);
        let write = |text: &str| std::fs::write(dir.join("keeprun.json"), text).unwrap();
        write(
            r#"{"run":"start.cmd","install":"a.cmd i","build":"a.cmd b","tasks":{"seed":"a.cmd s","old":"a.cmd o"}}"#,
        );
        // Added before keeprun.json was there: nothing follows it until the user says so.
        let s = spec("node x.js", &[("mine", "x")]);
        assert_eq!(sync(&dir, &s), Ok(None));
        assert_eq!(drift(&dir, &s), Some(Drift::NotUsed));
        let d = detect::detect(&dir).unwrap();
        let mut s = saved(&s, apply(&dir, &d, &s).unwrap());
        assert_eq!(
            (s.command.as_str(), task(&s, "seed")),
            ("start.cmd", Some("a.cmd s"))
        );
        assert_eq!(task(&s, "mine"), Some("x"));
        assert_eq!(drift(&dir, &s), None);
        assert_eq!(sync(&dir, &s), Ok(None));

        // The user changes the start command. A pull changes the build and drops two tasks, one
        // of which the user changed.
        s.command = "start.cmd --mine".into();
        s.tasks
            .iter_mut()
            .find(|t| t.name == "old")
            .unwrap()
            .command = "b.cmd".into();
        write(r#"{"run":"start.cmd","install":"a.cmd i","build":"b.cmd","tasks":{}}"#);
        assert_eq!(
            drift(&dir, &s),
            Some(Drift::Changed(vec![
                "build".into(),
                "old".into(),
                "seed".into()
            ]))
        );
        let u = sync(&dir, &s).unwrap().unwrap();
        assert_eq!(u.command, None);
        let s = saved(&s, u);
        assert_eq!(task(&s, "build"), Some("b.cmd"));
        assert_eq!((task(&s, "seed"), task(&s, "old")), (None, Some("b.cmd")));
        assert_eq!(drift(&dir, &s), None);
        // Taking everything from the file undoes the user's own start command.
        let d = detect::detect(&dir).unwrap();
        assert_eq!(saved(&s, apply(&dir, &d, &s).unwrap()).command, "start.cmd");

        // An update command comes and goes.
        write(r#"{"run":"start.cmd","update":{"command":"start.cmd up","restart":"self"}}"#);
        let s = saved(&s, sync(&dir, &s).unwrap().unwrap());
        assert_eq!(
            (s.update_task.as_deref(), s.update_self_restart),
            (Some("update"), true)
        );
        assert_eq!(task(&s, "install"), None);
        write(r#"{"run":"start.cmd"}"#);
        let s = saved(&s, sync(&dir, &s).unwrap().unwrap());
        assert_eq!((s.update_task.as_deref(), task(&s, "update")), (None, None));

        // A mistake in the file stops the update. Without the file, the settings stay.
        write(r#"{"run":"start.cmd","buidl":"x"}"#);
        assert!(sync(&dir, &s).unwrap_err().contains("buidl"));
        assert!(matches!(drift(&dir, &s), Some(Drift::Unusable(_))));
        std::fs::remove_file(dir.join("keeprun.json")).unwrap();
        let s = saved(&s, sync(&dir, &s).unwrap().unwrap());
        assert_eq!(
            (s.command.as_str(), &s.project),
            ("start.cmd --mine", &None)
        );
        assert_eq!(drift(&dir, &s), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_app_stays_in_its_mode() {
        let dir = folder("sync-mode", &[("start.cmd", "")]);
        let write = |text: &str| std::fs::write(dir.join("keeprun.json"), text).unwrap();
        write(r#"{"run":{"demo":"start.cmd dev","production":"start.cmd"}}"#);
        let s = spec("start.cmd", &[]);
        assert_eq!(mode_of(&dir, &s).as_deref(), Some("production"));
        let d = detect::detect_in_mode(&dir, Some("production")).unwrap();
        let s = saved(&s, apply(&dir, &d, &s).unwrap());
        // Another mode's command is nothing to this app.
        write(r#"{"run":{"demo":"start.cmd x","production":"start.cmd"}}"#);
        assert_eq!((sync(&dir, &s), drift(&dir, &s)), (Ok(None), None));
        write(r#"{"run":{"demo":"start.cmd","live":"start.cmd"}}"#);
        assert!(sync(&dir, &s).unwrap_err().contains("--mode demo"));
        // With no mode given, every mode is checked.
        write(r#"{"run":{"demo":"npm run nope","live":"start.cmd"},"port":3000}"#);
        std::fs::write(dir.join("package.json"), PKG).unwrap();
        let found = check(&dir, None).unwrap();
        assert!(found
            .iter()
            .any(|f| f.text.starts_with("Mode demo: \"run\" uses the script")));
        assert!(!found
            .iter()
            .any(|f| f.text.starts_with("Mode live: \"run\" uses")));
        assert!(rules(&dir, Level::Problem).contains(&"install"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_start_command_that_builds_is_named() {
        let pkg =
            r#"{"scripts":{"start":"next build && next start","serve":"node build/index.js"}}"#;
        let dir = folder("builds-first", &[("package.json", pkg)]);
        assert!(builds_first(&dir, "npm run start"));
        assert!(!builds_first(&dir, "npm run serve"));
        assert!(!builds_first(&dir, "node build"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_writes_short_commands_for_python_and_dotnet() {
        let dir = folder(
            "init-py",
            &[("requirements.txt", "fastapi\nuvicorn\n"), ("main.py", "")],
        );
        let text = init(&dir).unwrap();
        assert_eq!(
            text,
            "{\n  \"run\": \"python -m uvicorn main:app --host 127.0.0.1 --port %PORT%\",\n  \"install\": \"pip install -r requirements.txt\",\n  \"port\": 8000\n}\n"
        );
        // Read back, it is what was detected.
        let before = detect::detect(&dir).unwrap();
        std::fs::write(dir.join("keeprun.json"), text).unwrap();
        let after = detect::detect(&dir).unwrap();
        assert_eq!(after.suggestions[0].command, before.suggestions[0].command);
        assert_eq!(after.tasks[0].command, before.tasks[0].command);
        assert!(
            !after.warnings.iter().any(|w| w.contains("not found")),
            "{:?}",
            after.warnings
        );
        let _ = std::fs::remove_dir_all(&dir);

        let dir = folder("init-net", &[("Api.csproj", "<Project/>")]);
        let text = init(&dir).unwrap();
        assert!(text.contains(r#""run": "publish\\Api.exe""#), "{text}");
        assert!(text.contains(r#""build": "dotnet publish Api.csproj -c Release -o publish""#));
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
