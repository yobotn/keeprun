//! Automatic updates: an app that opted in is brought to the new commits of its remote branch
//! as soon as a check finds them, or at its time of day.
//!
//! The agent does it alone for every repository its Git can read: see `pull`. For one it
//! cannot, the app says so in a notice, and the desktop app does the work while it runs, as
//! the signed-in user. `service_updates` of the app's view says which of the two it is, so
//! they never both do it.

use super::*;
use crate::pull::{self, Answer, Ask, Failure};
use keeprun_core::git::{GitStatus, Sync};
use keeprun_core::model::GIT_TOKEN;
use keeprun_core::update::{due_day, Request, MAX_TRIES};

/// How often the schedule is looked at, and how often each app's remote is.
const TICK: Duration = Duration::from_secs(20);
const CHECK: Duration = Duration::from_secs(15 * 60);

/// What an app's checks depend on: when one of these changes, the next one is due.
#[derive(Clone, PartialEq)]
struct Key {
    when: String,
    cwd: PathBuf,
    run_as: Option<String>,
    token: Option<String>,
}

/// Where an app is with its automatic updates. Nothing for an app that did not opt in.
#[derive(Default)]
pub(super) struct Auto {
    key: Option<Key>,
    checked: Option<Instant>,
    status: Option<GitStatus>,
    /// Updated, or tried, since the last check: a failure waits for the next one.
    tried: bool,
    /// The day of the last timed update.
    ran_on: Option<i32>,
    /// The problem last written to the events.
    told: Option<String>,
    /// Whether the agent can read the remote itself. None before the first check.
    pub own: Option<bool>,
    /// The agent changes the working tree now.
    pub pulling: bool,
    pub notice: Option<Notice>,
}

fn notice(text: String) -> Notice {
    Notice {
        kind: NoticeKind::AutoUpdate,
        text,
        fix: None,
    }
}

/// Said when the agent's Git cannot read the remote.
fn cannot_read(f: &Failure) -> Notice {
    let error = f.error.trim();
    notice(if f.sign_in {
        format!(
            "Updates on its own only while the desktop app is open: the Keeprun service may not \
             read the Git repository. To update without the desktop app, save a read-only \
             access token for the repository as the secret variable {GIT_TOKEN} of this app. \
             The remote must be an https address. Git said: {error}"
        )
    } else {
        format!(
            "Updates on its own only while the desktop app is open: the Keeprun service cannot \
             check the Git repository. {error}"
        )
    })
}

/// Why a branch cannot be fast-forwarded, when it cannot.
fn stuck(s: &GitStatus) -> Option<Notice> {
    let why = match s.sync {
        Sync::Diverged => {
            "this branch and its remote both have new commits. Merge or rebase in your editor or \
             terminal."
        }
        Sync::Detached => "no branch is checked out.",
        Sync::Gone => "its remote branch was deleted.",
        Sync::NoUpstream => "its branch does not track a remote branch.",
        Sync::NoRemote => "its repository has no remote.",
        _ => return None,
    };
    Some(notice(format!("The app cannot update on its own: {why}")))
}

impl Supervisor {
    /// Look after the apps that update on their own, for as long as the agent runs.
    pub fn watch_updates(self: &Arc<Self>) {
        let sup = self.clone();
        tokio::spawn(async move {
            loop {
                // First, so the apps are up before anything changes them.
                tokio::time::sleep(TICK).await;
                let apps: Vec<Arc<Managed>> = sup.apps.read().unwrap().values().cloned().collect();
                // One after the other, each to its end: two apps can share a repository, and
                // builds of all the apps at 03:00 at once would slow down the ones that run.
                for m in apps {
                    sup.auto_update(&m).await;
                }
            }
        });
    }

    async fn auto_update(self: &Arc<Self>, m: &Arc<Managed>) {
        let spec = m.spec.read().unwrap().clone();
        let Some(when) = spec.auto_update.clone().filter(|_| !spec.disabled) else {
            *m.auto.lock().unwrap() = Auto::default();
            return;
        };
        // One lock at a time: the app's view takes them in another order.
        let updating = m.deploy.lock().unwrap().running();
        let working = {
            let task = m.task.lock().unwrap();
            task.run.as_ref().is_some_and(|r| r.running)
        };
        if updating || working || self.refuse_when_closing().is_err() {
            return;
        }
        let token = spec
            .env
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(GIT_TOKEN) && !v.trim().is_empty())
            .map(|(_, v)| v.trim().to_string());
        let key = Key {
            when: when.clone(),
            cwd: spec.cwd.clone(),
            run_as: spec.run_as.clone(),
            token: token.clone(),
        };
        let due = {
            let mut a = m.auto.lock().unwrap();
            if a.key.as_ref() != Some(&key) {
                *a = Auto {
                    key: Some(key),
                    ..Default::default()
                };
            }
            a.checked.is_none_or(|t| t.elapsed() >= CHECK)
        };
        let git = |ask| pull::ask(&spec.cwd, spec.run_as.as_deref(), token.as_deref(), ask);
        if due {
            // Before a pull moves the commit: what is deployed now.
            self.check_deployed(m);
            let found = git(Ask::Check).await;
            let owed = m.deploy.lock().unwrap().owed();
            let mut a = m.auto.lock().unwrap();
            a.checked = Some(Instant::now());
            a.tried = false;
            match found {
                Ok(Answer::Status(s)) => {
                    a.own = Some(true);
                    if s.sync == Sync::InSync && !owed {
                        a.told = None;
                    }
                    // What stopped the last try still stands, also when the next one is a day
                    // away.
                    a.notice = stuck(&s).or_else(|| a.told.clone().map(notice));
                    a.status = Some(s);
                }
                Ok(_) => return,
                Err(f) => {
                    a.own = Some(false);
                    a.notice = Some(cannot_read(&f));
                    a.status = None;
                }
            }
        }
        let (since, owed, failed) = {
            let d = m.deploy.lock().unwrap();
            let last = d.last.as_ref().filter(|r| r.error.is_some());
            let gave_up = last.is_some_and(|r| r.tries >= MAX_TRIES);
            (d.deployed.clone(), d.owed() && !gave_up, last.is_some())
        };
        let day = {
            let mut a = m.auto.lock().unwrap();
            let Some(sync) = a.status.as_ref().filter(|_| !a.tried).map(|s| s.sync) else {
                return;
            };
            // Commits of this computer's own do not count as owed.
            if sync != Sync::Behind && !(owed && sync == Sync::InSync) {
                return;
            }
            let day = match due_day(&when) {
                Some(day) => day,
                None => return,
            };
            if day.is_some() && a.ran_on == day && !failed {
                return;
            }
            a.tried = true;
            a.pulling = true;
            day
        };
        tracing::info!(app = %spec.id, "automatic update");
        let pulled = git(Ask::Pull(since)).await;
        // The pulled commit is owed from here on, also when the update below is refused.
        self.check_deployed(m);
        m.auto.lock().unwrap().pulling = false;
        let begun = match pulled {
            Ok(Answer::Pulled(p)) => {
                m.auto.lock().unwrap().status = Some(p.status.clone());
                let (sup, spec) = (self.clone(), spec.clone());
                crate::api::off_thread(move || {
                    let req = Request::after_pull(&spec, &p).map_err(SupError::BadRequest)?;
                    let req = Request {
                        automatic: true,
                        ..req
                    };
                    sup.start_update(&spec.id, req)
                })
                .await
                .map_err(|e| e.to_string())
            }
            Ok(_) => return,
            Err(f) => Err(f.error),
        };
        match begun {
            Ok(_) => {
                {
                    let mut a = m.auto.lock().unwrap();
                    a.ran_on = day;
                    a.told = None;
                    a.notice = None;
                }
                while m.deploy.lock().unwrap().running() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
            Err(e) => {
                let mut a = m.auto.lock().unwrap();
                let text = format!("The automatic update did not run. {}", e.trim());
                a.notice = Some(notice(text.clone()));
                // Every check finds it again: once in the events is enough.
                if a.told.as_ref() != Some(&text) {
                    a.told = Some(text.clone());
                    drop(a);
                    self.event(&spec.id, EventKind::UpdateFailed, text);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{app, sup, wait_for};
    use super::*;
    use std::path::Path;

    const UP: &str = "ping -n 60 127.0.0.1 >nul";

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(ok.status.success(), "git {args:?}: {ok:?}");
    }

    fn commit(dir: &Path, file: &str, text: &str) {
        std::fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", file]);
    }

    /// A remote, and an app that runs from a clone of it and updates on its own.
    fn cloned(s: &Arc<Supervisor>, name: &str) -> (String, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("keeprun-auto-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (origin, clone) = (root.join("origin"), root.join("clone"));
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        commit(&origin, "one.txt", "1");
        git(&root, &["clone", "-q", origin.to_str().unwrap(), "clone"]);
        let id = app(s, name, UP, RestartPolicy::Never, 5);
        s.update(
            &id,
            UpdateApp {
                cwd: Some(clone.clone()),
                auto_update: Some("now".into()),
                tasks: Some(vec![TaskSpec {
                    name: "build".into(),
                    command: "echo built-it".into(),
                    about: None,
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        s.check_build(&s.get(&id).unwrap());
        (id, origin, clone)
    }

    /// The next check, without the wait for it.
    async fn check(s: &Arc<Supervisor>, id: &str) {
        let m = s.get(id).unwrap();
        m.auto.lock().unwrap().checked = None;
        s.auto_update(&m).await;
    }

    async fn ended(s: &Arc<Supervisor>, id: &str) -> keeprun_core::update::Run {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(r) = s.view(id).unwrap().update.filter(|r| !r.running) {
                return r;
            }
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn new_commits_are_pulled_built_and_run_with_nobody_there() {
        let s = sup("auto-now");
        let (id, origin, clone) = cloned(&s, "auto-now");
        s.start(&id).unwrap();
        wait_for(&s, &id, AppState::Running, 10).await;

        check(&s, &id).await;
        let v = s.view(&id).unwrap();
        assert_eq!(v.service_updates, Some(true));
        assert!(v.update.is_none());

        commit(&origin, "two.txt", "2");
        check(&s, &id).await;
        let r = ended(&s, &id).await;
        assert!(r.automatic && r.error.is_none(), "{r:?}");
        let done: Vec<_> = r.done.iter().map(|d| d.kind()).collect();
        assert_eq!((r.commits, done), (1, vec!["build", "restart"]));
        assert!(clone.join("two.txt").exists());

        // Nothing new: nothing runs.
        check(&s, &id).await;
        assert_eq!(s.view(&id).unwrap().update.unwrap(), r);
        s.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn what_stops_an_update_is_told_once_and_changes_nothing() {
        let s = sup("auto-stuck");
        let (id, origin, clone) = cloned(&s, "auto-stuck");
        std::fs::write(clone.join("one.txt"), "mine").unwrap();
        commit(&origin, "one.txt", "theirs");
        for _ in 0..2 {
            check(&s, &id).await;
        }
        let m = s.get(&id).unwrap();
        s.check_notices(&m, &[]);
        let v = s.view(&id).unwrap();
        assert!(v.update.is_none() && !v.pulling);
        let n = v
            .notices
            .iter()
            .find(|n| n.kind == NoticeKind::AutoUpdate)
            .unwrap();
        assert!(n.text.contains("one.txt"), "{}", n.text);
        assert_eq!(
            std::fs::read_to_string(clone.join("one.txt")).unwrap(),
            "mine"
        );
        let told = s.events(Some(&id), 50).unwrap();
        let told = told
            .iter()
            .filter(|e| e.kind == EventKind::UpdateFailed)
            .count();
        assert_eq!(told, 1);

        // Put right: the update runs and the notice goes.
        git(&clone, &["checkout", "-q", "--", "one.txt"]);
        check(&s, &id).await;
        assert!(ended(&s, &id).await.error.is_none());
        s.check_notices(&m, &[]);
        let left = s.view(&id).unwrap().notices;
        assert!(left.iter().all(|n| n.kind != NoticeKind::AutoUpdate));
    }

    fn told(s: &Supervisor, id: &str) -> usize {
        let events = s.events(Some(id), 50).unwrap();
        let failed = |e: &&Event| e.kind == EventKind::UpdateFailed;
        events.iter().filter(failed).count()
    }

    fn noticed(s: &Supervisor, id: &str) -> Option<String> {
        s.check_notices(&s.get(id).unwrap(), &[]);
        let notices = s.view(id).unwrap().notices;
        let mut ours = notices.into_iter();
        ours.find(|n| n.kind == NoticeKind::AutoUpdate)
            .map(|n| n.text)
    }

    #[tokio::test]
    async fn a_mistake_in_the_pulled_file_is_told_once_and_stays_shown() {
        let s = sup("auto-file");
        let (id, origin, _) = cloned(&s, "auto-file");
        let took = keeprun_core::model::Applied {
            commands: [("run".to_string(), UP.to_string())].into(),
            ..Default::default()
        };
        s.update(
            &id,
            UpdateApp {
                project: Some(took),
                ..Default::default()
            },
        )
        .unwrap();
        commit(&origin, "keeprun.json", r#"{ "no-such-field": 1 }"#);
        for _ in 0..3 {
            check(&s, &id).await;
            let text = noticed(&s, &id).expect("no notice");
            assert!(text.contains("keeprun.json"), "{text}");
        }
        assert_eq!(told(&s, &id), 1);
        assert!(s.view(&id).unwrap().update.is_none());

        commit(&origin, "keeprun.json", r#"{ "run": "start.cmd" }"#);
        check(&s, &id).await;
        assert!(ended(&s, &id).await.error.is_none());
        assert_eq!(noticed(&s, &id), None);
    }

    #[tokio::test]
    async fn what_stopped_a_timed_update_still_shows_later() {
        let s = sup("auto-later");
        let (id, origin, clone) = cloned(&s, "auto-later");
        std::fs::write(clone.join("one.txt"), "mine").unwrap();
        commit(&origin, "one.txt", "theirs");
        check(&s, &id).await;
        let text = noticed(&s, &id).unwrap();
        // The next check is not at the app's time: as if the hour had passed.
        let m = s.get(&id).unwrap();
        let mut hours = (0..24).map(|h| format!("{h:02}:00"));
        let later = hours.find(|h| due_day(h).is_none()).unwrap();
        m.spec.write().unwrap().auto_update = Some(later.clone());
        m.auto.lock().unwrap().key.as_mut().unwrap().when = later;
        check(&s, &id).await;
        assert_eq!(noticed(&s, &id), Some(text));
        assert_eq!(told(&s, &id), 1);
    }

    /// The schedule goes on to the next app when this one's update has ended.
    #[tokio::test]
    async fn apps_update_one_after_the_other() {
        let s = sup("auto-turns");
        let mut ids = vec![];
        for name in ["auto-turn-a", "auto-turn-b"] {
            let (id, origin, _) = cloned(&s, name);
            let tasks = vec![TaskSpec {
                name: "build".into(),
                command: "ping -n 2 127.0.0.1 >nul".into(),
                about: None,
            }];
            s.update(
                &id,
                UpdateApp {
                    tasks: Some(tasks),
                    ..Default::default()
                },
            )
            .unwrap();
            commit(&origin, "two.txt", "2");
            ids.push(id);
        }
        for id in &ids {
            check(&s, id).await;
        }
        let run = |id: &String| s.view(id).unwrap().update.unwrap();
        let (a, b) = (run(&ids[0]), run(&ids[1]));
        assert!(a.error.is_none() && b.error.is_none());
        assert!(b.started_at >= a.finished_at.unwrap());
    }

    #[tokio::test]
    async fn a_repository_the_agent_cannot_read_is_left_to_the_desktop_app() {
        let s = sup("auto-unread");
        let (id, origin, _) = cloned(&s, "auto-unread");
        std::fs::rename(&origin, origin.with_file_name("gone")).unwrap();
        check(&s, &id).await;
        let v = s.view(&id).unwrap();
        assert_eq!(v.service_updates, Some(false));
        assert!(v.update.is_none());
        // Off again: nothing is left of it.
        s.update(
            &id,
            UpdateApp {
                auto_update: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
        check(&s, &id).await;
        assert_eq!(s.view(&id).unwrap().service_updates, None);
    }

    #[test]
    fn the_notice_says_how_to_sign_in() {
        let f = Failure::from("fatal: Authentication failed for 'https://x/'".to_string());
        assert!(cannot_read(&f).text.contains(GIT_TOKEN));
        let f = Failure::from("fatal: unable to access: Could not resolve host".to_string());
        assert!(!cannot_read(&f).text.contains(GIT_TOKEN));
    }

    /// The token is for Git alone.
    #[tokio::test]
    async fn the_app_never_gets_the_token() {
        let s = sup("auto-token");
        let id = app(&s, "auto-token", UP, RestartPolicy::Never, 5);
        let env = BTreeMap::from([
            (GIT_TOKEN.to_string(), "s3cret".to_string()),
            ("OTHER".to_string(), "1".to_string()),
        ]);
        s.update(
            &id,
            UpdateApp {
                env: Some(env),
                ..Default::default()
            },
        )
        .unwrap();
        let m = s.get(&id).unwrap();
        let spec = m.spec.read().unwrap().clone();
        let env = m.effective_env(&spec).0;
        assert!(env.contains_key("OTHER") && !env.contains_key(GIT_TOKEN));
    }
}
