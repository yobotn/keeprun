//! Bringing an app to the newest code: what to run after a pull, and in which order.
//!
//! One chain, the same from the CLI, the desktop app and its schedule: pull, install when a
//! dependency list changed, build when the app has a build task, migrate when a migration
//! changed, then restart. The pull runs as the signed-in user; the tasks run in the agent, so
//! they show in the app's task log. The chain stops at the first step that fails.
//!
//! Most apps keep running during the build and restart once it is done. An app whose build
//! writes over the files it serves (Next.js, for one) is stopped before the build instead,
//! with `stop_to_build`, and started again afterwards, also when a step failed.
//!
//! A development server builds as it runs: its update never runs the build task.
//!
//! A project that knows better how it updates says so with its own command, `update` in
//! keeprun.json or the app's `update_task`. Keeprun then pulls and runs that one command in
//! place of install, build and migrate, and restarts the app unless the command does.
//!
//! This module only plans. The clients run the steps, each with its own agent connection.

use crate::git::Pulled;
use crate::model::{AppSpec, AppView, TaskSpec};
use crate::{build, migrate};
use serde::Serialize;

/// One step after the pull.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

impl Plan {
    /// Nothing to do: no new commits and the build is current.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.notes.is_empty()
    }
}

/// The step to run after `done` when a later step failed: the start that follows a stop, so
/// a failed build never leaves the app down. None when nothing was stopped.
pub fn recovery(done: &[Step]) -> Option<Step> {
    (done.contains(&Step::Stop) && !done.contains(&Step::Start)).then_some(Step::Start)
}

/// What the caller allows.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Restart the app at the end when it runs.
    pub restart: bool,
    /// Run the migrate task when migrations changed.
    pub migrate: bool,
    /// An earlier update pulled the commits and then stopped at a step: run the steps now,
    /// although this pull brought nothing new.
    pub retry: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            restart: true,
            migrate: true,
            retry: false,
        }
    }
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
    build::task(&spec.tasks)
}

/// The steps after a pull of `app`. With no pull (`None`), only a stale build counts: the
/// code moved on in another way, e.g. a pull from a terminal.
pub fn plan(app: &AppView, pulled: Option<&Pulled>, opts: Options) -> Plan {
    let mut plan = Plan::default();
    let commits = pulled.map_or(0, |p| p.commits);
    let stale = app.build.as_ref().is_some_and(|b| b.stale);
    if commits == 0 && !stale && !opts.retry {
        return plan;
    }
    let tasks = &app.spec.tasks;
    let active = app.state.is_active();
    // The project's own command decides what the new code needs: nothing is guessed, and
    // nothing is missing.
    if let Some(t) = update_task(&app.spec) {
        let stop = active && app.spec.stop_to_build;
        if stop {
            plan.steps.push(Step::Stop);
        }
        plan.steps.push(Step::Update(t.name.clone()));
        if stop {
            plan.steps.push(Step::Start);
        } else if opts.restart && active && !app.spec.update_self_restart {
            plan.steps.push(Step::Restart);
        }
        return plan;
    }
    // A fresh clone has no packages at all, whatever the pull brought.
    if pulled.is_some_and(|p| p.dependencies) || build::packages_missing(&app.spec.cwd) {
        match install_task(tasks) {
            Some(t) => plan.steps.push(Step::Install(t.name.clone())),
            None if pulled.is_some_and(|p| p.dependencies) => plan.notes.push(Note::NoInstallTask),
            None => {}
        }
    }
    let build = build_task(&app.spec);
    let stop = build.is_some() && active && app.spec.stop_to_build;
    if stop {
        plan.steps.push(Step::Stop);
    }
    if let Some(t) = build {
        plan.steps.push(Step::Build(t.name.clone()));
    }
    if pulled.is_some_and(|p| p.migrations) && opts.migrate {
        match migrate::task(tasks) {
            Some(t) => plan.steps.push(Step::Migrate(t.name.clone())),
            None => plan.notes.push(Note::NoMigrateTask),
        }
    }
    if stop {
        // Stopped for the build: it starts again whatever the caller asked.
        plan.steps.push(Step::Start);
    } else if opts.restart && active {
        plan.steps.push(Step::Restart);
    }
    plan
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
    use crate::git::GitStatus;
    use crate::model::{AppState, BuildStatus};

    fn app(tasks: &[(&str, &str)], state: AppState, stale: Option<bool>) -> AppView {
        let spec: AppSpec = serde_json::from_value(serde_json::json!({
            "id": "shop", "name": "Shop", "cwd": "C:\\\\apps\\\\shop", "command": "npm start",
            "tasks": tasks.iter().map(|(n, c)| serde_json::json!({ "name": n, "command": c })).collect::<Vec<_>>(),
        }))
        .unwrap();
        let build = stale.map(|stale| BuildStatus {
            task: "build".into(),
            commit: "b".repeat(40),
            built_commit: Some("a".repeat(40)),
            built_at: Some(1),
            stale,
        });
        serde_json::from_value(serde_json::json!({
            "id": spec.id, "name": spec.name, "cwd": spec.cwd, "command": spec.command,
            "tasks": spec.tasks, "state": state, "pid": null, "exit_code": null,
            "started_at": null, "next_restart_at": null, "stats": null, "build": build,
        }))
        .unwrap()
    }

    fn pulled(commits: u32, dependencies: bool, migrations: bool) -> Pulled {
        Pulled {
            commits,
            dependencies,
            migrations,
            status: GitStatus::default(),
        }
    }

    #[test]
    fn runs_the_steps_in_order() {
        let a = app(
            &[
                ("migrate", "npx prisma migrate deploy"),
                ("build", "npm run build"),
                ("install", "npm ci"),
            ],
            AppState::Running,
            Some(false),
        );
        let p = plan(&a, Some(&pulled(3, true, true)), Options::default());
        assert_eq!(
            p.steps,
            [
                Step::Install("install".into()),
                Step::Build("build".into()),
                Step::Migrate("migrate".into()),
                Step::Restart
            ]
        );
        assert!(p.notes.is_empty());
        assert_eq!(
            summary(3, &p.steps),
            "New commits: 3. Installed, built, migrated, restarted."
        );
    }

    #[test]
    fn notes_what_no_task_does_and_respects_options() {
        let a = app(
            &[("build", "npm run build")],
            AppState::Stopped,
            Some(false),
        );
        let p = plan(&a, Some(&pulled(1, true, true)), Options::default());
        assert_eq!(p.steps, [Step::Build("build".into())]);
        assert_eq!(p.notes, [Note::NoInstallTask, Note::NoMigrateTask]);
        assert!(p.notes[0].text("shop").contains("--add install"));
        let a = app(
            &[("migrate", "npx prisma migrate deploy")],
            AppState::Running,
            None,
        );
        let p = plan(
            &a,
            Some(&pulled(1, false, true)),
            Options {
                restart: false,
                migrate: false,
                retry: false,
            },
        );
        assert!(p.is_empty());
    }

    #[test]
    fn a_retry_runs_the_steps_the_failed_update_owed() {
        let a = app(
            &[
                ("migrate", "npx prisma migrate deploy"),
                ("build", "npm run build"),
                ("install", "npm ci"),
            ],
            AppState::Running,
            Some(false),
        );
        // The first update pulled and stopped at the install: this pull brings nothing, and
        // the build is not behind the code. Without the retry there would be nothing to do.
        let owed = pulled(0, true, true);
        assert!(plan(&a, Some(&owed), Options::default()).is_empty());
        let p = plan(
            &a,
            Some(&owed),
            Options {
                retry: true,
                ..Options::default()
            },
        );
        assert_eq!(
            p.steps,
            [
                Step::Install("install".into()),
                Step::Build("build".into()),
                Step::Migrate("migrate".into()),
                Step::Restart
            ]
        );
    }

    #[test]
    fn nothing_to_do_without_commits_unless_the_build_is_stale() {
        let a = app(
            &[("build", "npm run build")],
            AppState::Running,
            Some(false),
        );
        assert!(plan(&a, Some(&pulled(0, false, false)), Options::default()).is_empty());
        assert!(plan(&a, None, Options::default()).is_empty());
        let a = app(&[("build", "npm run build")], AppState::Running, Some(true));
        let p = plan(&a, None, Options::default());
        assert_eq!(p.steps, [Step::Build("build".into()), Step::Restart]);
        assert_eq!(summary(0, &p.steps), "Built, restarted.");
        assert_eq!(summary(0, &[]), "Already up to date.");
    }

    #[test]
    fn finds_the_install_task_by_name_or_command() {
        let t = |n: &str, c: &str| TaskSpec {
            name: n.into(),
            command: c.into(),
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
        let mut a = app(
            &[
                ("build", "npm run build"),
                ("migrate", "npx prisma migrate deploy"),
            ],
            AppState::Running,
            Some(false),
        );
        a.spec.stop_to_build = true;
        let p = plan(
            &a,
            Some(&pulled(2, false, true)),
            Options {
                restart: false,
                migrate: true,
                retry: false,
            },
        );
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
        // The build failed after the stop: the app starts again.
        assert_eq!(recovery(&[Step::Stop]), Some(Step::Start));
        assert_eq!(recovery(&[Step::Stop, Step::Start]), None);
        assert_eq!(recovery(&[Step::Install("install".into())]), None);
        // A stopped app is not started by an update.
        a.state = AppState::Stopped;
        let p = plan(&a, Some(&pulled(1, false, false)), Options::default());
        assert_eq!(p.steps, [Step::Build("build".into())]);
    }

    #[test]
    fn the_projects_own_command_replaces_the_steps() {
        let mut a = app(
            &[
                ("install", "npm ci"),
                ("build", "npm run build"),
                ("update", "start.cmd update"),
            ],
            AppState::Running,
            Some(false),
        );
        // A task that is only named update is never run by an update.
        let p = plan(&a, Some(&pulled(2, true, true)), Options::default());
        assert!(!p.steps.iter().any(|s| s.kind() == "update"));

        a.spec.update_task = Some("update".into());
        let update = Step::Update("update".into());
        let p = plan(&a, Some(&pulled(2, true, true)), Options::default());
        assert_eq!(p.steps, [update.clone(), Step::Restart]);
        // No migrate task, and no note about it: the command takes care of it.
        assert!(p.notes.is_empty());
        assert_eq!(
            summary(2, &p.steps),
            "New commits: 2. Update command finished, restarted."
        );

        // The command puts the new code live: no restart, and none is claimed.
        a.spec.update_self_restart = true;
        let p = plan(&a, Some(&pulled(2, true, true)), Options::default());
        assert_eq!(p.steps, [update.clone()]);
        assert_eq!(
            summary(2, &p.steps),
            "New commits: 2. Update command finished."
        );

        // Stopped for the update: it starts again whoever restarts it otherwise.
        a.spec.stop_to_build = true;
        let p = plan(&a, Some(&pulled(1, false, false)), Options::default());
        assert_eq!(p.steps, [Step::Stop, update.clone(), Step::Start]);

        // Nothing new: nothing runs. Pulled another way: the command runs.
        a.spec.stop_to_build = false;
        assert!(plan(&a, Some(&pulled(0, false, false)), Options::default()).is_empty());
        a.build.as_mut().unwrap().stale = true;
        assert_eq!(plan(&a, None, Options::default()).steps, [update.clone()]);

        // A stopped app is updated and stays stopped.
        a.state = AppState::Stopped;
        a.spec.update_self_restart = false;
        let p = plan(&a, Some(&pulled(1, false, false)), Options::default());
        assert_eq!(p.steps, [update]);
    }

    #[test]
    fn never_builds_a_development_server() {
        let mut a = app(&[("build", "npm run build")], AppState::Running, Some(true));
        a.spec.command = "npm run dev".into();
        let p = plan(&a, Some(&pulled(1, false, false)), Options::default());
        assert_eq!(p.steps, [Step::Restart]);
    }
}
