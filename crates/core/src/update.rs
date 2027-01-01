//! Bringing an app to the newest code: what to run after a pull, and in which order.
//!
//! One chain, the same from the CLI, the desktop app and its schedule: pull, install when a
//! dependency list changed, build when the app has a build task, migrate when a migration
//! changed, then restart. The pull of an update somebody asks for runs in the client, as the
//! signed-in user, who has the Git credentials; that of an automatic one runs in the agent when
//! its Git can read the repository. Everything after it runs in the agent, so closing the
//! client never leaves an app half updated. The chain stops at the first step that fails.
//!
//! The agent keeps the commit of the last update that finished. What an update has to do is
//! what changed since that commit, not since the last pull: an update that failed, a pull from
//! a terminal or by another app in the same repository leaves nothing out.
//!
//! Most apps keep running during the build and restart once it is done. An app whose build
//! writes over the files it serves (Next.js, for one) is stopped before the build instead,
//! with `stop_to_build`, and started again afterwards, also when a step failed. So is every
//! .NET, Rust and Go app: Windows does not let a build replace a program that runs.
//!
//! A development server builds as it runs: its update never runs the build task.
//!
//! A project that knows better how it updates says so with its own command, `update` in
//! keeprun.json or the app's `update_task`. Keeprun then pulls and runs that one command in
//! place of install, build and migrate, and restarts the app unless the command does.
//!
//! This module only plans. The agent runs the steps.

use crate::model::{AppSpec, TaskSpec, UpdateApp};
use crate::{build, check, git, migrate};
use serde::{Deserialize, Serialize};

/// One step after the pull.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Run the saved task that installs dependencies.
    Install(String),
    /// Stop the app, whose build writes over the files it serves.
    Stop,
    /// Run the saved task that builds the app.
    Build(String),
    /// Run the saved task that applies migrations.
    Migrate(String),
    /// Run the project's own update command, in place of the three above.
    Update(String),
    /// Start the app again after a stop.
    Start,
    /// Restart the app, which runs.
    Restart,
}

impl Step {
    /// The kind of step: "install", "stop", "build", "migrate", "update", "start" or
    /// "restart".
    pub fn kind(&self) -> &'static str {
        match self {
            Step::Install(_) => "install",
            Step::Stop => "stop",
            Step::Build(_) => "build",
            Step::Migrate(_) => "migrate",
            Step::Update(_) => "update",
            Step::Start => "start",
            Step::Restart => "restart",
        }
    }

    /// The saved task the step runs, if it runs one.
    pub fn task(&self) -> Option<&str> {
        match self {
            Step::Install(t) | Step::Build(t) | Step::Migrate(t) | Step::Update(t) => Some(t),
            Step::Stop | Step::Start | Step::Restart => None,
        }
    }

    /// What the step did, for a summary: "installed", "built", "migrated", "restarted". None
    /// for the stop, which the start that follows it reports.
    pub fn done(&self) -> Option<&'static str> {
        match self {
            Step::Install(_) => Some("installed"),
            Step::Stop => None,
            Step::Build(_) => Some("built"),
            Step::Migrate(_) => Some("migrated"),
            Step::Update(_) => Some("update command finished"),
            Step::Start | Step::Restart => Some("restarted"),
        }
    }
}

/// Something the pull changed that no task of the app takes care of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Note {
    /// A dependency list changed and the app has no install task.
    NoInstallTask,
    /// A migration changed and the app has no migrate task.
    NoMigrateTask,
}

impl Note {
    /// The note as a sentence, with the command that adds the task.
    pub fn text(self, id: &str) -> String {
        match self {
            Note::NoInstallTask => format!(
                "Dependencies changed, and {id} has no install task to install them \
                 (keeprun tasks {id} --add install -- <command>)."
            ),
            Note::NoMigrateTask => format!(
                "Migrations changed, and {id} has no migrate task to apply them \
                 (keeprun tasks {id} --add migrate -- <command>)."
            ),
        }
    }
}

/// What to run, and what the user has to do by hand because no task does it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Things a step would have done, had the app a task for them.
    pub notes: Vec<Note>,
}

/// Body of `POST /apps/{id}/update`, sent after the pull: what the checked-out code changed
/// since the app's last finished update, which Git tells and the agent cannot ask it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    /// New commits this pull brought, for the summary.
    #[serde(default)]
    pub commits: u32,
    /// A file that lists dependencies changed.
    #[serde(default)]
    pub dependencies: bool,
    /// A migration was added or changed.
    #[serde(default)]
    pub migrations: bool,
    /// Restart the app at the end when it runs.
    #[serde(default = "yes")]
    pub restart: bool,
    /// Run the migrate task when migrations changed.
    #[serde(default = "yes")]
    pub migrate: bool,
    /// What the pulled keeprun.json says otherwise than the one the app took its settings from.
    /// The agent saves it before it plans the steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<UpdateApp>,
    /// The agent's own schedule asks, not a person.
    #[serde(skip)]
    pub automatic: bool,
}

fn yes() -> bool {
    true
}

impl Default for Request {
    fn default() -> Self {
        Self {
            commits: 0,
            dependencies: false,
            migrations: false,
            restart: true,
            migrate: true,
            settings: None,
            automatic: false,
        }
    }
}

impl Request {
    /// What to ask the agent after `pulled` arrived in the app's folder. An error is about the
    /// project's keeprun.json, and nothing was changed: the app runs on, and the update is owed.
    pub fn after_pull(spec: &AppSpec, pulled: &git::Pulled) -> Result<Self, String> {
        let settings = check::sync(&spec.cwd, spec)?;
        let install = |p: &Option<crate::model::Applied>| {
            p.as_ref().and_then(|p| p.commands.get("install").cloned())
        };
        let installs_otherwise = settings
            .as_ref()
            .and_then(|s| install(&s.project))
            .is_some_and(|new| Some(new) != install(&spec.project));
        Ok(Self {
            commits: pulled.commits,
            dependencies: pulled.dependencies || installs_otherwise,
            migrations: pulled.migrations,
            settings,
            ..Default::default()
        })
    }
}

/// An update of an app: running, or how it ended. The last one is kept.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub running: bool,
    /// The step running now, see `Step::kind`.
    #[serde(default)]
    pub step: Option<String>,
    /// Unix time in milliseconds.
    pub started_at: u64,
    #[serde(default)]
    pub finished_at: Option<u64>,
    /// The commit it brings the app to.
    pub commit: String,
    /// New commits the pull brought.
    #[serde(default)]
    pub commits: u32,
    /// Steps that finished.
    #[serde(default)]
    pub done: Vec<Step>,
    /// Changes no task of the app takes care of.
    #[serde(default)]
    pub notes: Vec<Note>,
    /// The step that failed, when one did.
    #[serde(default)]
    pub failed: Option<String>,
    /// Why the update stopped. None when it worked.
    #[serde(default)]
    pub error: Option<String>,
    /// Failed updates to this commit in a row, this one included.
    #[serde(default)]
    pub tries: u32,
    /// Started by the agent's own schedule.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
}

/// Failed updates to one commit before the schedule waits for a newer one: each try may stop
/// the app for its build.
pub const MAX_TRIES: u32 = 3;

/// A timed update runs within this many minutes after its time, once a day.
const WINDOW_MINUTES: u32 = 60;

/// Whether an app's `auto_update` lets it update at this moment. None: not now. A timed update
/// comes with the day it counts for, so it runs once a day; "now" has none.
pub fn due_day(when: &str) -> Option<Option<i32>> {
    if when == "now" {
        return Some(None);
    }
    let (h, m) = crate::model::time_of_day(when)?;
    window_day(time::OffsetDateTime::now_local().ok()?, h, m).map(Some)
}

/// The day of the time `h:m` when `now` is within the hour after it: an update of another app,
/// or a slow fetch, may hold the schedule past the minute itself. Past midnight it is still the
/// day before.
fn window_day(now: time::OffsetDateTime, h: u8, m: u8) -> Option<i32> {
    let minute = u32::from(now.hour()) * 60 + u32::from(now.minute());
    let target = u32::from(h) * 60 + u32::from(m);
    let since = (minute + 24 * 60 - target) % (24 * 60);
    (since < WINDOW_MINUTES).then(|| {
        (now - time::Duration::minutes(i64::from(since)))
            .date()
            .to_julian_day()
    })
}

/// Answer to `POST /apps/{id}/update`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Started {
    /// False when the app is up to date: nothing runs.
    pub started: bool,
    pub app: crate::model::AppView,
}

/// The saved task that installs dependencies: one named "install", or the first whose
/// command is a package manager install.
pub fn install_task(tasks: &[TaskSpec]) -> Option<&TaskSpec> {
    const INSTALLS: &[&str] = &[
        "npm ci",
        "npm install",
        "npm i ",
        "pnpm install",
        "pnpm i ",
        "yarn install",
        "yarn",
        "bun install",
        "pip install",
        "uv sync",
        "poetry install",
        "dotnet restore",
    ];
    tasks
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case("install"))
        .or_else(|| {
            tasks.iter().find(|t| {
                let c = t.command.trim().to_ascii_lowercase();
                INSTALLS.iter().any(|i| c == i.trim() || c.starts_with(i))
            })
        })
}

/// The saved task named `step`: an app that follows its keeprun.json has its steps by name, and
/// nothing is guessed.
fn named<'a>(spec: &'a AppSpec, step: &str) -> Option<&'a TaskSpec> {
    spec.tasks.iter().find(|t| t.name == step)
}

/// The task an update installs the packages with.
pub fn install_step(spec: &AppSpec) -> Option<&TaskSpec> {
    match spec.project {
        Some(_) => named(spec, "install"),
        None => install_task(&spec.tasks),
    }
}

/// The task that applies pending migrations.
pub fn migrate_step(spec: &AppSpec) -> Option<&TaskSpec> {
    match spec.project {
        Some(_) => named(spec, "migrate"),
        None => migrate::task(&spec.tasks),
    }
}

/// The tasks an update runs, by step, for the screens that say so.
pub fn steps(spec: &AppSpec) -> std::collections::BTreeMap<String, String> {
    [
        ("install", install_step(spec)),
        ("build", build_task(spec)),
        ("migrate", migrate_step(spec)),
        ("update", update_task(spec)),
    ]
    .into_iter()
    .filter_map(|(step, t)| Some((step.to_string(), t?.name.clone())))
    .collect()
}

/// The project's own update command, when the app has one.
pub fn update_task(spec: &AppSpec) -> Option<&TaskSpec> {
    let name = spec.update_task.as_ref()?;
    spec.tasks.iter().find(|t| &t.name == name)
}

/// The task that brings the app to the checked-out code, which says whether the app is behind
/// it: the project's own update command, else the build task. None for a development server,
/// which builds as it runs, unless its project has an update command.
pub fn code_task(spec: &AppSpec) -> Option<&TaskSpec> {
    update_task(spec).or_else(|| build_task(spec))
}

/// The build task an update runs: none for a development server, which builds as it runs.
pub fn build_task(spec: &AppSpec) -> Option<&TaskSpec> {
    if build::dev_server(&spec.cwd, &spec.command) {
        return None;
    }
    match spec.project {
        Some(_) => named(spec, "build"),
        None => build::task(&spec.tasks),
    }
}

/// The steps that bring an app to the checked-out code. `runs`: the app runs, or should.
/// `first`: no update of the app ever finished and nothing is installed or built, such as a
/// fresh clone, so every step is owed.
pub fn plan(spec: &AppSpec, runs: bool, first: bool, r: &Request) -> Plan {
    let mut plan = Plan::default();
    // The project's own command decides what the new code needs: nothing is guessed, and
    // nothing is missing.
    if let Some(t) = update_task(spec) {
        let stop = runs && spec.stop_to_build;
        if stop {
            plan.steps.push(Step::Stop);
        }
        plan.steps.push(Step::Update(t.name.clone()));
        if stop {
            plan.steps.push(Step::Start);
        } else if r.restart && runs && !spec.update_self_restart {
            plan.steps.push(Step::Restart);
        }
        return plan;
    }
    if first || r.dependencies || build::packages_missing(&spec.cwd) {
        match install_step(spec) {
            Some(t) => plan.steps.push(Step::Install(t.name.clone())),
            None if r.dependencies => plan.notes.push(Note::NoInstallTask),
            None => {}
        }
    }
    let build = build_task(spec);
    let stop = build.is_some() && runs && (spec.stop_to_build || build::locks_output(&spec.cwd));
    if stop {
        plan.steps.push(Step::Stop);
    }
    if let Some(t) = build {
        plan.steps.push(Step::Build(t.name.clone()));
    }
    if (first || r.migrations) && r.migrate {
        match migrate_step(spec) {
            Some(t) => plan.steps.push(Step::Migrate(t.name.clone())),
            None if r.migrations => plan.notes.push(Note::NoMigrateTask),
            None => {}
        }
    }
    if stop {
        // Stopped for the build: it starts again whatever the caller asked.
        plan.steps.push(Step::Start);
    } else if r.restart && runs {
        plan.steps.push(Step::Restart);
    }
    plan
}

/// Whether the app has a build, or an update command of its own, that never ran here.
pub fn never_built(spec: &AppSpec) -> bool {
    (build_task(spec).is_some() && build::never_built(&spec.cwd))
        || (code_task(spec).is_some() && build::output_missing(&spec.cwd, &spec.command))
}

/// Whether nothing was installed or built for the app yet, such as in a fresh clone.
pub fn fresh(spec: &AppSpec) -> bool {
    build::packages_missing(&spec.cwd)
        || never_built(spec)
        || install_step(spec).is_some_and(|t| build::venv_missing(&spec.cwd, &t.command))
}

/// One line that says what happened: "New commits: 4. Installed, built, restarted."
pub fn summary(commits: u32, done: &[Step]) -> String {
    let mut parts = vec![];
    if commits > 0 {
        parts.push(format!("New commits: {commits}."));
    }
    let words: Vec<&str> = done.iter().filter_map(Step::done).collect();
    if !words.is_empty() {
        let mut words = words.join(", ");
        let first = words.remove(0).to_ascii_uppercase();
        parts.push(format!("{first}{words}."));
    }
    if parts.is_empty() {
        "Already up to date.".into()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timed_updates_run_within_the_hour_also_past_midnight() {
        use time::macros::datetime;
        let at = |t: time::PrimitiveDateTime| t.assume_utc();
        let day = window_day(at(datetime!(2026-12-03 03:00)), 3, 0);
        assert!(day.is_some());
        assert_eq!(window_day(at(datetime!(2026-12-03 03:59)), 3, 0), day);
        assert_eq!(window_day(at(datetime!(2026-12-03 04:00)), 3, 0), None);
        assert_eq!(window_day(at(datetime!(2026-12-03 02:59)), 3, 0), None);
        // 23:30: the window runs into the next day, which still counts as the day before.
        let late = window_day(at(datetime!(2026-12-03 23:45)), 23, 30);
        assert!(late.is_some());
        assert_eq!(window_day(at(datetime!(2026-12-04 00:20)), 23, 30), late);
        assert_eq!(window_day(at(datetime!(2026-12-04 00:30)), 23, 30), None);
        assert_eq!(due_day("now"), Some(None));
        assert_eq!(due_day("soon"), None);
    }

    fn app(tasks: &[(&str, &str)]) -> AppSpec {
        serde_json::from_value(serde_json::json!({
            "id": "shop", "name": "Shop", "cwd": "C:\\apps\\shop", "command": "npm start",
            "tasks": tasks.iter().map(|(n, c)| serde_json::json!({ "name": n, "command": c })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    fn changed(dependencies: bool, migrations: bool) -> Request {
        Request {
            commits: 1,
            dependencies,
            migrations,
            ..Default::default()
        }
    }

    const ALL: &[(&str, &str)] = &[
        ("migrate", "npx prisma migrate deploy"),
        ("build", "npm run build"),
        ("install", "npm ci"),
    ];

    #[test]
    fn runs_the_steps_in_order() {
        let a = app(ALL);
        let all = [
            Step::Install("install".into()),
            Step::Build("build".into()),
            Step::Migrate("migrate".into()),
            Step::Restart,
        ];
        let p = plan(&a, true, false, &changed(true, true));
        assert_eq!(p.steps, all);
        assert!(p.notes.is_empty());
        assert_eq!(
            summary(3, &p.steps),
            "New commits: 3. Installed, built, migrated, restarted."
        );
        // A fresh clone owes every step, whatever changed. It is not started.
        let p = plan(&a, false, true, &changed(false, false));
        assert_eq!(p.steps, all[..3]);
        // Only code changed: no install and no migration.
        let p = plan(&a, true, false, &changed(false, false));
        assert_eq!(p.steps, [Step::Build("build".into()), Step::Restart]);
        assert_eq!(summary(0, &[]), "Already up to date.");
    }

    #[test]
    fn notes_what_no_task_does_and_respects_options() {
        let a = app(&[("build", "npm run build")]);
        let p = plan(&a, false, false, &changed(true, true));
        assert_eq!(p.steps, [Step::Build("build".into())]);
        assert_eq!(p.notes, [Note::NoInstallTask, Note::NoMigrateTask]);
        assert!(p.notes[0].text("shop").contains("--add install"));
        // Nothing changed in a fresh clone: no note about tasks it may not need.
        assert!(plan(&a, false, true, &changed(false, false))
            .notes
            .is_empty());
        let a = app(&[("migrate", "npx prisma migrate deploy")]);
        let r = Request {
            restart: false,
            migrate: false,
            ..changed(false, true)
        };
        assert_eq!(plan(&a, true, false, &r), Plan::default());
    }

    #[test]
    fn a_missing_virtual_environment_is_a_first_install() {
        let dir = std::env::temp_dir().join(format!("keeprun-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = app(&[(
            "install",
            r"python -m venv .venv && .venv\Scripts\python.exe -m pip install -r requirements.txt",
        )]);
        a.cwd = dir.clone();
        assert!(fresh(&a));
        std::fs::create_dir_all(dir.join(".venv")).unwrap();
        assert!(!fresh(&a));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finds_the_install_task_by_name_or_command() {
        let t = |n: &str, c: &str| TaskSpec {
            name: n.into(),
            command: c.into(),
            about: None,
        };
        let tasks = [
            t("deps", "pnpm install --frozen-lockfile"),
            t("install", "npm ci"),
        ];
        assert_eq!(install_task(&tasks).unwrap().name, "install");
        let tasks = [t("test", "npm test"), t("deps", "npm ci")];
        assert_eq!(install_task(&tasks).unwrap().name, "deps");
        assert!(install_task(&[t("test", "npm test")]).is_none());
    }

    #[test]
    fn stops_for_the_build_and_always_starts_again() {
        let mut a = app(ALL);
        a.stop_to_build = true;
        let r = Request {
            restart: false,
            ..changed(false, true)
        };
        let p = plan(&a, true, false, &r);
        assert_eq!(
            p.steps,
            [
                Step::Stop,
                Step::Build("build".into()),
                Step::Migrate("migrate".into()),
                Step::Start
            ]
        );
        assert_eq!(
            summary(2, &p.steps),
            "New commits: 2. Built, migrated, restarted."
        );
        // A stopped app is not started by an update.
        let p = plan(&a, false, false, &changed(false, false));
        assert_eq!(p.steps, [Step::Build("build".into())]);
    }

    #[test]
    fn the_projects_own_command_replaces_the_steps() {
        let mut a = app(&[
            ("install", "npm ci"),
            ("build", "npm run build"),
            ("update", "start.cmd update"),
        ]);
        // A task that is only named update is never run by an update.
        let r = changed(true, true);
        let p = plan(&a, true, false, &r);
        assert!(!p.steps.iter().any(|s| s.kind() == "update"));

        a.update_task = Some("update".into());
        let update = Step::Update("update".into());
        let p = plan(&a, true, false, &r);
        assert_eq!(p.steps, [update.clone(), Step::Restart]);
        // No migrate task, and no note about it: the command takes care of it.
        assert!(p.notes.is_empty());
        assert_eq!(
            summary(2, &p.steps),
            "New commits: 2. Update command finished, restarted."
        );

        // The command puts the new code live: no restart, and none is claimed.
        a.update_self_restart = true;
        assert_eq!(
            plan(&a, true, false, &r).steps,
            std::slice::from_ref(&update)
        );

        // Stopped for the update: it starts again whoever restarts it otherwise.
        a.stop_to_build = true;
        let p = plan(&a, true, false, &r);
        assert_eq!(p.steps, [Step::Stop, update.clone(), Step::Start]);

        // A stopped app is updated and stays stopped.
        a.update_self_restart = false;
        assert_eq!(plan(&a, false, false, &r).steps, [update]);
    }

    #[test]
    fn never_builds_a_development_server() {
        let mut a = app(&[("build", "npm run build")]);
        a.command = "npm run dev".into();
        let p = plan(&a, true, false, &changed(false, false));
        assert_eq!(p.steps, [Step::Restart]);
    }

    #[test]
    fn an_app_with_a_keeprun_json_has_its_steps_by_name() {
        let mut a = app(&[
            ("setup", "npm ci"),
            ("bundle", "npm run build"),
            ("install", "x.cmd"),
        ]);
        assert_eq!(steps(&a)["build"], "bundle");
        a.project = Some(crate::model::Applied::default());
        let s = steps(&a);
        assert_eq!(s.get("install").map(String::as_str), Some("install"));
        assert_eq!((s.get("build"), s.get("migrate")), (None, None));
    }

    #[test]
    fn a_program_windows_locks_stops_for_its_build() {
        let dir = std::env::temp_dir().join(format!("keeprun-plan-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = app(&[("build", "dotnet publish -c Release -o publish")]);
        a.cwd.clone_from(&dir);
        let kinds = |a: &AppSpec| {
            let p = plan(a, true, false, &Request::default());
            p.steps.iter().map(Step::kind).collect::<Vec<_>>()
        };
        assert_eq!(kinds(&a), ["build", "restart"]);
        std::fs::write(dir.join("Api.csproj"), "<Project/>").unwrap();
        assert_eq!(kinds(&a), ["stop", "build", "start"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
