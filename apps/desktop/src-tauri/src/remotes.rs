//! Background Git checks, off unless the user turns them on in Preferences. Every few minutes,
//! also while the window is closed, fetch each app's repository and tell the user when a remote
//! branch has commits to pull. Only fetches: the working tree never changes here.
//!
//! Apps that opted into automatic updates are checked every 15 minutes whatever the
//! preference says, and updated when the check finds new commits: right away, or at the time
//! of day the app's settings name. That is the one case where Keeprun changes a working tree
//! on its own, and the app's own settings asked for it.
//!
//! This runs in the desktop shell, as the signed-in user, never in the agent: the service
//! account has none of the user's Git credentials.

use crate::app_update::{self, Progress, Updates};
use keeprun_core::git::{GitStatus, Sync};
use keeprun_core::model::{time_of_day, AppView};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_notification::NotificationExt;

/// The first check waits for startup to settle.
const FIRST: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_secs(30);
/// Apps with automatic updates are checked at least this often.
const AUTO_CHECK: Duration = Duration::from_secs(15 * 60);
/// A timed update runs within this many minutes after its time, once a day.
const UPDATE_WINDOW_MINUTES: u32 = 60;
/// Failed updates to one commit before the schedule waits for a newer one: each try may stop
/// the app for its build.
const MAX_TRIES: u32 = 3;

/// Notification text from the UI, in its language.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct RemoteText {
    /// "{name} has new commits"
    title: String,
    /// "{count} new commits on {upstream}. Open Keeprun to pull."
    body: String,
    /// "{name} updated"
    updated_title: String,
    /// "{name} could not be updated"
    failed_title: String,
    /// Words of the update summary: "commits" ("New commits: {count}."), "install"
    /// ("installed"), "build", "migrate", "restart" and "up_to_date".
    words: HashMap<String, String>,
}

impl Default for RemoteText {
    fn default() -> Self {
        Self {
            title: "{name} has new commits".into(),
            body: "New commits on {upstream}: {count}. Open Keeprun to pull.".into(),
            updated_title: "{name} updated".into(),
            failed_title: "{name} could not be updated".into(),
            words: HashMap::new(),
        }
    }
}

/// The last fetch of a folder, sent to the UI after each one.
#[derive(Serialize, Clone)]
pub struct Checked {
    pub cwd: String,
    /// Unix time in milliseconds of the last successful fetch.
    pub at: Option<u64>,
    /// Why the last fetch failed. None when it worked.
    pub error: Option<String>,
    pub status: Option<GitStatus>,
}

pub struct Remotes {
    /// Minutes between checks. 0: only when the user refreshes.
    minutes: AtomicU32,
    notify: AtomicBool,
    text: Mutex<RemoteText>,
    /// Folders being fetched now. Two fetches of one repository fight over its lock files.
    busy: Mutex<HashSet<String>>,
    /// Last fetch of each folder.
    checked: Mutex<HashMap<String, Checked>>,
    /// Commits behind the user was last told about, per folder. A notification goes out only
    /// when there are more.
    told: Mutex<HashMap<String, u32>>,
    /// Why an app that updates on its own cannot, as last told per folder: the same reason
    /// is not told again.
    told_stuck: Mutex<HashMap<String, String>>,
}

impl Default for Remotes {
    fn default() -> Self {
        Self {
            // Off until the UI sends the user's choice: a fetch writes in the project's .git.
            minutes: AtomicU32::new(0),
            notify: AtomicBool::new(true),
            text: Mutex::default(),
            busy: Mutex::default(),
            checked: Mutex::default(),
            told: Mutex::default(),
            told_stuck: Mutex::default(),
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Remotes {
    /// Fetch `cwd`, or wait for the fetch already running and read the state after it.
    /// Blocking: call from a worker thread.
    pub fn fetch(&self, cwd: &str) -> Result<GitStatus, String> {
        let mut waited = false;
        loop {
            {
                let mut busy = self.busy.lock().unwrap();
                if !busy.contains(cwd) {
                    if waited {
                        drop(busy);
                        return self.after_wait(cwd);
                    }
                    busy.insert(cwd.to_string());
                    break;
                }
            }
            waited = true;
            std::thread::sleep(Duration::from_millis(200));
        }
        let result = keeprun_core::git::fetch(Path::new(cwd));
        self.busy.lock().unwrap().remove(cwd);
        let mut checked = self.checked.lock().unwrap();
        let last_at = checked.get(cwd).and_then(|c| c.at);
        let entry = match &result {
            Ok(s) => Checked {
                cwd: cwd.to_string(),
                at: Some(now_ms()),
                error: None,
                status: Some(s.clone()),
            },
            Err(e) => Checked {
                cwd: cwd.to_string(),
                at: last_at,
                error: Some(e.clone()),
                status: checked.get(cwd).and_then(|c| c.status.clone()),
            },
        };
        checked.insert(cwd.to_string(), entry);
        result
    }

    /// The fetch someone else ran: its error, or the state now.
    fn after_wait(&self, cwd: &str) -> Result<GitStatus, String> {
        if let Some(e) = self
            .checked
            .lock()
            .unwrap()
            .get(cwd)
            .and_then(|c| c.error.clone())
        {
            return Err(e);
        }
        keeprun_core::git::status(Path::new(cwd))
    }

    /// A pull fetched and brought the branch up to date.
    pub fn pulled(&self, cwd: &str, status: &GitStatus) {
        self.told.lock().unwrap().insert(cwd.to_string(), 0);
        self.checked.lock().unwrap().insert(
            cwd.to_string(),
            Checked {
                cwd: cwd.to_string(),
                at: Some(now_ms()),
                error: None,
                status: Some(status.clone()),
            },
        );
    }

    /// The state read without a fetch. A pull by a task or from a terminal moved the branch:
    /// the last check's record, which the sidebar counts from, follows it.
    pub fn seen(&self, cwd: &str, status: &GitStatus) {
        if let Some(c) = self.checked.lock().unwrap().get_mut(cwd) {
            if c.status.as_ref() != Some(status) {
                c.status = Some(status.clone());
            }
        }
    }

    /// Folders the last check found commits to pull in.
    fn behind_folders(&self) -> Vec<String> {
        self.checked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, c)| {
                c.status
                    .as_ref()
                    .is_some_and(|s| matches!(s.sync, Sync::Behind | Sync::Diverged))
            })
            .map(|(cwd, _)| cwd.clone())
            .collect()
    }

    /// Tell the user once why an app that updates on its own cannot. `reason` None: it can
    /// again, and the next reason is news.
    fn stuck<R: Runtime>(&self, app: &AppHandle<R>, cwd: &str, name: &str, reason: Option<String>) {
        let mut told = self.told_stuck.lock().unwrap();
        let Some(reason) = reason else {
            told.remove(cwd);
            return;
        };
        if told.get(cwd) == Some(&reason) {
            return;
        }
        told.insert(cwd.to_string(), reason.clone());
        drop(told);
        let title = self
            .text
            .lock()
            .unwrap()
            .failed_title
            .replace("{name}", name);
        let _ = app
            .notification()
            .builder()
            .title(title)
            .body(reason)
            .show();
    }

    pub(crate) fn checked(&self, cwd: &str) -> Option<Checked> {
        self.checked.lock().unwrap().get(cwd).cloned()
    }
}

/// How many new commits to tell the user about, if any: more than last time.
fn news(told: &mut HashMap<String, u32>, cwd: &str, s: &GitStatus) -> Option<u32> {
    let behind = match s.sync {
        Sync::Behind | Sync::Diverged => s.behind,
        _ => 0,
    };
    let before = told.insert(cwd.to_string(), behind).unwrap_or(0);
    (behind > before).then_some(behind)
}

/// Apps worth checking: enabled, one per folder.
fn folders(apps: &[AppView]) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    apps.iter()
        .filter(|a| !a.spec.disabled)
        .filter_map(|a| {
            let cwd = a.spec.cwd.to_string_lossy().to_string();
            seen.insert(cwd.to_lowercase())
                .then(|| (cwd, a.spec.name.clone()))
        })
        .collect()
}

pub fn setup<R: Runtime>(app: &AppHandle<R>) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST).await;
        let mut last: Option<Instant> = None;
        let mut auto_last: Option<Instant> = None;
        let mut schedule = Schedule::default();
        loop {
            let minutes = handle.state::<Remotes>().minutes.load(Ordering::Relaxed);
            let due = minutes > 0
                && last.is_none_or(|t| t.elapsed() >= Duration::from_secs(minutes as u64 * 60));
            let auto_due = auto_last.is_none_or(|t| t.elapsed() >= AUTO_CHECK);
            if let Some(apps) = crate::tray::list_apps().await {
                let automatic: Vec<AppView> = apps
                    .iter()
                    .filter(|a| a.spec.auto_update.is_some())
                    .cloned()
                    .collect();
                let quiet: HashSet<String> = folders(&automatic)
                    .into_iter()
                    .map(|(cwd, _)| cwd.to_lowercase())
                    .collect();
                if due {
                    last = Some(Instant::now());
                    auto_last = Some(Instant::now());
                    check_all(&handle, folders(&apps), &quiet).await;
                } else if auto_due && !automatic.is_empty() {
                    auto_last = Some(Instant::now());
                    check_all(&handle, folders(&automatic), &quiet).await;
                }
                update_due(&handle, &automatic, &mut schedule).await;
            }
            // Between fetches, read the folders that had commits to pull again without one:
            // a pull by a task or from a terminal clears the count in the sidebar.
            let handle2 = handle.clone();
            let _ = tauri::async_runtime::spawn_blocking(move || {
                let state = handle2.state::<Remotes>();
                for cwd in state.behind_folders() {
                    if state.busy.lock().unwrap().contains(&cwd) {
                        continue;
                    }
                    if let Ok(s) = keeprun_core::git::status(Path::new(&cwd)) {
                        state.seen(&cwd, &s);
                    }
                }
            })
            .await;
            tokio::time::sleep(TICK).await;
        }
    });
}

/// Fetch each folder, and notify about new commits, except for apps that update on their own.
async fn check_all<R: Runtime>(
    app: &AppHandle<R>,
    folders: Vec<(String, String)>,
    quiet: &HashSet<String>,
) {
    for (cwd, name) in folders {
        let handle = app.clone();
        let dir = cwd.clone();
        let result =
            tauri::async_runtime::spawn_blocking(move || handle.state::<Remotes>().fetch(&dir))
                .await;
        let Ok(result) = result else { continue };
        let state = app.state::<Remotes>();
        let Some(checked) = state.checked(&cwd) else {
            continue;
        };
        let auto = quiet.contains(&cwd.to_lowercase());
        // Not a Git repository, or no Git: nothing to say, now or later. An app that should
        // update on its own and never could is told below.
        if !auto && (result.as_ref().is_err_and(|e| e == "no-git") || checked.status.is_none()) {
            continue;
        }
        let _ = app.emit("git-checked", &checked);
        let status = match result {
            Ok(s) => s,
            Err(e) => {
                // An app that updates on its own stops doing so while its remote cannot be
                // read: nobody clicks, so nobody would see why.
                if auto {
                    let e = match e.as_str() {
                        "no-git" => "Git is not installed or not on PATH.".to_string(),
                        _ => e,
                    };
                    state.stuck(app, &cwd, &name, Some(e));
                }
                continue;
            }
        };
        if auto {
            // Only a branch that is behind its remote, and nothing else, can fast-forward.
            let text = state.text.lock().unwrap().clone();
            let word = |key: &str, or: &str| {
                text.words
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| or.to_string())
            };
            let reason = match status.sync {
                Sync::Diverged => Some(word(
                    "diverged",
                    "This branch and its remote both have new commits, so a pull cannot \
                     fast-forward. Merge or rebase in your editor or terminal.",
                )),
                Sync::Detached => Some(word("detached", "Detached HEAD")),
                Sync::Gone => Some(word("gone", "Remote branch deleted")),
                Sync::NoUpstream => Some(word("no_upstream", "Not tracking a remote branch")),
                _ => None,
            };
            state.stuck(app, &cwd, &name, reason);
        }
        let count = news(&mut state.told.lock().unwrap(), &cwd, &status);
        let notify = state.notify.load(Ordering::Relaxed) && !auto;
        if let (Some(count), true) = (count, notify) {
            let text = state.text.lock().unwrap().clone();
            let upstream = status.upstream.as_deref().unwrap_or("");
            let _ = app
                .notification()
                .builder()
                .title(text.title.replace("{name}", &name))
                .body(
                    text.body
                        .replace("{count}", &count.to_string())
                        .replace("{upstream}", upstream),
                )
                .show();
        }
    }
}

/// What the schedule did already, so nothing runs twice.
#[derive(Default)]
struct Schedule {
    /// Day of the last timed update per app id.
    ran_on: HashMap<String, i32>,
    /// The check an app in "now" mode was last updated after: a failed update is tried again
    /// after the next check, not every half minute.
    tried: HashMap<String, u64>,
    /// The error last told per app: the same one is not told again.
    told_error: HashMap<String, String>,
}

/// Update the apps whose settings say so: right away when the last check found new commits,
/// or at their time of day when there are new commits or the build is behind the code.
async fn update_due<R: Runtime>(app: &AppHandle<R>, apps: &[AppView], sched: &mut Schedule) {
    let now = time::OffsetDateTime::now_local().ok();
    for a in apps.iter().filter(|a| !a.spec.disabled) {
        let Some(when) = a.spec.auto_update.as_deref() else {
            continue;
        };
        let id = &a.spec.id;
        if app.state::<Updates>().is_running(id) || a.task.as_ref().is_some_and(|t| t.running) {
            continue;
        }
        let cwd = a.spec.cwd.to_string_lossy().to_string();
        let checked = app.state::<Remotes>().checked(&cwd);
        let behind = checked
            .as_ref()
            .and_then(|c| c.status.as_ref())
            .is_some_and(|s| s.sync == Sync::Behind && s.behind > 0);
        let at = checked.as_ref().and_then(|c| c.at).unwrap_or(0);
        // Pulled already, and the steps after it are left: an update that failed, or another
        // app in the same repository pulled. Commits of this computer's own do not count.
        let owed = a.update_owed
            && a.update
                .as_ref()
                .is_none_or(|u| u.error.is_none() || u.tries < MAX_TRIES)
            && checked
                .as_ref()
                .and_then(|c| c.status.as_ref())
                .is_some_and(|s| s.sync == Sync::InSync);
        let mut timed = None;
        let go = if when == "now" {
            (behind || owed) && sched.tried.get(id) != Some(&at)
        } else {
            let (Some((h, m)), Some(now)) = (time_of_day(when), now) else {
                continue;
            };
            let Some((_, day)) = in_window(now, h, m) else {
                continue;
            };
            // One try per check, so a failure is tried again after the next check within the
            // hour, and not every half minute.
            timed = Some(day);
            (behind || owed)
                && sched.ran_on.get(id) != Some(&day)
                && sched.tried.get(id) != Some(&at)
        };
        if !go {
            continue;
        }
        let result = app_update::run(app, id, false, true).await;
        // The pull fetched too, which counts as a check: the next try waits for one after it.
        let at = app
            .state::<Remotes>()
            .checked(&cwd)
            .and_then(|c| c.at)
            .unwrap_or(0);
        sched.tried.insert(id.clone(), at);
        let Ok(p) = result else {
            continue;
        };
        // Done for the day only when it worked.
        if let (Some(day), None) = (timed, &p.error) {
            sched.ran_on.insert(id.clone(), day);
        }
        notify_update(app, &a.spec.name, &p, sched);
    }
}

/// Whether `now` is within the hour after the time of day `h:m`: an update of another app, or
/// a slow fetch, may hold the loop past the minute itself. Returns the minutes since that time
/// and the day it fell on, which counts as the day of the update, also past midnight.
fn in_window(now: time::OffsetDateTime, h: u8, m: u8) -> Option<(u32, i32)> {
    let minute = u32::from(now.hour()) * 60 + u32::from(now.minute());
    let target = u32::from(h) * 60 + u32::from(m);
    let since = (minute + 24 * 60 - target) % (24 * 60);
    if since >= UPDATE_WINDOW_MINUTES {
        return None;
    }
    let at = now - time::Duration::minutes(i64::from(since));
    Some((since, at.date().to_julian_day()))
}

/// Tell the user what an automatic update did, or why it stopped. A failure is told once.
fn notify_update<R: Runtime>(app: &AppHandle<R>, name: &str, p: &Progress, sched: &mut Schedule) {
    let text = app.state::<Remotes>().text.lock().unwrap().clone();
    let (title, body) = match &p.error {
        None => {
            sched.told_error.remove(&p.id);
            (
                text.updated_title.replace("{name}", name),
                app_update::summary(p, &text.words),
            )
        }
        Some(e) => {
            if sched.told_error.get(&p.id) == Some(e) {
                return;
            }
            sched.told_error.insert(p.id.clone(), e.clone());
            (text.failed_title.replace("{name}", name), e.clone())
        }
    };
    let _ = app.notification().builder().title(title).body(body).show();
}

/// Fetch for the UI: the refresh button, or opening an app when background checks are on.
/// Never asks for credentials.
#[tauri::command(async)]
pub fn git_fetch<R: Runtime>(app: AppHandle<R>, cwd: String) -> Result<GitStatus, String> {
    let state = app.state::<Remotes>();
    let result = state.fetch(&cwd);
    if let Ok(s) = &result {
        // The user sees it now: do not notify about these commits again.
        let behind = if matches!(s.sync, Sync::Behind | Sync::Diverged) {
            s.behind
        } else {
            0
        };
        state.told.lock().unwrap().insert(cwd.clone(), behind);
    }
    if let Some(c) = state.checked(&cwd) {
        let _ = app.emit("git-checked", &c);
    }
    result
}

/// The last fetch of a folder, for the UI to show when it happened.
#[tauri::command]
pub fn git_checked<R: Runtime>(app: AppHandle<R>, cwd: String) -> Option<Checked> {
    app.state::<Remotes>().checked(&cwd)
}

/// Commits to pull per folder, as of the last fetch. Folders with none are left out.
#[tauri::command]
pub fn git_behind<R: Runtime>(app: AppHandle<R>) -> HashMap<String, u32> {
    app.state::<Remotes>()
        .checked
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(cwd, c)| {
            let s = c.status.as_ref()?;
            (matches!(s.sync, Sync::Behind | Sync::Diverged) && s.behind > 0)
                .then(|| (cwd.clone(), s.behind))
        })
        .collect()
}

/// The user's choices and the notification text in their language.
#[tauri::command]
pub fn set_git_watch<R: Runtime>(app: AppHandle<R>, minutes: u32, notify: bool, text: RemoteText) {
    let state = app.state::<Remotes>();
    state.minutes.store(minutes, Ordering::Relaxed);
    state.notify.store(notify, Ordering::Relaxed);
    *state.text.lock().unwrap() = text;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn behind(n: u32) -> GitStatus {
        GitStatus {
            behind: n,
            sync: if n > 0 { Sync::Behind } else { Sync::InSync },
            ..Default::default()
        }
    }

    #[test]
    fn timed_updates_run_within_the_hour_also_past_midnight() {
        use time::macros::datetime;
        let at = |t: time::PrimitiveDateTime| t.assume_utc();
        let (since, day) = in_window(at(datetime!(2026-12-03 03:00)), 3, 0).unwrap();
        assert_eq!(since, 0);
        assert_eq!(
            in_window(at(datetime!(2026-12-03 03:59)), 3, 0).unwrap().1,
            day
        );
        assert!(in_window(at(datetime!(2026-12-03 04:00)), 3, 0).is_none());
        assert!(in_window(at(datetime!(2026-12-03 02:59)), 3, 0).is_none());
        // 23:30: the window runs into the next day, which still counts as the day before.
        let (_, d1) = in_window(at(datetime!(2026-12-03 23:45)), 23, 30).unwrap();
        let (since, d2) = in_window(at(datetime!(2026-12-04 00:20)), 23, 30).unwrap();
        assert_eq!((since, d1), (50, d2));
        assert!(in_window(at(datetime!(2026-12-04 00:30)), 23, 30).is_none());
    }

    #[test]
    fn notifies_only_about_more_commits() {
        let mut told = HashMap::new();
        assert_eq!(news(&mut told, "a", &behind(0)), None);
        assert_eq!(news(&mut told, "a", &behind(2)), Some(2));
        // Same commits on the next check: no second notification.
        assert_eq!(news(&mut told, "a", &behind(2)), None);
        assert_eq!(news(&mut told, "a", &behind(3)), Some(3));
        // Pulled, then new commits again.
        assert_eq!(news(&mut told, "a", &behind(0)), None);
        assert_eq!(news(&mut told, "a", &behind(1)), Some(1));
        // Merged or gone branches have nothing to pull.
        let merged = GitStatus {
            sync: Sync::Merged,
            ..Default::default()
        };
        assert_eq!(news(&mut told, "b", &merged), None);
    }
}
