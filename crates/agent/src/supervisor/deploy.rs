//! Bringing an app to the checked-out code. The client pulls and then asks for this; the steps
//! run here, one after the other, whether or not the client is still there. See
//! `keeprun_core::update` for which steps, and why they count from the last finished update.

use super::*;
use keeprun_core::update::{Request, Run, Started, Step};

/// An app that ends within this time after an update does not run on the new code.
const UP_FOR: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// How long the before-start task may take before the update stops waiting for it.
const START_LIMIT: Duration = Duration::from_secs(3600);

/// Where an app is with its updates. Saved next to its logs, so it survives agent restarts.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Deploy {
    /// The commit of the last finished update, or the one seen first. None while nothing was
    /// installed or built, such as in a fresh clone.
    #[serde(default)]
    pub deployed: Option<String>,
    #[serde(default)]
    pub last: Option<Run>,
    /// The checked-out commit, from the last check.
    #[serde(skip)]
    pub head: Option<String>,
    /// An update took new settings from keeprun.json and did not finish: its steps are owed
    /// also when the commit is the deployed one.
    #[serde(default)]
    pub settings: bool,
    /// Those settings change how packages are installed.
    #[serde(default)]
    pub install: bool,
    /// The update stopped the app for its build and starts it again.
    #[serde(skip)]
    pub holds: bool,
}

impl Deploy {
    pub fn running(&self) -> bool {
        self.last.as_ref().is_some_and(|r| r.running)
    }

    pub fn owed(&self) -> bool {
        self.settings || (self.head.is_some() && self.head != self.deployed)
    }

    pub fn load(path: &std::path::Path) -> Self {
        let mut d: Deploy = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        if let Some(r) = d.last.as_mut().filter(|r| r.running) {
            r.running = false;
            r.finished_at = Some(now_ms());
            r.failed = r.step.take();
            r.error = Some("The agent stopped before the update ended. Update again.".into());
        }
        d
    }
}

impl Supervisor {
    pub(super) fn deploy_path(&self, id: &str) -> PathBuf {
        self.settings.logs_dir().join(id).join("update.json")
    }

    fn save_deploy(&self, id: &str, d: &Deploy) {
        let path = self.deploy_path(id);
        if let (Ok(json), Some(dir)) = (serde_json::to_string(d), path.parent()) {
            let _ = std::fs::create_dir_all(dir);
            if let Err(e) = std::fs::write(&path, json) {
                tracing::warn!(app = %id, "cannot save the update state: {e}");
            }
        }
    }

    /// Read the checked-out commit. The first one seen counts as deployed, unless nothing was
    /// installed or built yet: Keeprun cannot know what runs in a folder it did not set up.
    /// Not once an update was tried: a failed one leaves half of an install behind, which
    /// looks like a whole one.
    pub(super) fn check_deployed(&self, m: &Managed) {
        let spec = m.spec.read().unwrap().clone();
        let head = build::head(&spec.cwd);
        let first = |d: &Deploy| d.deployed.is_none() && d.last.is_none();
        let busy = m
            .task
            .lock()
            .unwrap()
            .run
            .as_ref()
            .is_some_and(|r| r.running);
        let accept =
            head.is_some() && !busy && first(&m.deploy.lock().unwrap()) && !update::fresh(&spec);
        // The last build through Keeprun says more than the folder does.
        let built = accept
            .then(|| std::fs::read_to_string(self.built_path(&spec.id)).ok())
            .flatten()
            .and_then(|t| serde_json::from_str::<Built>(&t).ok())
            .map(|b| b.commit);
        let mut d = m.deploy.lock().unwrap();
        d.head = head;
        if accept && first(&d) {
            d.deployed = built.or(d.head.clone());
            self.save_deploy(&spec.id, &d);
        }
    }

    /// The checked-out code counts as deployed: the user says so.
    pub(super) fn accept_deployed(&self, m: &Managed) {
        let id = m.spec.read().unwrap().id.clone();
        self.check_deployed(m);
        let mut d = m.deploy.lock().unwrap();
        d.deployed = d.head.clone();
        self.save_deploy(&id, &d);
    }

    /// The client pulled: run what the new code needs. Returns at once.
    pub fn start_update(self: &Arc<Self>, id: &str, mut req: Request) -> Result<Started, SupError> {
        let m = self.get(id)?;
        self.refuse_when_closing()?;
        if let Some(msg) = m.locked_error() {
            return Err(SupError::Conflict(msg));
        }
        if m.deploy.lock().unwrap().running() {
            return Err(SupError::Conflict(format!(
                "{id} is being updated already."
            )));
        }
        self.refuse_when_busy(&m)?;
        // First: the steps below are the ones the new keeprun.json names.
        if let Some(u) = req.settings.take() {
            self.update(id, u)?;
            let mut d = m.deploy.lock().unwrap();
            d.settings = true;
            d.install |= req.dependencies;
            self.save_deploy(id, &d);
        }
        let spec = m.spec.read().unwrap().clone();
        // The project's own command decides these: refused, not ignored.
        if let Some(t) = &spec.update_task {
            if !req.migrate {
                return Err(SupError::BadRequest(format!("{id} updates with its own {t} task, which decides about migrations. Update without --no-migrate.")));
            }
            if !req.restart && spec.update_self_restart {
                return Err(SupError::BadRequest(format!("{id} updates with its own {t} task, which restarts the app itself. Update without --no-restart.")));
            }
        }
        self.check_build(&m);
        self.refuse_when_busy(&m)?;
        // An app that failed is one an update may fix: it runs again afterwards. One the user
        // stopped stays stopped, and so does a program that did its work and ended.
        let (state, exit_code) = {
            let rt = m.rt.lock().unwrap();
            (rt.state.unwrap_or(AppState::Stopped), rt.exit_code)
        };
        let down = state == AppState::Failed || (state == AppState::Exited && exit_code != Some(0));
        let runs = state.is_active() || (down && self.db.desired_running(id)?);
        let stale = m.build.lock().unwrap().as_ref().is_some_and(|b| b.stale);
        let steps = {
            let mut d = m.deploy.lock().unwrap();
            if d.running() {
                return Err(SupError::Conflict(format!(
                    "{id} is being updated already."
                )));
            }
            if req.commits == 0 && !d.owed() && !stale {
                drop(d);
                return Ok(Started {
                    started: false,
                    app: self.view(id)?,
                });
            }
            let commit = d.head.clone().unwrap_or_default();
            let tries = d
                .last
                .as_ref()
                .filter(|r| r.error.is_some() && r.commit == commit)
                .map_or(0, |r| r.tries);
            req.dependencies |= d.install;
            let plan = update::plan(&spec, runs, d.deployed.is_none(), &req);
            d.last = Some(Run {
                running: true,
                started_at: now_ms(),
                commit,
                commits: req.commits,
                notes: plan.notes,
                tries,
                automatic: req.automatic,
                ..Default::default()
            });
            self.save_deploy(id, &d);
            plan.steps
        };
        let (sup, id2, by) = (self.clone(), id.to_string(), crate::api::caller());
        tokio::spawn(async move { sup.run_update(m, id2, steps, req.restart, by).await });
        Ok(Started {
            started: true,
            app: self.view(id)?,
        })
    }

    /// One thing at a time in an app's folder.
    fn refuse_when_busy(&self, m: &Managed) -> Result<(), SupError> {
        let slot = m.task.lock().unwrap();
        match slot.run.as_ref().filter(|r| r.running) {
            Some(r) => Err(SupError::Conflict(format!(
                "A task is running for this app: {}. Wait for it to end, then update.",
                r.name.as_deref().unwrap_or(&r.command)
            ))),
            None => Ok(()),
        }
    }

    async fn run_update(
        self: Arc<Self>,
        m: Arc<Managed>,
        id: String,
        steps: Vec<Step>,
        restart: bool,
        by: Option<String>,
    ) {
        let mut failed: Option<(String, String)> = None;
        for step in &steps {
            {
                let mut d = m.deploy.lock().unwrap();
                if let Some(r) = d.last.as_mut() {
                    r.step = Some(step.kind().into());
                }
                self.save_deploy(&id, &d);
            }
            match self.update_step(&m, &id, step).await {
                Ok(true) => {
                    if let Some(r) = m.deploy.lock().unwrap().last.as_mut() {
                        r.done.push(step.clone());
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    failed = Some((step.kind().into(), e));
                    break;
                }
            }
        }
        // Stopped for a build that failed: it runs again on what it has.
        if m.deploy.lock().unwrap().holds {
            if let (Err(e), Some((_, why))) =
                (self.update_step(&m, &id, &Step::Start).await, &mut failed)
            {
                why.push_str(&format!(" Starting the app again failed too: {e}"));
            }
        }
        // Every step that changes the folder or the database is done, also when the app then
        // did not stay up: running them again would not change that.
        let deployed = failed
            .as_ref()
            .is_none_or(|(step, _)| step == "start" || step == "restart");
        let (kind, message) = {
            let mut d = m.deploy.lock().unwrap();
            if deployed {
                (d.settings, d.install) = (false, false);
                // The commit the update began with: a pull meanwhile is still owed.
                d.deployed = d
                    .last
                    .as_ref()
                    .map(|r| r.commit.clone())
                    .filter(|c| !c.is_empty());
            }
            let r = d.last.get_or_insert_default();
            r.running = false;
            r.step = None;
            r.finished_at = Some(now_ms());
            let told = match &failed {
                None => {
                    r.tries = 0;
                    (EventKind::Updated, update::summary(r.commits, &r.done))
                }
                Some((step, e)) => {
                    r.tries += 1;
                    r.failed = Some(step.clone());
                    r.error = Some(e.clone());
                    (EventKind::UpdateFailed, format!("Update failed: {e}"))
                }
            };
            self.save_deploy(&id, &d);
            told
        };
        if deployed && !restart && !steps.contains(&Step::Start) && m.state().is_active() {
            m.rt.lock().unwrap().restart_needed = true;
        }
        self.event_by(&id, kind, message, by);
    }

    /// Run one step. False when there was nothing to do: the user stopped the app meanwhile.
    async fn update_step(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        id: &str,
        step: &Step,
    ) -> Result<bool, String> {
        let wanted = || self.db.desired_running(id).unwrap_or(false);
        match step {
            Step::Stop => {
                if !m.state().is_active() {
                    // It failed or ended by itself, and the build may still fix it.
                    m.deploy.lock().unwrap().holds = wanted();
                    return Ok(false);
                }
                m.deploy.lock().unwrap().holds = true;
                self.stop_inner(id).await.map_err(|e| e.to_string())?;
                Ok(true)
            }
            Step::Start | Step::Restart => {
                m.deploy.lock().unwrap().holds = false;
                if !wanted() {
                    return Ok(false);
                }
                if m.state().is_active() {
                    self.restart(id).await.map_err(|e| e.to_string())?;
                } else {
                    let (sup, id) = (self.clone(), id.to_string());
                    crate::api::off_thread(move || sup.start(&id))
                        .await
                        .map_err(|e| e.to_string())?;
                }
                self.stays_up(m).await?;
                Ok(true)
            }
            _ => {
                let task = step.task().unwrap_or_default().to_string();
                let req = RunTask {
                    name: Some(task.clone()),
                    ..Default::default()
                };
                let (sup, m2, id2) = (self.clone(), m.clone(), id.to_string());
                let seq = crate::api::off_thread(move || sup.start_task(&m2, &id2, req))
                    .await
                    .map_err(|e| e.to_string())?;
                match Self::task_end(m, seq).await {
                    Some(0) => {}
                    Some(c) => return Err(format!("The {task} task failed with exit code {c}.")),
                    None => return Err(format!("The {task} task was stopped.")),
                }
                // The command put the new code live itself.
                if matches!(step, Step::Update(_))
                    && m.spec.read().unwrap().update_self_restart
                    && wanted()
                {
                    self.stays_up(m).await?;
                }
                Ok(true)
            }
        }
    }

    /// Wait until the app has run for a moment: an app that crashes on the new code was not
    /// updated, whatever its build said.
    async fn stays_up(&self, m: &Managed) -> Result<(), String> {
        let begun = Instant::now();
        let mut up: Option<(u64, Instant)> = None;
        loop {
            let (state, generation, exit_code, failure) = {
                let rt = m.rt.lock().unwrap();
                (
                    rt.state.unwrap_or(AppState::Stopped),
                    rt.generation,
                    rt.exit_code,
                    rt.failure.clone(),
                )
            };
            match state {
                AppState::Running => match up {
                    Some((g, at)) if g == generation => {
                        if at.elapsed() >= UP_FOR {
                            return Ok(());
                        }
                    }
                    // A run after the first: the one before it ended.
                    Some(_) => return Err(DOWN.into()),
                    None => up = Some((generation, Instant::now())),
                },
                AppState::Starting if begun.elapsed() < START_LIMIT => {}
                // Stopped by the user, or a program that did its work and ended.
                AppState::Stopped | AppState::Stopping => return Ok(()),
                AppState::Exited if exit_code == Some(0) => return Ok(()),
                _ => {
                    return Err(match (failure, exit_code) {
                        (Some(f), _) => f,
                        (None, Some(c)) => format!("{DOWN} Exit code {c}."),
                        (None, None) => DOWN.into(),
                    })
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

const DOWN: &str = "The update is in place, but the app does not stay up on it. Its logs say why.";

#[cfg(test)]
mod tests {
    use super::super::tests::{sup, wait_for};
    use super::*;

    const UP: &str = "ping -n 60 127.0.0.1 >nul";

    /// An app in a repository, with the commit `c` checked out and an update of `tasks`.
    fn repo_app(
        s: &Supervisor,
        name: &str,
        command: &str,
        tasks: &[(&str, &str)],
    ) -> (String, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("keeprun-deploy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        commit(&dir, 'a');
        let id = super::super::tests::app(s, name, command, RestartPolicy::Never, 5);
        s.update(
            &id,
            UpdateApp {
                cwd: Some(dir.clone()),
                tasks: Some(
                    tasks
                        .iter()
                        .map(|(n, c)| TaskSpec {
                            name: n.to_string(),
                            command: c.to_string(),
                            about: None,
                        })
                        .collect(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
        (id, dir)
    }

    fn commit(dir: &std::path::Path, c: char) {
        std::fs::write(dir.join(".git/HEAD"), c.to_string().repeat(40)).unwrap();
    }

    async fn update(s: &Arc<Supervisor>, id: &str, req: Request) -> Run {
        assert!(s.start_update(id, req).unwrap().started);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let r = s.view(id).unwrap().update.unwrap();
            if !r.running {
                return r;
            }
            assert!(Instant::now() < deadline, "still at {:?}", r.step);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn kinds(r: &Run) -> String {
        let k: Vec<_> = r.done.iter().map(Step::kind).collect();
        k.join(" ")
    }

    #[tokio::test]
    async fn a_failed_step_is_owed_until_an_update_finishes() {
        let s = sup("deploy");
        let tasks = [
            ("install", "if not exist ok exit 4"),
            ("build", "echo built"),
        ];
        let (id, dir) = repo_app(&s, "deploy", UP, &tasks);
        // The folder was set up before Keeprun: nothing to do.
        let r = s.start_update(&id, Request::default()).unwrap();
        assert!(!r.started && !r.app.update_owed);
        s.start(&id).unwrap();
        commit(&dir, 'b');
        let req = Request {
            commits: 2,
            dependencies: true,
            ..Default::default()
        };
        let r = update(&s, &id, req.clone()).await;
        assert_eq!(
            r.error.as_deref(),
            Some("The install task failed with exit code 4.")
        );
        assert_eq!((r.failed.as_deref(), r.tries), (Some("install"), 1));
        // It runs on, and the steps are owed, also after an agent restart.
        let v = s.view(&id).unwrap();
        assert!(v.update_owed && v.state == AppState::Running);
        let again = Deploy::load(&s.deploy_path(&id));
        assert_eq!(again.deployed, Some("a".repeat(40)));
        // The next pull brings nothing, and the steps run.
        std::fs::write(dir.join("ok"), "").unwrap();
        let r = update(&s, &id, Request { commits: 0, ..req }).await;
        assert_eq!(r.error, None);
        assert_eq!(kinds(&r), "install build restart");
        let v = s.view(&id).unwrap();
        assert!(!v.update_owed && v.deployed == Some("b".repeat(40)));
        s.stop(&id).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pulled keeprun.json names other commands: they run in this very update, and are owed
    /// until one finishes, also with no new commit.
    #[tokio::test]
    async fn an_update_runs_the_commands_of_the_new_project_file() {
        let s = sup("deploy-settings");
        let (id, dir) = repo_app(&s, "settings", UP, &[("build", "echo old")]);
        let task = |n: &str, c: &str| TaskSpec {
            name: n.into(),
            command: c.into(),
            about: None,
        };
        let took = keeprun_core::model::Applied {
            commands: [("install".to_string(), "x".to_string())].into(),
            ..Default::default()
        };
        let req = Request {
            dependencies: true,
            settings: Some(UpdateApp {
                tasks: Some(vec![
                    task("install", "if not exist ok exit 4"),
                    task("build", "echo new> built.txt"),
                    task("migrate", "echo m"),
                ]),
                project: Some(took.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let r = update(&s, &id, req).await;
        assert_eq!(r.failed.as_deref(), Some("install"));
        let v = s.view(&id).unwrap();
        assert!(v.update_owed);
        assert_eq!(v.spec.project, Some(took));
        assert_eq!(v.steps.len(), 3);
        std::fs::write(dir.join("ok"), "").unwrap();
        let r = update(&s, &id, Request::default()).await;
        assert_eq!(
            (r.error.as_deref(), kinds(&r).as_str()),
            (None, "install build")
        );
        assert!(dir.join("built.txt").is_file());
        assert!(!s.view(&id).unwrap().update_owed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first install fails halfway and leaves a folder that looks installed.
    #[tokio::test]
    async fn a_failed_first_update_is_not_taken_for_a_set_up_app() {
        let s = sup("deploy-first");
        let install = r"(if not exist .venv\Scripts mkdir .venv\Scripts) & if not exist ok exit 1";
        let (id, dir) = repo_app(&s, "first", UP, &[("install", install)]);
        let m = s.get(&id).unwrap();
        assert!(s.view(&id).unwrap().update_owed);
        let r = update(&s, &id, Request::default()).await;
        assert_eq!(r.failed.as_deref(), Some("install"));
        s.check_build(&m);
        assert!(s.view(&id).unwrap().update_owed);
        std::fs::write(dir.join("ok"), "").unwrap();
        let r = update(&s, &id, Request::default()).await;
        assert_eq!((r.error.as_deref(), kinds(&r).as_str()), (None, "install"));
        assert!(!s.view(&id).unwrap().update_owed);
        // From a version that kept only the built commit: what came after it is owed.
        let old = "0".repeat(40);
        Supervisor::record_built(
            &s.built_path(&id),
            &Built {
                commit: old.clone(),
                at: 1,
            },
        );
        *m.deploy.lock().unwrap() = Deploy::default();
        s.check_build(&m);
        assert_eq!(s.view(&id).unwrap().deployed, Some(old));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_app_stopped_for_a_failed_build_runs_again() {
        let s = sup("deploy-stop");
        let (id, dir) = repo_app(
            &s,
            "stop",
            UP,
            &[("build", "ping -n 3 127.0.0.1 >nul & exit 1")],
        );
        let stop = UpdateApp {
            stop_to_build: Some(true),
            ..Default::default()
        };
        s.update(&id, stop).unwrap();
        s.start(&id).unwrap();
        commit(&dir, 'b');
        s.start_update(&id, Request::default()).unwrap();
        wait_for(&s, &id, AppState::Stopped, 5).await;
        // Stopped by the update, not by the user: a start waits for its end, and so does a
        // second update, a task and a removal.
        assert!(s.db.desired_running(&id).unwrap());
        assert!(matches!(s.start(&id), Err(SupError::Conflict(_))));
        assert!(s.start_update(&id, Request::default()).is_err());
        assert!(matches!(s.remove(&id), Err(SupError::Conflict(_))));
        assert_eq!(
            wait_for(&s, &id, AppState::Running, 10).await,
            AppState::Running
        );
        tokio::time::sleep(UP_FOR * 2).await;
        let r = s.view(&id).unwrap().update.unwrap();
        assert_eq!((r.running, r.failed.as_deref()), (false, Some("build")));
        s.stop(&id).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_app_that_crashes_on_the_new_code_is_not_called_updated() {
        let s = sup("deploy-crash");
        let (id, dir) = repo_app(
            &s,
            "crash",
            "if exist bad (exit 7) else ping -n 60 127.0.0.1 >nul",
            &[],
        );
        s.start(&id).unwrap();
        commit(&dir, 'b');
        std::fs::write(dir.join("bad"), "").unwrap();
        let r = update(&s, &id, Request::default()).await;
        assert_eq!(r.failed.as_deref(), Some("restart"));
        assert!(r.error.unwrap().contains("does not stay up"));
        // The next commit fixes it: the update starts the app again.
        std::fs::remove_file(dir.join("bad")).unwrap();
        commit(&dir, 'c');
        let r = update(&s, &id, Request::default()).await;
        assert_eq!((r.error, r.done), (None, vec![Step::Restart]));
        // Stopped by the user: an update leaves it stopped.
        s.stop(&id).await.unwrap();
        commit(&dir, 'd');
        let r = update(&s, &id, Request::default()).await;
        assert!(r.done.is_empty());
        assert_eq!(s.view(&id).unwrap().state, AppState::Stopped);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
