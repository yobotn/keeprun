//! Bringing an app to the newest code from the desktop: the Update button, and the schedule
//! an app opts into. The pull runs here, as the signed-in user with their Git credentials;
//! the install, build and migrate tasks (or the project's own update command) and the restart run in the agent, so they show in the
//! app's task log. The chain stops at the first step that fails, and the app keeps running on
//! what it has. Progress goes to the UI as `app-update` events.

use crate::agent::Agent;
use keeprun_core::update::{self, Note, Options, Step};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// An update of one app: running, or how it ended.
#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub id: String,
    pub running: bool,
    /// The step running now: "pull", "install", "build", "migrate", "update" or
    /// "restart".
    pub step: Option<String>,
    /// Unix time in milliseconds.
    pub started_at: u64,
    pub finished_at: Option<u64>,
    /// Started by the schedule, not a click.
    pub automatic: bool,
    /// New commits the pull brought.
    pub commits: u32,
    /// Steps that ran: "install", "build", "migrate", "update", "restart".
    pub done: Vec<String>,
    /// Changes no task of the app takes care of.
    pub notes: Vec<Note>,
    /// Why the update stopped. None when it worked.
    pub error: Option<String>,
    /// The step that failed, when one did.
    pub failed: Option<String>,
    /// Git refused the pull because of local changes: which, and whether discarding is offered.
    pub blocked: Option<keeprun_core::git::Blocked>,
}

/// The last update of each app, by id.
#[derive(Default)]
pub struct Updates {
    state: Mutex<HashMap<String, Progress>>,
    /// Apps whose last update pulled and then stopped at a step: whether that pull changed
    /// dependencies and migrations. The next update runs the steps the failed one owed,
    /// although its own pull brings nothing new.
    owed: Mutex<HashMap<String, (bool, bool)>>,
    /// The user chose Quit while an update ran: quit when the last one ends.
    quit: std::sync::atomic::AtomicBool,
}

impl Updates {
    pub fn get(&self, id: &str) -> Option<Progress> {
        self.state.lock().unwrap().get(id).cloned()
    }

    pub fn any_running(&self) -> bool {
        self.state.lock().unwrap().values().any(|p| p.running)
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|p| p.running)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Record the state and tell the UI.
fn publish<R: Runtime>(app: &AppHandle<R>, p: &Progress) {
    app.state::<Updates>()
        .state
        .lock()
        .unwrap()
        .insert(p.id.clone(), p.clone());
    let _ = app.emit("app-update", p);
}

/// Update one app. `interactive` lets Git ask for credentials, for a click. Returns how it
/// ended; a second update of an app that is being updated is refused.
pub async fn run<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
    interactive: bool,
    automatic: bool,
) -> Result<Progress, String> {
    let mut p = {
        let updates = app.state::<Updates>();
        let mut state = updates.state.lock().unwrap();
        if state.get(id).is_some_and(|p| p.running) {
            return Err("This app is being updated already.".into());
        }
        let p = Progress {
            id: id.to_string(),
            running: true,
            step: Some("pull".into()),
            started_at: now_ms(),
            automatic,
            ..Default::default()
        };
        state.insert(id.to_string(), p.clone());
        p
    };
    let _ = app.emit("app-update", &p);
    let result = chain(app, &mut p, interactive).await;
    p.running = false;
    p.step = None;
    p.finished_at = Some(now_ms());
    let updates = app.state::<Updates>();
    match result {
        Ok(()) => {
            updates.owed.lock().unwrap().remove(id);
        }
        Err((step, e)) => {
            p.failed = step;
            p.error = Some(e);
        }
    }
    publish(app, &p);
    if updates.quit.load(std::sync::atomic::Ordering::Relaxed) && !updates.any_running() {
        app.exit(0);
    }
    Ok(p)
}

/// Quit the desktop app, once no update runs: its steps run from here, and quitting between
/// two of them would leave an app stopped for its build, or built and not restarted. A second
/// Quit while waiting quits at once.
pub fn quit<R: Runtime>(app: &AppHandle<R>) {
    use std::sync::atomic::Ordering;
    let updates = app.state::<Updates>();
    if !updates.any_running() || updates.quit.swap(true, Ordering::Relaxed) {
        app.exit(0);
        return;
    }
    crate::tray::notify_quit_waits(app);
}

/// The steps, in order. An error names the step it happened in, when a step had begun.
async fn chain<R: Runtime>(
    app: &AppHandle<R>,
    p: &mut Progress,
    interactive: bool,
) -> Result<(), (Option<String>, String)> {
    let agent = Agent::new();
    let view = agent.app(&p.id).await.map_err(|e| (None, e))?;
    if view.task.as_ref().is_some_and(|t| t.running) {
        return Err((
            None,
            "A task is running for this app. Wait for it, then update.".into(),
        ));
    }
    let cwd = view.spec.cwd.to_string_lossy().to_string();
    let dir = cwd.clone();
    let pulled = tauri::async_runtime::spawn_blocking(move || {
        let path = Path::new(&dir);
        keeprun_core::git::pull(path, interactive).map_err(|e| {
            let blocked = keeprun_core::git::blocked_pull(path, &e);
            (e, blocked)
        })
    })
    .await
    .map_err(|e| (Some("pull".into()), e.to_string()))?
    .map_err(|(e, blocked)| {
        p.blocked = blocked;
        let e = match e.as_str() {
            "no-git" => "Git is not installed or not on PATH.".to_string(),
            _ => e,
        };
        (Some("pull".into()), e)
    })?;
    // What an update that stopped at a step still owes: its pull is done, so this one brought
    // nothing, and the install or migration it called for has not run.
    let mut pulled = pulled;
    let owed = {
        let updates = app.state::<Updates>();
        let mut owed = updates.owed.lock().unwrap();
        let before = owed.get(&p.id).copied();
        if let Some((dependencies, migrations)) = before {
            pulled.dependencies |= dependencies;
            pulled.migrations |= migrations;
        }
        if pulled.commits > 0 || before.is_some() {
            owed.insert(p.id.clone(), (pulled.dependencies, pulled.migrations));
        }
        before.is_some()
    };
    // The pull fetched too: the Git panel and the sidebar see the new state.
    let remotes = app.state::<crate::remotes::Remotes>();
    remotes.pulled(&cwd, &pulled.status);
    if let Some(c) = remotes.checked(&cwd) {
        let _ = app.emit("git-checked", &c);
    }
    p.commits = pulled.commits;
    let plan = update::plan(
        &view,
        Some(&pulled),
        Options {
            retry: owed,
            ..Options::default()
        },
    );
    p.notes = plan.notes.clone();
    let mut done: Vec<Step> = vec![];
    for step in &plan.steps {
        p.step = Some(step.kind().into());
        publish(app, p);
        if let Err(e) = run_step(&agent, &p.id, step).await {
            // Stopped for the build: start it again on what it has.
            if let Some(recover) = update::recovery(&done) {
                p.step = Some(recover.kind().into());
                publish(app, p);
                match run_step(&agent, &p.id, &recover).await {
                    Ok(()) => p.done.push(recover.kind().into()),
                    Err(e2) => {
                        return Err((
                            Some(step.kind().into()),
                            format!("{e} Starting the app again failed too: {e2}"),
                        ))
                    }
                }
            }
            return Err((Some(step.kind().into()), e));
        }
        done.push(step.clone());
        p.done.push(step.kind().into());
    }
    Ok(())
}

/// Run one step in the agent. A task step fails on a non-zero exit code.
async fn run_step(agent: &Agent, id: &str, step: &Step) -> Result<(), String> {
    match step {
        Step::Stop => agent.action(id, "stop").await.map(|_| ()),
        Step::Start => agent.action(id, "start").await.map(|_| ()),
        Step::Restart => agent.action(id, "restart").await.map(|_| ()),
        _ => {
            let task = step.task().unwrap_or_default();
            let since = now_ms().saturating_sub(1000);
            agent.run_task(id, task).await?;
            match agent.task_end(id, since).await? {
                Some(0) => Ok(()),
                Some(code) => Err(format!("The {task} task failed with exit code {code}.")),
                None => Err(format!("The {task} task was stopped.")),
            }
        }
    }
}

/// Update an app now, for a click: Git may ask for credentials.
#[tauri::command(async)]
pub async fn update_app<R: Runtime>(app: AppHandle<R>, id: String) -> Result<Progress, String> {
    run(&app, &id, true, false).await
}

/// After Git refused a pull for changes tools made to their own files: discard those changes,
/// then update again. The click is the user's consent. The shell reads the changes again
/// first and refuses when a person's edit is among them.
#[tauri::command(async)]
pub async fn discard_and_update<R: Runtime>(
    app: AppHandle<R>,
    id: String,
) -> Result<Progress, String> {
    if app.state::<Updates>().is_running(&id) {
        return Err("This app is being updated already.".into());
    }
    let view = Agent::new().app(&id).await?;
    let cwd = view.spec.cwd.clone();
    tauri::async_runtime::spawn_blocking(move || keeprun_core::git::discard_tool_changes(&cwd))
        .await
        .map_err(|e| e.to_string())??;
    run(&app, &id, true, false).await
}

/// The last update of an app since the desktop app started, running or ended.
#[tauri::command]
pub fn app_update<R: Runtime>(app: AppHandle<R>, id: String) -> Option<Progress> {
    app.state::<Updates>().get(&id)
}

/// One line for a notification: "New commits: 4. Installed, built, restarted."
pub fn summary(p: &Progress, words: &HashMap<String, String>) -> String {
    // A stop is reported by the start after it, and a start reads as a restart.
    let kinds: Vec<&str> = p
        .done
        .iter()
        .filter(|k| *k != "stop")
        .map(|k| if k == "start" { "restart" } else { k.as_str() })
        .collect();
    let done: Vec<&str> = kinds
        .iter()
        .map(|k| words.get(*k).map_or(*k, String::as_str))
        .collect();
    if words.is_empty() {
        let steps: Vec<Step> = kinds
            .iter()
            .map(|k| match *k {
                "install" => Step::Install(String::new()),
                "build" => Step::Build(String::new()),
                "migrate" => Step::Migrate(String::new()),
                "update" => Step::Update(String::new()),
                _ => Step::Restart,
            })
            .collect();
        return update::summary(p.commits, &steps);
    }
    let mut parts = vec![];
    if p.commits > 0 {
        parts.push(
            words
                .get("commits")
                .map(|t| t.replace("{count}", &p.commits.to_string()))
                .unwrap_or_else(|| format!("New commits: {}.", p.commits)),
        );
    }
    if !done.is_empty() {
        let s = done.join(", ");
        let mut chars = s.chars();
        let first: String = chars
            .next()
            .into_iter()
            .flat_map(char::to_uppercase)
            .collect();
        parts.push(format!("{first}{}.", chars.as_str()));
    }
    if parts.is_empty() {
        words
            .get("up_to_date")
            .cloned()
            .unwrap_or_else(|| "Already up to date.".into())
    } else {
        parts.join(" ")
    }
}
