//! Bringing an app to the newest code from the desktop: the Update button, and the schedule
//! an app opts into. The pull runs here, as the signed-in user with their Git credentials.
//! The steps after it run in the agent, which finishes them also when this app quits. Progress
//! goes to the UI as `app-update` events.

use crate::agent::Agent;
use keeprun_core::update::{self, Note, Request, Run, Step};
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
    /// The user chose Quit during a pull: quit once the agent has the update.
    quit: std::sync::atomic::AtomicBool,
}

impl Updates {
    pub fn get(&self, id: &str) -> Option<Progress> {
        self.state.lock().unwrap().get(id).cloned()
    }

    /// Whether an update is at its pull, the one part that runs here.
    pub fn any_pulling(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .values()
            .any(|p| p.running && p.step.as_deref() == Some("pull"))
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
    if let Err((step, e)) = result {
        p.failed = step;
        p.error = Some(e);
    }
    publish(app, &p);
    quit_if_asked(app);
    Ok(p)
}

fn quit_if_asked<R: Runtime>(app: &AppHandle<R>) {
    let updates = app.state::<Updates>();
    if updates.quit.load(std::sync::atomic::Ordering::Relaxed) && !updates.any_pulling() {
        app.exit(0);
    }
}

/// Quit the desktop app, once no update is at its pull: quitting then would leave the new code
/// checked out and nobody to tell the agent. A second Quit while waiting quits at once.
pub fn quit<R: Runtime>(app: &AppHandle<R>) {
    use std::sync::atomic::Ordering;
    let updates = app.state::<Updates>();
    if !updates.any_pulling() || updates.quit.swap(true, Ordering::Relaxed) {
        app.exit(0);
        return;
    }
    crate::tray::notify_quit_waits(app);
}

/// The pull here, then the steps in the agent. An error names the step it happened in, when a
/// step had begun.
async fn chain<R: Runtime>(
    app: &AppHandle<R>,
    p: &mut Progress,
    interactive: bool,
) -> Result<(), (Option<String>, String)> {
    let agent = Agent::new();
    let view = agent.app(&p.id).await.map_err(|e| (None, e))?;
    if view.pulling || view.update.as_ref().is_some_and(|u| u.running) {
        return Err((None, "This app is being updated already.".into()));
    }
    if view.task.as_ref().is_some_and(|t| t.running) {
        return Err((
            None,
            "A task is running for this app. Wait for it, then update.".into(),
        ));
    }
    let cwd = view.spec.cwd.to_string_lossy().to_string();
    let dir = cwd.clone();
    let since = view.deployed.clone();
    let pulled = tauri::async_runtime::spawn_blocking(move || {
        let path = Path::new(&dir);
        keeprun_core::git::pull_since(path, since.as_deref(), interactive).map_err(|e| {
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
    // The pull fetched too: the Git panel and the sidebar see the new state.
    let remotes = app.state::<crate::remotes::Remotes>();
    remotes.pulled(&cwd, &pulled.status);
    if let Some(c) = remotes.checked(&cwd) {
        let _ = app.emit("git-checked", &c);
    }
    p.commits = pulled.commits;
    // Also reads the pulled keeprun.json: a mistake in it stops the update here.
    let body = Request::after_pull(&view.spec, &pulled).map_err(|e| (Some("pull".into()), e))?;
    let begun = agent.update(&p.id, &body).await.map_err(|e| (None, e))?;
    let Some(mut run) = begun.app.update.filter(|_| begun.started) else {
        return Ok(());
    };
    let started_at = run.started_at;
    // The agent answers no calls while it restarts: only give up when it stays away.
    let mut misses = 0;
    while run.running {
        let before = (p.step.clone(), p.done.len());
        follow(p, &run);
        if (p.step.clone(), p.done.len()) != before {
            publish(app, p);
            quit_if_asked(app);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        match agent.app(&p.id).await {
            Ok(v) => {
                misses = 0;
                match v.update.filter(|u| u.started_at == started_at) {
                    Some(u) => run = u,
                    None => return Ok(()),
                }
            }
            Err(e) => {
                misses += 1;
                if misses > 20 {
                    return Err((None, e));
                }
            }
        }
    }
    follow(p, &run);
    match run.error {
        Some(e) => Err((run.failed, e)),
        None => Ok(()),
    }
}

/// An update the agent did on its own.
pub fn ended(id: &str, run: &Run) -> Progress {
    let mut p = Progress {
        id: id.to_string(),
        started_at: run.started_at,
        finished_at: run.finished_at,
        automatic: true,
        commits: run.commits,
        error: run.error.clone(),
        failed: run.failed.clone(),
        ..Default::default()
    };
    follow(&mut p, run);
    p
}

/// Where the update in the agent is.
fn follow(p: &mut Progress, run: &Run) {
    p.step = run.step.clone().or(p.step.take());
    p.done = run.done.iter().map(|s| s.kind().to_string()).collect();
    p.notes.clone_from(&run.notes);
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
