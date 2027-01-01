//! Owns every managed process: start, stop, restart policy, stats, logs and events.
//!
//! Desired state works like Docker's "unless-stopped": an app the user started is started
//! again when the agent starts (boot, crash, upgrade) if `autostart` is on. An app the user
//! stopped stays stopped. Agent shutdown does not change desired state.

mod auto;
mod deploy;

use crate::copies;
use crate::db::{Db, Locked};
use crate::health;
use crate::job::{self, Job};
use anyhow::{anyhow, Result};
use keeprun_core::issue::{self, IssueTracker, Levels};
use keeprun_core::model::{
    changed_keys, read_env_file, slugify, valid_auto_update, AppSpec, AppState, AppView, Applied,
    BuildStatus, EnvFileStatus, Event, EventKind, FreePort, FreePortRequest, HealthStatus,
    IssueReport, LogLine, MigrationStatus, NewApp, Notice, NoticeKind, OutsideCopy, PortHolder,
    PortKind, PortMismatch, PortUse, PortsReport, ProcUse, RestartPolicy, RunPhase, RunTask, Stats,
    Stream, TaskRun, TaskSpec, UpdateApp,
};
use keeprun_core::phase::PhaseTracker;
use keeprun_core::Settings;
use keeprun_core::{build, migrate, ports, update};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::broadcast;

const LOG_BUFFER_LINES: usize = 2000;
/// Failed starts after the agent started before the user is told, for an app without a limit.
const BOOT_TRIES: u32 = 5;
const LOG_FILE_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// A run longer than this resets the restart counter.
const STABLE_RUN: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How often running apps are checked for copies started outside Keeprun.
const COPY_CHECK: Duration = Duration::from_secs(10);
/// How often health checks run, and how long a new run gets before the first one counts.
const HEALTH_CHECK: Duration = Duration::from_secs(10);
const HEALTH_GRACE: Duration = Duration::from_secs(20);
/// Failed health checks in a row before an app with `health_restart` is restarted.
const HEALTH_FAILURES: u32 = 3;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// "45s", "13 min", "2 h 5 min".
fn human_duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// Delay before restart number `n` (1 based): 1s, 2s, 4s ... capped at 60s.
pub fn backoff(n: u32) -> Duration {
    let secs = 1u64.checked_shl(n.saturating_sub(1)).unwrap_or(u64::MAX);
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

/// Error kinds the API maps to HTTP status codes.
#[derive(Debug)]
pub enum SupError {
    NotFound(String),
    Conflict(String),
    BadRequest(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for SupError {
    fn from(e: anyhow::Error) -> Self {
        SupError::Internal(e)
    }
}

impl std::fmt::Display for SupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SupError::NotFound(s) | SupError::Conflict(s) | SupError::BadRequest(s) => {
                f.write_str(s)
            }
            SupError::Internal(e) => write!(f, "{e:#}"),
        }
    }
}

pub struct Supervisor {
    settings: Arc<Settings>,
    db: Db,
    apps: RwLock<BTreeMap<String, Arc<Managed>>>,
    ncpu: f32,
    /// Ports handed out to coding agents and still held.
    holds: crate::free_ports::Holds,
    /// The agent is stopping: nothing new starts.
    closing: AtomicBool,
}

struct Managed {
    spec: RwLock<AppSpec>,
    /// Secrets that could not be read, as stored. The app does not start until they are
    /// entered again.
    locked: Mutex<Locked>,
    rt: Mutex<Runtime>,
    logs: LogHub,
    task: Mutex<TaskSlot>,
    env_cache: Mutex<EnvCache>,
    /// Copies running outside Keeprun, from the last check.
    outside: Mutex<Vec<OutsideCopy>>,
    /// What Keeprun's own copy looks like, to tell copies from dev tools in the same folder.
    /// Saved next to the logs, so it survives agent restarts.
    fingerprint: Mutex<copies::Fingerprint>,
    /// Last health check of the current run.
    health: Mutex<Option<HealthStatus>>,
    /// Restarted for failed health checks, and no check has passed since. A check that keeps
    /// failing after a restart is likely wrong, e.g. a typo in the path: restarting again
    /// would only loop.
    health_restarted: Mutex<bool>,
    /// Migration files added since the last successful migrate run, from the last check.
    migration_files: Mutex<Vec<String>>,
    /// The build against the checked-out commit, from the last check. None without a build
    /// task or a Git repository.
    build: Mutex<Option<BuildStatus>>,
    deploy: Mutex<deploy::Deploy>,
    /// Automatic updates. Never locked together with another of these.
    auto: Mutex<auto::Auto>,
    /// What will make a start or a task fail, from the last check.
    notices: Mutex<Vec<Notice>>,
}

/// The commit the last build through Keeprun came from. Saved next to the app's logs.
#[derive(serde::Serialize, serde::Deserialize)]
struct Built {
    commit: String,
    at: u64,
}

type EnvVars = BTreeMap<String, String>;

/// Said under a task that failed under the installed service: the usual cause nobody sees.
fn task_account_note(run_as: Option<&str>) -> String {
    format!(
        "Keeprun runs this app's tasks as the {} account, not as you. It has none of your \
         account's Git sign-in, SSH keys, npm login or per-user programs. A command that works \
         in your terminal and fails here usually needs one of them.",
        run_as.unwrap_or("LocalSystem")
    )
}

/// How long an app listens on other ports than its own before Keeprun says so. Dev servers
/// can open a helper port a moment before the main one.
const MISMATCH_AFTER_MS: u64 = 30_000;

/// The linked env file, parsed again only when its path, size or modified time changes.
/// Status polls ask for it every second.
#[derive(Default)]
struct EnvCache {
    stamp: Option<(PathBuf, Option<SystemTime>, Option<u64>)>,
    vars: Option<Result<EnvVars, String>>,
}

/// One task at a time per app. Tasks run beside the app and are never restarted.
#[derive(Default)]
struct TaskSlot {
    run: Option<TaskRun>,
    job: Option<Arc<Job>>,
    /// Increments per task, so a late exit never overwrites a newer run.
    seq: u64,
    stop_requested: bool,
    /// The account that asked to stop the task, for the event when it ends.
    stopped_by: Option<String>,
}

#[derive(Default)]
struct Runtime {
    state: Option<AppState>,
    pid: Option<u32>,
    exit_code: Option<i32>,
    started_at: Option<u64>,
    started_instant: Option<Instant>,
    job: Option<Arc<Job>>,
    /// Set while the app runs as another account: dropping it asks the app to stop.
    stopper: Option<job::Stopper>,
    /// Increments on every spawn and on cancel, so stale exits and timers are ignored.
    generation: u64,
    /// Counts runs whose process started. Output read for an older run is marked as such.
    run: u64,
    restarts: u32,
    next_restart_at: Option<u64>,
    /// The port picked for `PORT=auto` on the current or last run. Saved next to the logs, so
    /// the app comes back on the same port after an agent restart when it is still free.
    auto_port: Option<u16>,
    cpu_sample: Option<(Instant, u64)>,
    cpu_percent: f32,
    /// CPU time of each process at the last sample, and the share worked out from it.
    proc_cpu: HashMap<u32, (u64, f32)>,
    /// Since when, in Unix milliseconds, the running app listens on ports other than the one
    /// it is set to. Reported after `MISMATCH_AFTER_MS`, so a helper port opened first is not.
    mismatch_since: Option<u64>,
    /// Env file variables the current process started with. None without a linked file or
    /// when it could not be read at start.
    env_file_loaded: Option<EnvVars>,
    /// Starting, and the before-start task runs. No process yet.
    prestart: bool,
    /// The account that asked to stop the app, for the event when it ends.
    stopped_by: Option<String>,
    /// Why the app is Failed without having crashed: its start or its before-start task failed.
    failure: Option<String>,
    /// The folder, command or environment changed since this run started: it still runs on
    /// the old ones.
    restart_needed: bool,
    /// Started with the agent, and not up for long since: tried again until it is. What it
    /// needs, such as a database on this or another computer, may come up later.
    boot: bool,
    /// The user was told that the app does not come up after the agent started.
    boot_told: bool,
    /// The task before start has not succeeded for this start yet.
    owes_prestart: bool,
}

pub struct LogHub {
    tx: broadcast::Sender<LogLine>,
    /// The current run, and the last task.
    buffer: Mutex<VecDeque<LogLine>>,
    /// The app output of the run before the current one.
    previous: Mutex<VecDeque<LogLine>>,
    /// A run began and its first line was not added yet.
    fresh: AtomicBool,
    /// The same for a task.
    fresh_task: AtomicBool,
    file: Mutex<Option<(PathBuf, File)>>,
    /// Errors in the app output of the current run. Task output does not count.
    issue: Mutex<IssueTracker>,
    /// The first line of the current run that says the database needs migrating.
    migration: Mutex<Option<String>>,
    /// Error and warning levels of app output, and of task output, each in order.
    levels: Mutex<(Levels, Levels)>,
    /// Compile and ready lines of the current run's app output.
    phase: Mutex<PhaseTracker>,
}

/// How much of the log file is read for the last run when the agent starts.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;

/// The app output of the last run in a log file, so a crash before a restart of the computer
/// can still be read.
fn last_run(path: &std::path::Path) -> VecDeque<LogLine> {
    use std::io::{Read, Seek, SeekFrom};
    let mut bytes = vec![];
    let _ = File::open(path).and_then(|mut f| {
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
        f.take(TAIL_BYTES).read_to_end(&mut bytes)
    });
    let mut levels = Levels::default();
    let mut lines: Vec<LogLine> = String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, ' ');
            let ts = parts.next()?.parse().ok()?;
            let stream = match parts.next()? {
                "out" => Stream::Stdout,
                "err" => Stream::Stderr,
                "sys" => Stream::System,
                _ => return None,
            };
            let text = parts.next().unwrap_or_default().to_string();
            Some(LogLine {
                ts,
                level: (stream != Stream::System)
                    .then(|| levels.next(&text))
                    .flatten(),
                stream,
                text,
                task: false,
                new_run: false,
            })
        })
        .collect();
    let start = lines
        .iter()
        .rposition(|l| l.stream == Stream::System && l.text.starts_with("Started: "))
        .unwrap_or(0);
    lines.drain(..start.max(lines.len().saturating_sub(LOG_BUFFER_LINES)));
    lines.into()
}

impl LogHub {
    fn new(dir: PathBuf) -> Self {
        let (tx, _) = broadcast::channel(1024);
        let previous = last_run(&dir.join("current.log"));
        let file = std::fs::create_dir_all(&dir).ok().and_then(|_| {
            let path = dir.join("current.log");
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .ok()
                .map(|f| (path, f))
        });
        LogHub {
            tx,
            buffer: Mutex::new(VecDeque::with_capacity(LOG_BUFFER_LINES)),
            previous: Mutex::new(previous),
            fresh: AtomicBool::new(false),
            fresh_task: AtomicBool::new(false),
            file: Mutex::new(file),
            issue: Mutex::default(),
            migration: Mutex::default(),
            levels: Mutex::default(),
            phase: Mutex::default(),
        }
    }

    /// A run shows alone, whatever started it: the output of the run before moves aside, where
    /// it can still be read, and the next line tells open log views to drop it too. The log
    /// file keeps every run.
    fn new_run(&self) {
        let mut buffer = self.buffer.lock().unwrap();
        let (task, app): (VecDeque<_>, VecDeque<_>) = buffer.drain(..).partition(|l| l.task);
        *buffer = task;
        if !app.is_empty() {
            *self.previous.lock().unwrap() = app;
        }
        self.fresh.store(true, Ordering::Relaxed);
    }

    /// The same for a task: the output of the one before it goes.
    fn new_task(&self) {
        self.buffer.lock().unwrap().retain(|l| !l.task);
        self.fresh_task.store(true, Ordering::Relaxed);
    }

    pub fn push(&self, stream: Stream, text: String) {
        self.push_line(stream, text, false, false);
    }

    /// Add a line of output. `stale` marks output of an earlier run that arrives after the
    /// next run has started, e.g. from a pipe a crashed tree still held. It joins that run's
    /// output and does not count towards the new run's errors or phase.
    fn push_line(&self, stream: Stream, text: String, task: bool, stale: bool) {
        // Terminal codes such as colors or `ESC[?25h` (show the cursor) mean nothing here.
        let text = if text.contains('\u{1b}') {
            issue::strip_ansi(&text)
        } else {
            text
        };
        let level = match stream {
            _ if stale => None,
            Stream::System => None,
            _ => {
                let mut levels = self.levels.lock().unwrap();
                let tracker = if task { &mut levels.1 } else { &mut levels.0 };
                tracker.next(&text)
            }
        };
        let line = LogLine {
            ts: now_ms(),
            stream,
            text,
            task,
            level,
            new_run: !stale
                && if task {
                    self.fresh_task.swap(false, Ordering::Relaxed)
                } else {
                    self.fresh.swap(false, Ordering::Relaxed)
                },
        };
        if stale {
            let mut previous = self.previous.lock().unwrap();
            if previous.len() == LOG_BUFFER_LINES {
                previous.pop_front();
            }
            previous.push_back(line.clone());
            drop(previous);
            self.write_file(&line);
            return;
        }
        {
            let mut buf = self.buffer.lock().unwrap();
            if buf.len() == LOG_BUFFER_LINES {
                buf.pop_front();
            }
            buf.push_back(line.clone());
        }
        if !task && stream != Stream::System {
            self.issue.lock().unwrap().feed(&line.text, line.ts);
            self.phase.lock().unwrap().feed(&line.text, line.ts);
            if migrate::is_pending(&line.text) {
                let mut hint = self.migration.lock().unwrap();
                if hint.is_none() {
                    let text = issue::strip_ansi(&line.text);
                    *hint = Some(text.trim().chars().take(300).collect());
                }
            }
        }
        self.write_file(&line);
        let _ = self.tx.send(line);
    }

    fn write_file(&self, line: &LogLine) {
        let mut guard = self.file.lock().unwrap();
        let Some((path, file)) = guard.as_mut() else {
            return;
        };
        let tag = match (line.task, line.stream) {
            (false, Stream::Stdout) => "out",
            (false, Stream::Stderr) => "err",
            (false, Stream::System) => "sys",
            (true, Stream::Stdout) => "task-out",
            (true, Stream::Stderr) => "task-err",
            (true, Stream::System) => "task-sys",
        };
        let _ = writeln!(file, "{} {} {}", line.ts, tag, line.text);
        if file
            .metadata()
            .map(|m| m.len() > LOG_FILE_MAX_BYTES)
            .unwrap_or(false)
        {
            let prev = path.with_file_name("previous.log");
            let _ = std::fs::remove_file(&prev);
            let _ = std::fs::rename(&*path, &prev);
            if let Ok(f) = OpenOptions::new().create(true).append(true).open(&*path) {
                *file = f;
            }
        }
    }

    pub fn recent(&self, tail: usize) -> Vec<LogLine> {
        let buf = self.buffer.lock().unwrap();
        buf.iter()
            .skip(buf.len().saturating_sub(tail))
            .cloned()
            .collect()
    }

    /// The last `tail` lines of the run before the current one.
    pub fn previous(&self, tail: usize) -> Vec<LogLine> {
        let buf = self.previous.lock().unwrap();
        buf.iter()
            .skip(buf.len().saturating_sub(tail))
            .cloned()
            .collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogLine> {
        self.tx.subscribe()
    }

    fn clear_issue(&self) {
        self.issue.lock().unwrap().clear();
    }

    fn clear_migration(&self) {
        *self.migration.lock().unwrap() = None;
    }
}

#[cfg(test)]
impl Supervisor {
    fn app_logs_feed_for_test(&self, id: &str, text: &str) {
        self.get(id).unwrap().logs.push(Stream::Stdout, text.into());
    }
}

impl Managed {
    /// Why the app cannot start, when a secret of it cannot be read.
    fn locked_error(&self) -> Option<String> {
        let locked = self.locked.lock().unwrap();
        let names: Vec<&str> = locked.keys().map(String::as_str).collect();
        (!names.is_empty()).then(|| {
            format!(
                "Windows cannot decrypt {} on this computer, so the app does not start. Enter the value again in the Environment tab, or remove the variable.",
                names.join(", ")
            )
        })
    }

    fn state(&self) -> AppState {
        self.rt.lock().unwrap().state.unwrap_or(AppState::Stopped)
    }

    /// The linked env file as it is on disk now. None when the app has no env file.
    fn file_env(&self, spec: &AppSpec) -> Option<Result<EnvVars, String>> {
        let file = spec.env_file.as_deref()?;
        let path = spec.cwd.join(file);
        let meta = std::fs::metadata(&path).ok();
        let stamp = (
            path,
            meta.as_ref().and_then(|m| m.modified().ok()),
            meta.as_ref().map(|m| m.len()),
        );
        let mut cache = self.env_cache.lock().unwrap();
        if cache.stamp.as_ref() != Some(&stamp) || cache.vars.is_none() {
            cache.vars = Some(read_env_file(&spec.cwd, file));
            cache.stamp = Some(stamp);
        }
        cache.vars.clone()
    }

    /// An update is at its pull or at a step after it.
    fn updating(&self) -> bool {
        let pulling = self.auto.lock().unwrap().pulling;
        pulling || self.deploy.lock().unwrap().running()
    }

    /// What a process of this app gets: the env file, overridden by the app variables.
    fn effective_env(&self, spec: &AppSpec) -> (EnvVars, Option<Result<EnvVars, String>>) {
        let file = self.file_env(spec);
        let mut env = file.clone().and_then(Result::ok).unwrap_or_default();
        env.extend(spec.env.clone());
        // Keeprun's own, for the pull: see `pull`.
        env.retain(|k, _| !is_git_token(k));
        // As in a terminal with the project's Python environment active.
        if let Some(scripts) = keeprun_core::detect::venv_scripts(&spec.cwd) {
            let own = env
                .keys()
                .find(|k| k.eq_ignore_ascii_case("PATH"))
                .cloned()
                .and_then(|k| env.remove(&k));
            let path = own
                .or_else(|| std::env::var("PATH").ok())
                .unwrap_or_default();
            env.insert("PATH".into(), format!("{};{path}", scripts.display()));
        }
        (env, file)
    }

    fn env_file_status(&self, spec: &AppSpec, state: AppState) -> Option<EnvFileStatus> {
        let file = self.file_env(spec)?;
        let loaded = self.rt.lock().unwrap().env_file_loaded.clone();
        let empty = EnvVars::new();
        let now = file.as_ref().unwrap_or(&empty);
        let changed = if state.is_active() {
            changed_keys(loaded.as_ref().unwrap_or(&empty), now)
        } else {
            vec![]
        };
        Some(EnvFileStatus {
            keys: now.keys().cloned().collect(),
            port: job::port_of(now),
            changed,
            error: file.err(),
        })
    }

    /// The port the app is set to, and whether the running app listens on others instead and
    /// has for a while. Database ports of the app (an embedded Postgres) do not count.
    fn port_mismatch(
        &self,
        spec: &AppSpec,
        state: AppState,
        stats: Option<&Stats>,
    ) -> (Option<u16>, Option<PortMismatch>) {
        let listening: Vec<u16> = stats
            .filter(|_| state == AppState::Running)
            .map(|s| {
                s.uses
                    .iter()
                    .filter(|u| u.kind != PortKind::Database)
                    .map(|u| u.port)
                    .collect()
            })
            .unwrap_or_default();
        let env = self.effective_env(spec).0;
        let mut rt = self.rt.lock().unwrap();
        let wanted = if keeprun_core::model::wants_auto_port(&env) {
            rt.auto_port
        } else {
            job::port_of(&env)
        };
        let Some(w) = wanted.filter(|_| ports::mismatch(wanted, &listening)) else {
            rt.mismatch_since = None;
            return (wanted, None);
        };
        let now = now_ms();
        let since = *rt.mismatch_since.get_or_insert(now);
        drop(rt);
        if now.saturating_sub(since) < MISMATCH_AFTER_MS {
            return (wanted, None);
        }
        let mismatch = PortMismatch {
            wanted: w,
            listening,
            pinned_by: ports::pinned_by(&spec.cwd, &spec.command, w),
        };
        (wanted, Some(mismatch))
    }

    fn view(&self, mut stats: Option<Stats>) -> AppView {
        let spec = self.spec.read().unwrap().clone();
        let rt = self.rt.lock().unwrap();
        let state = rt.state.unwrap_or(AppState::Stopped);
        drop(rt);
        let env_file_status = self.env_file_status(&spec, state);
        let (wanted, port_mismatch) = self.port_mismatch(&spec, state, stats.as_ref());
        // Set to a port it does not listen on yet: still starting, or about to be reported.
        // Until then the app has no URL of its own, and its other ports are not taken for one.
        // Without a set port the app's own is a guess, and while its first build runs the
        // only ports open are usually the build tool's (a Next.js build worker, say). No URL
        // until it has been ready once; later recompiles keep the URL it has.
        let compiling = state == AppState::Running && {
            let t = self.logs.phase.lock().unwrap();
            (t.compiling(now_ms()) || t.building(now_ms())) && !t.ready()
        };
        if let Some(s) = stats.as_mut() {
            if (wanted.is_some() && s.main_port != wanted && port_mismatch.is_none())
                || (wanted.is_none() && compiling)
            {
                s.main_port = None;
                s.lan_ip = None;
                for u in s.uses.iter_mut().filter(|u| u.kind == PortKind::App) {
                    u.kind = ports::kind(u.port, &u.process, None);
                }
            }
        }
        let phase = (state == AppState::Running)
            .then(|| {
                let t = self.logs.phase.lock().unwrap();
                let listening = stats.as_ref().is_some_and(|s| s.main_port.is_some());
                if t.compiling(now_ms()) {
                    Some(RunPhase::Compiling)
                } else if listening {
                    Some(RunPhase::Ready)
                } else if t.building(now_ms()) {
                    Some(RunPhase::Building)
                } else if wanted.is_some() {
                    // Set to a port that does not answer yet.
                    Some(RunPhase::Starting)
                } else {
                    // No port to watch: only its output can tell.
                    t.ready().then_some(RunPhase::Ready)
                }
            })
            .flatten();
        let rt = self.rt.lock().unwrap();
        // A user stop ends the run; its errors are no longer news.
        let spec_has_health = spec.health_check.is_some();
        let issue = (spec.watch_errors && state != AppState::Stopped)
            .then(|| self.logs.issue.lock().unwrap().current(now_ms()))
            .flatten();
        let error = (state != AppState::Stopped)
            .then(|| self.logs.migration.lock().unwrap().clone())
            .flatten();
        let task = update::migrate_step(&spec).map(|t| t.name.clone());
        // New files alone are news only when there is a task to apply them. An app without
        // one either migrates itself on start (Drizzle, Prisma) or prints a schema error once
        // it needs them, and that error shows with or without a task.
        let new_files = if task.is_some() {
            self.migration_files.lock().unwrap().clone()
        } else {
            vec![]
        };
        let migration = (error.is_some() || !new_files.is_empty()).then_some(MigrationStatus {
            error,
            new_files,
            task,
        });
        let (service_updates, pulling) = {
            let a = self.auto.lock().unwrap();
            (a.own, a.pulling)
        };
        let deploy = self.deploy.lock().unwrap();
        AppView {
            service_updates,
            pulling,
            update: deploy.last.clone(),
            deployed: deploy.deployed.clone(),
            update_owed: deploy.owed(),
            migration,
            build: self.build.lock().unwrap().clone(),
            steps: update::steps(&spec),
            spec,
            state,
            pid: rt.pid,
            exit_code: rt.exit_code,
            started_at: rt.started_at,
            restarts: rt.restarts,
            next_restart_at: rt.next_restart_at,
            auto_port: rt.auto_port,
            stats,
            task: self.task.lock().unwrap().run.clone(),
            issue,
            env_file_status,
            outside: self.outside.lock().unwrap().clone(),
            health: (state == AppState::Running && spec_has_health)
                .then(|| self.health.lock().unwrap().clone())
                .flatten(),
            port_mismatch,
            phase,
            notices: self.notices.lock().unwrap().clone(),
            failure: (state == AppState::Failed || state == AppState::Restarting)
                .then(|| rt.failure.clone())
                .flatten(),
            restart_needed: state.is_active() && rt.restart_needed,
        }
    }
}

/// Why a port in a Windows excluded range cannot be used, and the two ways out.
fn reserved_port_message(port: u16, lo: u16, hi: u16) -> String {
    format!(
        "Port {port} is reserved by Windows (excluded port range {lo}-{hi}, usually held for \
         Hyper-V or WSL), so no program can listen on it. Set the port to auto and Keeprun picks \
         a free one on every start, or choose another port."
    )
}

/// What started a run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    User,
    Boot,
    Restart,
}

impl Supervisor {
    pub fn load(settings: Arc<Settings>) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&settings.data_dir)?;
        let db = Db::open(&settings.data_dir.join("keeprun.db"))?;
        let ncpu = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1) as f32;
        let sup = Arc::new(Supervisor {
            settings,
            db,
            apps: RwLock::new(BTreeMap::new()),
            ncpu,
            holds: Default::default(),
            closing: AtomicBool::new(false),
        });
        {
            let mut apps = sup.apps.write().unwrap();
            for stored in sup.db.load_apps()? {
                apps.insert(
                    stored.spec.id.clone(),
                    sup.managed(stored.spec, stored.locked),
                );
            }
        }
        Ok(sup)
    }

    /// Start apps the user left running, when they allow start with the agent.
    pub fn autostart(self: &Arc<Self>) -> Result<()> {
        for stored in self.db.load_apps()? {
            if stored.desired_running && stored.spec.autostart && !stored.spec.disabled {
                if let Ok(m) = self.get(&stored.spec.id) {
                    if let Some(msg) = m.locked_error() {
                        {
                            let mut rt = m.rt.lock().unwrap();
                            rt.state = Some(AppState::Failed);
                            rt.failure = Some(msg.clone());
                        }
                        self.failed(&m, EventKind::StartFailed, msg);
                        continue;
                    }
                    let why = "Started with the agent.".to_string();
                    if let Some(generation) = Self::begin(&m, None, false, Some(why)) {
                        m.rt.lock().unwrap().boot = true;
                        tracing::info!(app = %stored.spec.id, "autostart");
                        let _ = self.launch(&m, generation, Trigger::Boot);
                    }
                }
            }
        }
        Ok(())
    }

    fn managed(&self, spec: AppSpec, locked: Locked) -> Arc<Managed> {
        let logs = LogHub::new(self.settings.logs_dir().join(&spec.id));
        let fingerprint = std::fs::read_to_string(self.fingerprint_path(&spec.id))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let auto_port = std::fs::read_to_string(self.auto_port_path(&spec.id))
            .ok()
            .and_then(|t| t.trim().parse().ok());
        let deploy = Mutex::new(deploy::Deploy::load(&self.deploy_path(&spec.id)));
        Arc::new(Managed {
            spec: RwLock::new(spec),
            locked: Mutex::new(locked),
            rt: Mutex::new(Runtime {
                auto_port,
                ..Runtime::default()
            }),
            logs,
            task: Mutex::new(TaskSlot::default()),
            env_cache: Mutex::default(),
            outside: Mutex::default(),
            fingerprint: Mutex::new(fingerprint),
            health: Mutex::default(),
            health_restarted: Mutex::default(),
            migration_files: Mutex::default(),
            build: Mutex::default(),
            deploy,
            auto: Mutex::default(),
            notices: Mutex::default(),
        })
    }

    fn get(&self, id: &str) -> Result<Arc<Managed>, SupError> {
        self.apps.read().unwrap().get(id).cloned().ok_or_else(|| {
            SupError::NotFound(format!(
                "No app with id \"{id}\". Run `keeprun list` to see app ids."
            ))
        })
    }

    /// Record an event, with the account whose request is being handled, if any.
    fn event(&self, id: &str, kind: EventKind, message: impl Into<String>) {
        self.event_by(id, kind, message, crate::api::caller());
    }

    fn event_by(
        &self,
        id: &str,
        kind: EventKind,
        message: impl Into<String>,
        user: Option<String>,
    ) {
        if let Err(e) = self
            .db
            .add_event(id, kind, &message.into(), user.as_deref())
        {
            tracing::warn!("cannot write event: {e:#}");
        }
    }

    /// The app does not run and nothing starts it again soon: an event, and an error in the
    /// Windows Event Log for whoever watches the server.
    fn failed(&self, m: &Managed, kind: EventKind, msg: String) {
        let (id, name) = {
            let s = m.spec.read().unwrap();
            (s.id.clone(), s.name.clone())
        };
        m.logs.push(Stream::System, msg.clone());
        self.event(&id, kind, msg.clone());
        if self.settings.env == keeprun_core::Env::Prod {
            crate::eventlog::app_failed(&format!("The app {name} ({id}) does not run. {msg}"));
        }
    }

    /// Ids of saved apps that could not be loaded, and so are missing from the list.
    pub fn unreadable(&self) -> Vec<String> {
        self.db.unreadable()
    }

    pub fn list(&self) -> Vec<AppView> {
        let apps: Vec<Arc<Managed>> = self.apps.read().unwrap().values().cloned().collect();
        let ports = if apps.iter().any(|m| m.state() == AppState::Running) {
            job::listeners()
        } else {
            vec![]
        };
        apps.iter().map(|m| m.view(self.stats(m, &ports))).collect()
    }

    pub fn view(&self, id: &str) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        let ports = if m.state() == AppState::Running {
            job::listeners()
        } else {
            vec![]
        };
        Ok(m.view(self.stats(&m, &ports)))
    }

    fn stats(&self, m: &Managed, listeners: &[job::Listener]) -> Option<Stats> {
        let mut rt = m.rt.lock().unwrap();
        let job = rt.job.clone()?;
        let pids = job.process_ids();
        let cpu = job.cpu_time();
        let now = Instant::now();
        let share = |used: u64, elapsed: f32| {
            (used as f32 / 10_000_000.0 / elapsed / self.ncpu * 100.0).clamp(0.0, 100.0)
        };
        // Sample at most every 500 ms so frequent polls do not produce noise.
        let elapsed = match rt.cpu_sample {
            Some((t, _)) => Some(now.duration_since(t).as_secs_f32()).filter(|e| *e >= 0.5),
            None => Some(0.0),
        };
        if let Some(elapsed) = elapsed {
            if let Some((_, prev)) = rt.cpu_sample {
                rt.cpu_percent = share(cpu.saturating_sub(prev), elapsed);
            }
            rt.cpu_sample = Some((now, cpu));
            // A process first seen now has no earlier time to compare with: it shows 0.
            let old = std::mem::take(&mut rt.proc_cpu);
            for &pid in &pids {
                let Some(time) = job::cpu_time_of(pid) else {
                    continue;
                };
                let percent = match old.get(&pid) {
                    Some((prev, _)) if elapsed > 0.0 => share(time.saturating_sub(*prev), elapsed),
                    _ => 0.0,
                };
                rt.proc_cpu.insert(pid, (time, percent));
            }
        }
        let cpu_percent = rt.cpu_percent;
        let mut tree: Vec<ProcUse> = pids
            .iter()
            .map(|&pid| ProcUse {
                pid,
                name: job::process_name(pid).unwrap_or_default(),
                cpu_percent: rt.proc_cpu.get(&pid).map_or(0.0, |p| p.1),
                memory_bytes: job::memory_of(pid),
            })
            .collect();
        tree.sort_by(|a, b| b.memory_bytes.cmp(&a.memory_bytes).then(a.pid.cmp(&b.pid)));
        drop(rt);
        let set: HashSet<u32> = pids.iter().copied().collect();
        let mine: Vec<&job::Listener> = listeners.iter().filter(|l| set.contains(&l.pid)).collect();
        let mut app_ports: Vec<u16> = mine.iter().map(|l| l.port).collect();
        app_ports.sort();
        app_ports.dedup();
        // A port is out of reach of the network when every socket on it is at a loopback address.
        let local_only: Vec<u16> = app_ports
            .iter()
            .copied()
            .filter(|p| {
                !mine
                    .iter()
                    .any(|l| l.port == *p && ports::reachable(l.addr))
            })
            .collect();
        // Who holds each port, and which one is the app's own: the port it is set to.
        let owners: Vec<(u16, u32, String)> = app_ports
            .iter()
            .filter_map(|p| {
                let pid = mine.iter().find(|l| l.port == *p)?.pid;
                Some((*p, pid, job::process_name(pid).unwrap_or_default()))
            })
            .collect();
        let wanted = {
            let spec = m.spec.read().unwrap().clone();
            let env = m.effective_env(&spec).0;
            if keeprun_core::model::wants_auto_port(&env) {
                m.rt.lock().unwrap().auto_port
            } else {
                job::port_of(&env)
            }
        };
        let named: Vec<(u16, &str)> = owners.iter().map(|(p, _, n)| (*p, n.as_str())).collect();
        let main_port = ports::pick_main(wanted, &named);
        let main = main_port.and_then(|mp| named.iter().find(|(p, _)| *p == mp).copied());
        let uses: Vec<PortUse> = owners
            .iter()
            .map(|(port, pid, process)| PortUse {
                port: *port,
                pid: *pid,
                process: process.clone(),
                kind: ports::kind(*port, process, main),
                local_only: local_only.contains(port),
            })
            .collect();
        // An app bound to one network address is reached there; else at the default route's.
        let lan_ip = main_port.filter(|p| !local_only.contains(p)).and_then(|p| {
            mine.iter()
                .filter(|l| l.port == p)
                .map(|l| l.addr)
                .find(|a| ports::usable(*a))
                .or_else(ports::lan_ip)
        });
        Some(Stats {
            cpu_percent,
            memory_bytes: tree.iter().map(|p| p.memory_bytes).sum(),
            processes: pids.len() as u32,
            tree,
            ports: app_ports,
            local_only,
            lan_ip,
            main_port,
            uses,
        })
    }

    fn validate(name: &str, cwd: &std::path::Path, command: &str) -> Result<(), SupError> {
        if slugify(name).is_empty() {
            return Err(SupError::BadRequest(
                "App name needs at least one letter or digit.".into(),
            ));
        }
        if command.trim().is_empty() {
            return Err(SupError::BadRequest(
                "Command is empty. Enter the command that starts the app.".into(),
            ));
        }
        if copies::not_an_app_folder(cwd) {
            return Err(SupError::BadRequest(format!(
                "{} cannot be an app folder: Windows and other programs run from it. Give the app a folder of its own.",
                cwd.display()
            )));
        }
        if !cwd.is_dir() {
            return Err(SupError::BadRequest(format!(
                "Folder {} does not exist{}. Pick an existing folder.",
                cwd.display(),
                if job::runs_as_local_system() {
                    " for the Keeprun service. A drive letter mapped for your own account, \
                     such as a network drive, is not there for the service: use the \
                     \\\\server\\share path or a folder on a local disk"
                } else {
                    ""
                }
            )));
        }
        Ok(())
    }

    pub fn add(&self, new: NewApp) -> Result<AppView, SupError> {
        Self::validate(&new.name, &new.cwd, &new.command)?;
        let tasks = clean_tasks(new.tasks)?;
        let id = slugify(&new.name);
        let spec = AppSpec {
            id: id.clone(),
            name: new.name.trim().into(),
            cwd: new.cwd,
            command: new.command.trim().into(),
            secrets: new
                .secrets
                .into_iter()
                .filter(|k| new.env.contains_key(k))
                .collect(),
            env: new.env,
            tags: clean_tags(new.tags),
            autostart: new.autostart,
            restart: new.restart,
            max_restarts: new.max_restarts,
            tasks,
            disabled: false,
            watch_errors: new.watch_errors,
            env_file: clean_env_file(new.env_file),
            health_check: None,
            health_restart: false,
            before_start: None,
            auto_update: None,
            stop_to_build: false,
            update_task: new
                .update_task
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
            update_self_restart: new.update_self_restart,
            run_as: None,
            project: new.project.filter(|p| *p != Applied::default()),
        };
        if let Some(task) = &spec.update_task {
            if !spec.tasks.iter().any(|t| &t.name == task) {
                return Err(SupError::BadRequest(format!(
                    "The app has no task named \"{task}\" to update it with."
                )));
            }
        }
        {
            let mut apps = self.apps.write().unwrap();
            Self::port_taken(&apps, &id, &Self::spec_env(&spec))?;
            if apps.contains_key(&id) {
                return Err(SupError::Conflict(format!(
                    "An app with id \"{id}\" already exists. Choose another name."
                )));
            }
            self.db.insert_app(&spec).map_err(|e| {
                if format!("{e:#}").contains("UNIQUE") {
                    SupError::Conflict(format!(
                        "An app with id \"{id}\" is saved but could not be read. Remove it first: keeprun remove {id}"
                    ))
                } else {
                    SupError::Internal(e)
                }
            })?;
            self.forget_state(&id);
            apps.insert(id.clone(), self.managed(spec, Locked::new()));
        }
        if let Ok(m) = self.get(&id) {
            self.check_migrations(&m);
            self.check_build(&m);
            self.check_notices(&m, &job::listening_ports());
            // A copy already running from the folder is ended by the first start. Report it
            // now, so the client can say so before it starts the app.
            self.record_copies(std::slice::from_ref(&m));
        }
        self.event(&id, EventKind::Added, "App added");
        tracing::info!(app = %id, "app added");
        self.view(&id)
    }

    pub fn update(&self, id: &str, u: UpdateApp) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        let mut spec = m.spec.read().unwrap().clone();
        let before = spec.clone();
        if let Some(v) = u.name {
            spec.name = v.trim().into();
        }
        if let Some(v) = u.cwd {
            spec.cwd = v;
        }
        if let Some(v) = u.command {
            spec.command = v.trim().into();
        }
        if let Some(v) = u.env {
            spec.env = v;
        }
        if let Some(v) = u.secrets {
            spec.secrets = v;
        }
        spec.secrets.retain(|k| spec.env.contains_key(k));
        if let Some(v) = u.tags {
            spec.tags = clean_tags(v);
        }
        if let Some(v) = u.autostart {
            spec.autostart = v;
        }
        if let Some(v) = u.restart {
            spec.restart = v;
        }
        if let Some(v) = u.max_restarts {
            spec.max_restarts = v;
        }
        if let Some(v) = u.tasks {
            spec.tasks = clean_tasks(v)?;
        }
        if let Some(v) = u.disabled {
            if v && !before.disabled && m.state().is_active() {
                return Err(SupError::Conflict(format!(
                    "App \"{id}\" is running. Stop it before disabling it."
                )));
            }
            spec.disabled = v;
        }
        if let Some(v) = u.watch_errors {
            spec.watch_errors = v;
            if !v {
                m.logs.clear_issue();
            }
        }
        if let Some(v) = u.env_file {
            spec.env_file = clean_env_file(Some(v));
        }
        if let Some(v) = u.health_check {
            let v = v.trim();
            spec.health_check = if v.is_empty() {
                None
            } else {
                // Any port will do: this checks the form, not the app.
                health::target(v, Some(1)).map_err(SupError::BadRequest)?;
                Some(v.to_string())
            };
            if spec.health_check != before.health_check {
                *m.health.lock().unwrap() = None;
                *m.health_restarted.lock().unwrap() = false;
            }
        }
        if let Some(v) = u.health_restart {
            spec.health_restart = v;
        }
        if let Some(v) = u.before_start {
            let v = v.trim();
            spec.before_start = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = u.auto_update {
            let v = v.trim();
            if !v.is_empty() && !valid_auto_update(v) {
                return Err(SupError::BadRequest(format!(
                    "Automatic update \"{v}\" is not valid. Use now, a time of day such as 03:00, or none."
                )));
            }
            spec.auto_update = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = u.stop_to_build {
            spec.stop_to_build = v;
        }
        if let Some(v) = u.update_task {
            let v = v.trim();
            spec.update_task = (!v.is_empty()).then(|| v.to_string());
        }
        if let Some(v) = u.update_self_restart {
            spec.update_self_restart = v;
        }
        if let Some(v) = u.project {
            spec.project = (v != Applied::default()).then_some(v);
        }
        if let Some(v) = u.run_as {
            spec.run_as = keeprun_core::account::parse(&v).map_err(SupError::BadRequest)?;
            if let Some(a) = spec
                .run_as
                .as_ref()
                .filter(|_| spec.run_as != before.run_as)
            {
                crate::runas::verify(a).map_err(|e| SupError::BadRequest(format!("{e:#}")))?;
            }
        }
        if let Some(task) = &spec.update_task {
            if !spec.tasks.iter().any(|t| &t.name == task) {
                return Err(SupError::BadRequest(
                    if before.update_task.as_ref() == Some(task) {
                        format!(
                            "Task \"{task}\" is how this app updates, so it cannot be removed. Turn that off first: keeprun set {id} --update-task none"
                        )
                    } else {
                        format!("App \"{id}\" has no task named \"{task}\" to update it with.")
                    },
                ));
            }
        }
        if let Some(task) = &spec.before_start {
            if !spec.tasks.iter().any(|t| &t.name == task) {
                return Err(SupError::BadRequest(
                    if before.before_start.as_ref() == Some(task) {
                        format!(
                        "Task \"{task}\" runs before every start, so it cannot be removed. Turn that off first: keeprun set {id} --before-start none"
                    )
                    } else {
                        format!("App \"{id}\" has no task named \"{task}\" to run before start.")
                    },
                ));
            }
        }
        Self::validate(&spec.name, &spec.cwd, &spec.command)?;
        let env = Self::spec_env(&spec);
        if job::port_of(&env) != job::port_of(&Self::spec_env(&before)) {
            Self::port_taken(&self.apps.read().unwrap(), id, &env)?;
        }
        // A secret that cannot be read stays as stored until a value is entered for it.
        let locked: Locked = {
            let mut l = m.locked.lock().unwrap().clone();
            l.retain(|k, _| spec.env.get(k).is_some_and(String::is_empty));
            l
        };
        spec.secrets.extend(locked.keys().cloned());
        if spec == before {
            return self.view(id);
        }
        self.db.update_app(&spec, &locked)?;
        *m.locked.lock().unwrap() = locked;
        if spec.cwd != before.cwd {
            // Migrations and builds of the old folder say nothing about the new one.
            let _ = std::fs::remove_file(self.migrations_path(id));
            m.migration_files.lock().unwrap().clear();
            m.logs.clear_migration();
            let _ = std::fs::remove_file(self.built_path(id));
            let _ = std::fs::remove_file(self.deploy_path(id));
            *m.deploy.lock().unwrap() = deploy::Deploy::default();
        }
        let changed = describe_changes(&before, &spec);
        let tasks_changed =
            spec.tasks != before.tasks || spec.cwd != before.cwd || spec.command != before.command;
        *m.spec.write().unwrap() = spec;
        if tasks_changed {
            self.check_build(&m);
        }
        self.check_notices(&m, &job::listening_ports());
        let running = m.state().is_active();
        let note = if running && needs_restart(&before, &m.spec.read().unwrap()) {
            m.rt.lock().unwrap().restart_needed = true;
            " Restart to apply."
        } else {
            ""
        };
        self.event(
            id,
            EventKind::ConfigChanged,
            format!("Changed {changed}.{note}"),
        );
        self.view(id)
    }

    /// What an app of this name knew about its folder says nothing about a new one.
    fn forget_state(&self, id: &str) {
        for p in [
            self.migrations_path(id),
            self.built_path(id),
            self.deploy_path(id),
            self.fingerprint_path(id),
            self.auto_port_path(id),
        ] {
            let _ = std::fs::remove_file(p);
        }
    }

    pub fn remove(&self, id: &str) -> Result<(), SupError> {
        let m = match self.get(id) {
            Ok(m) => m,
            // Saved but not readable, so not in the list: it can still be removed.
            Err(_) if self.db.app_exists(id)? => {
                self.db.delete_app(id)?;
                let _ = self.db.load_apps();
                tracing::info!(app = %id, "app that could not be read removed");
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if m.updating() {
            return Err(SupError::Conflict(format!(
                "\"{id}\" is being updated. Wait for the update to end before removing the app."
            )));
        }
        if m.state().is_active() {
            return Err(SupError::Conflict(format!(
                "App \"{id}\" is running. Stop it before removing it."
            )));
        }
        if m.task.lock().unwrap().job.is_some() {
            return Err(SupError::Conflict(format!(
                "A task is running for \"{id}\". Wait for it or stop it before removing the app."
            )));
        }
        self.db.delete_app(id)?;
        self.apps.write().unwrap().remove(id);
        self.forget_state(id);
        tracing::info!(app = %id, "app removed");
        Ok(())
    }

    pub fn events(&self, id: Option<&str>, limit: u32) -> Result<Vec<Event>, SupError> {
        if let Some(id) = id {
            self.get(id)?;
        }
        Ok(self.db.events(id, limit.clamp(1, 1000))?)
    }

    /// Errors the app printed in this run, and a prompt a coding agent can work from.
    pub fn issue(&self, id: &str) -> Result<IssueReport, SupError> {
        let view = self.view(id)?;
        let events = if view.issue.is_some() {
            self.events(Some(id), 10)?
        } else {
            vec![]
        };
        Ok(IssueReport {
            prompt: issue::agent_prompt(&view, &events, job::runs_as_local_system()),
            port_prompt: ports::fix_prompt(&view),
            issue: view.issue,
        })
    }

    /// Forget the current issue. A new error starts a new one.
    pub fn clear_issue(&self, id: &str) -> Result<AppView, SupError> {
        self.get(id)?.logs.clear_issue();
        self.view(id)
    }

    pub fn recent_logs(&self, id: &str, tail: usize) -> Result<Vec<LogLine>, SupError> {
        Ok(self.get(id)?.logs.recent(tail))
    }

    pub fn previous_logs(&self, id: &str, tail: usize) -> Result<Vec<LogLine>, SupError> {
        Ok(self.get(id)?.logs.previous(tail))
    }

    pub fn subscribe_logs(
        &self,
        id: &str,
    ) -> Result<(Vec<LogLine>, broadcast::Receiver<LogLine>), SupError> {
        let m = self.get(id)?;
        // Subscribe first so no line falls between the snapshot and the live stream.
        let rx = m.logs.subscribe();
        Ok((m.logs.recent(LOG_BUFFER_LINES), rx))
    }

    /// User start. Clears a Failed state and the restart counter.
    pub fn start(self: &Arc<Self>, id: &str) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        self.refuse_when_closing()?;
        if m.spec.read().unwrap().disabled {
            return Err(SupError::Conflict(format!(
                "App \"{id}\" is disabled. Enable it before starting it."
            )));
        }
        if let Some(msg) = m.locked_error() {
            return Err(SupError::Conflict(msg));
        }
        if m.deploy.lock().unwrap().holds {
            return Err(SupError::Conflict(format!(
                "\"{id}\" is stopped while it builds. It starts again when its update ends."
            )));
        }
        let Some(generation) = Self::begin(&m, None, true, None) else {
            let s = m.state().to_string().to_lowercase();
            return Err(SupError::Conflict(format!("App \"{id}\" is already {s}.")));
        };
        self.launch(&m, generation, Trigger::User)?;
        // A stop may have won the race while the process was being created.
        if m.state().is_active() {
            self.db.set_desired_running(id, true)?;
        }
        self.view(id)
    }

    fn refuse_when_closing(&self) -> Result<(), SupError> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(SupError::Conflict("The Keeprun agent is stopping.".into()));
        }
        Ok(())
    }

    /// Two apps set to the same port would fight over it. Refuse when saving, not at 3 AM.
    fn port_taken(
        apps: &BTreeMap<String, Arc<Managed>>,
        id: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<(), SupError> {
        let Some(port) = job::port_of(env) else {
            return Ok(());
        };
        if let Some((lo, hi)) = job::reserved_range(port) {
            return Err(SupError::BadRequest(reserved_port_message(port, lo, hi)));
        }
        for (other, m) in apps.iter().filter(|(k, _)| k.as_str() != id) {
            let spec = m.spec.read().unwrap().clone();
            if job::port_of(&m.effective_env(&spec).0) == Some(port) {
                return Err(SupError::Conflict(format!(
                    "Port {port} is already set for app \"{other}\". Choose another port."
                )));
            }
        }
        Ok(())
    }

    /// Env of an app that is not managed yet, uncached: the env file under the app variables.
    fn spec_env(spec: &AppSpec) -> EnvVars {
        let mut env = spec
            .env_file
            .as_deref()
            .and_then(|f| read_env_file(&spec.cwd, f).ok())
            .unwrap_or_default();
        env.extend(spec.env.clone());
        env
    }

    /// Ports the other apps are set to or were given for `PORT=auto`, so a new automatic
    /// port never collides with one that is about to start.
    fn other_ports(&self, id: &str) -> Vec<u16> {
        let apps = self.apps.read().unwrap();
        apps.iter()
            .filter(|(k, _)| k.as_str() != id)
            .filter_map(|(_, m)| {
                let spec = m.spec.read().unwrap().clone();
                job::port_of(&m.effective_env(&spec).0).or_else(|| m.rt.lock().unwrap().auto_port)
            })
            .collect()
    }

    /// A free port for a server a coding agent starts itself, held for a few minutes so no
    /// other caller, and no `PORT=auto` app, gets it meanwhile. Ports other apps are set to
    /// are skipped as well: they are taken as soon as those apps start.
    pub fn free_port(&self, req: FreePortRequest) -> Result<FreePort, SupError> {
        let hold = Duration::from_secs(keeprun_core::model::PORT_HOLD_SECS);
        self.holds
            .take(req.label.as_deref(), hold, |held| {
                let mut avoid = self.other_ports("");
                avoid.extend_from_slice(held);
                job::free_port(req.prefer.filter(|p| *p != 0), &avoid)
            })
            .map_err(SupError::Conflict)
    }

    /// Every process listening on a TCP port, with the Keeprun app whose process tree holds
    /// it, and the ports held for coding agents. `only` keeps one port.
    pub fn ports(&self, only: Option<u16>) -> PortsReport {
        // Process id -> (app id, app folder), for apps and their tasks.
        let mut owners: HashMap<u32, (String, PathBuf)> = HashMap::new();
        for (id, m) in self.apps.read().unwrap().iter() {
            let cwd = m.spec.read().unwrap().cwd.clone();
            let jobs = [
                m.rt.lock().unwrap().job.clone(),
                m.task.lock().unwrap().job.clone(),
            ];
            for job in jobs.into_iter().flatten() {
                for pid in job.process_ids() {
                    owners.insert(pid, (id.clone(), cwd.clone()));
                }
            }
        }
        let mut listening: Vec<PortHolder> = vec![];
        for l in job::listeners() {
            if only.is_some_and(|p| p != l.port) {
                continue;
            }
            let addr = l.addr.to_string();
            if let Some(h) = listening
                .iter_mut()
                .find(|h| h.port == l.port && h.pid == l.pid)
            {
                if !h.addresses.contains(&addr) {
                    h.addresses.push(addr);
                }
                h.local_only &= l.addr.is_loopback();
                continue;
            }
            let owner = owners.get(&l.pid);
            listening.push(PortHolder {
                port: l.port,
                pid: l.pid,
                process: match l.pid {
                    0 => String::new(),
                    4 => "System".into(),
                    pid => job::process_name(pid).unwrap_or_default(),
                },
                addresses: vec![addr],
                local_only: l.addr.is_loopback(),
                app: owner.map(|(id, _)| id.clone()),
                folder: owner.map(|(_, cwd)| cwd.clone()),
            });
        }
        listening.sort_by_key(|h| (h.port, h.pid));
        let mut held = self.holds.list();
        held.retain(|h| only.is_none_or(|p| p == h.port));
        PortsReport {
            listening,
            held,
            reserved: only.and_then(job::reserved_range),
        }
    }

    fn auto_port_path(&self, id: &str) -> PathBuf {
        self.settings.logs_dir().join(id).join("auto-port")
    }

    /// Port given in the app env as PORT, if Windows reserves it or another process already
    /// listens on it. Checked before the start, so the app does not crash and restart over a
    /// port it can never get.
    fn port_conflict(env: &EnvVars) -> Option<String> {
        let port = job::port_of(env)?;
        if let Some((lo, hi)) = job::reserved_range(port) {
            return Some(reserved_port_message(port, lo, hi));
        }
        let (pid, _) = job::listening_ports()
            .into_iter()
            .find(|(_, p)| *p == port)?;
        let name = job::process_name(pid).unwrap_or_else(|| "another process".into());
        Some(format!(
            "Port {port} is in use by {name} (PID {pid}). Stop it or choose another port."
        ))
    }

    /// Claim a new run in one critical section, so two starts, or a start and a stop, cannot
    /// interleave. `expect` is the generation a restart timer was armed with: the run is only
    /// claimed when the app is still waiting on that timer. Without it, the app must be idle.
    /// `why` says what started a run the user did not, as the first line of its output.
    fn begin(
        m: &Managed,
        expect: Option<u64>,
        reset_restarts: bool,
        why: Option<String>,
    ) -> Option<u64> {
        let mut rt = m.rt.lock().unwrap();
        match expect {
            Some(g) if rt.generation != g || rt.state != Some(AppState::Restarting) => return None,
            None if rt.state.is_some_and(|s| s.is_active()) => return None,
            _ => {}
        }
        rt.generation += 1;
        rt.state = Some(AppState::Starting);
        rt.failure = None;
        rt.restart_needed = false;
        rt.exit_code = None;
        rt.next_restart_at = None;
        m.logs.new_run();
        if let Some(why) = why {
            m.logs.push(Stream::System, why);
        }
        if reset_restarts {
            rt.boot = false;
            rt.boot_told = false;
        }
        if reset_restarts && rt.restarts > 0 {
            let n = rt.restarts;
            rt.restarts = 0;
            m.logs.push(
                Stream::System,
                format!("Started by hand: the restart count ({n} in a row) starts over."),
            );
        }
        Some(rt.generation)
    }

    fn spawn_run(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        generation: u64,
        trigger: Trigger,
    ) -> Result<(), SupError> {
        let spec = m.spec.read().unwrap().clone();
        let id = spec.id.clone();
        if self.closing.load(Ordering::SeqCst) {
            let mut rt = m.rt.lock().unwrap();
            if rt.generation == generation {
                rt.state = Some(AppState::Stopped);
            }
            return Ok(());
        }
        // A new run is judged on its own ports and output, not on the last run's.
        m.rt.lock().unwrap().mismatch_since = None;
        m.logs.phase.lock().unwrap().clear();

        let (mut env, file) = m.effective_env(&spec);
        // A missing or broken env file is reported but does not stop the app from starting:
        // keeping it up comes first, and the status shows the error.
        if let Some(Err(e)) = &file {
            m.logs
                .push(Stream::System, format!("Env file not loaded: {e}"));
        }
        m.rt.lock().unwrap().env_file_loaded = file.and_then(Result::ok);
        if job::runs_as_local_system() {
            if let Some(group) = crate::acl::writable_by_everyone(&spec.cwd) {
                m.logs.push(
                    Stream::System,
                    format!(
                        "Warning: {}",
                        crate::preflight::folder_open(group, &spec.cwd, spec.run_as.as_deref())
                    ),
                );
            }
        }
        // A copy started outside Keeprun would hold the port and print errors nobody sees here.
        self.end_copies(std::slice::from_ref(m), false);
        // PORT=auto: a free port, the same as last time when it is still free.
        let mut refused = None;
        if keeprun_core::model::wants_auto_port(&env) {
            let prefer = m.rt.lock().unwrap().auto_port;
            // Ports held for coding agents are about to be taken too. The port is picked and
            // recorded with the holds locked, so `free_port` never hands out the same one.
            let picked = self.holds.with_held(|held| {
                let mut avoid = self.other_ports(&id);
                avoid.extend_from_slice(held);
                let port = job::free_port(prefer, &avoid);
                if port.is_some() {
                    m.rt.lock().unwrap().auto_port = port;
                }
                port
            });
            match picked {
                Some(port) => {
                    if let Some(k) = env.keys().find(|k| k.eq_ignore_ascii_case("PORT")).cloned() {
                        env.insert(k, port.to_string());
                    }
                    if let Err(e) = std::fs::write(self.auto_port_path(&id), port.to_string()) {
                        tracing::warn!(app = %id, "cannot save auto port: {e}");
                    }
                    m.logs.push(
                        Stream::System,
                        format!("PORT is auto: using free port {port}"),
                    );
                }
                None => refused = Some("No free port found for PORT=auto.".to_string()),
            }
        }
        let started = refused.or_else(|| Self::port_conflict(&env)).map_or_else(
            || job::spawn_in_job(&spec.cwd, &spec.command, &env, spec.run_as.as_deref()),
            |msg| Err(anyhow!(msg)),
        );
        let (mut child, job, stopper) = match started {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("{e:#}");
                if trigger == Trigger::User {
                    self.failed(m, EventKind::StartFailed, format!("Start failed: {msg}"));
                    let mut rt = m.rt.lock().unwrap();
                    if rt.generation == generation && rt.state == Some(AppState::Starting) {
                        rt.state = Some(AppState::Failed);
                        rt.failure = Some(msg.clone());
                    } else if rt.generation == generation && rt.state == Some(AppState::Stopping) {
                        rt.state = Some(AppState::Stopped);
                    }
                    return Err(SupError::BadRequest(msg));
                }
                // Boot and restarts keep trying, e.g. a network drive that mounts late.
                m.logs.push(Stream::System, format!("Start failed: {msg}"));
                self.event(&id, EventKind::StartFailed, msg);
                self.after_exit(m, generation, None, Duration::ZERO);
                return Ok(());
            }
        };

        // A run the user starts begins clean: errors from the previous one may already be
        // fixed. An automatic restart keeps them until its own output says otherwise, so the
        // reason the last run failed still shows while the next attempt runs.
        if trigger == Trigger::Restart {
            m.logs.issue.lock().unwrap().carry_over();
        } else {
            m.logs.clear_issue();
        }
        m.logs.clear_migration();
        *m.health.lock().unwrap() = None;
        m.logs.push(
            Stream::System,
            format!(
                "Started: {} (in {}{})",
                spec.command,
                spec.cwd.display(),
                spec.run_as
                    .as_ref()
                    .map(|a| format!(", as {a}"))
                    .unwrap_or_default()
            ),
        );
        let pid = child.id();
        let (restarts, run) = {
            let mut rt = m.rt.lock().unwrap();
            if rt.generation != generation || rt.state != Some(AppState::Starting) {
                // A stop arrived while the process was being created. End it right away.
                if rt.generation == generation && rt.state == Some(AppState::Stopping) {
                    rt.state = Some(AppState::Stopped);
                }
                drop(rt);
                let _ = child.start_kill();
                job.terminate(1);
                m.logs
                    .push(Stream::System, "Stopped before start finished".into());
                return Ok(());
            }
            rt.state = Some(AppState::Running);
            rt.pid = pid;
            rt.started_at = Some(now_ms());
            rt.started_instant = Some(Instant::now());
            rt.job = Some(Arc::new(job));
            rt.stopper = stopper;
            rt.cpu_sample = None;
            rt.cpu_percent = 0.0;
            rt.proc_cpu.clear();
            rt.run += 1;
            (rt.restarts, rt.run)
        };
        let pid_s = pid.map(|p| format!(" (PID {p})")).unwrap_or_default();
        match trigger {
            Trigger::User => self.event(&id, EventKind::Started, format!("Started{pid_s}")),
            Trigger::Boot => self.event(
                &id,
                EventKind::Started,
                format!("Started with the agent{pid_s}"),
            ),
            Trigger::Restart => self.event(
                &id,
                EventKind::Restarted,
                if restarts > 0 {
                    format!("Restarted after exit, attempt {restarts}{pid_s}")
                } else {
                    format!("Restarted{pid_s}")
                },
            ),
        }
        tracing::info!(app = %id, pid = ?pid, "started");

        if let Some(out) = child.stdout.take() {
            tokio::spawn(pump(out, m.clone(), Stream::Stdout, Some(run)));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(pump(err, m.clone(), Stream::Stderr, Some(run)));
        }
        let sup = self.clone();
        let m2 = m.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            let code = status.as_ref().ok().and_then(|s| s.code());
            // Under `npm start` the shell ends at once on Ctrl+Break while the server behind it
            // still closes its connections. The stop waits for the whole tree, within its limit:
            // `stop_inner` ends what is left after that.
            loop {
                let job = {
                    let rt = m2.rt.lock().unwrap();
                    if rt.generation != generation || rt.state != Some(AppState::Stopping) {
                        break;
                    }
                    rt.job.clone()
                };
                if job.is_none_or(|j| j.process_ids().is_empty()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let ran = m2
                .rt
                .lock()
                .unwrap()
                .started_instant
                .map(|t| t.elapsed())
                .unwrap_or_default();
            sup.after_exit(&m2, generation, code, ran);
        });
        Ok(())
    }

    /// Decide what happens after a run ends: Stopped, Exited, Restarting or Failed.
    fn after_exit(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        generation: u64,
        code: Option<i32>,
        ran: Duration,
    ) {
        let spec = m.spec.read().unwrap().clone();
        let mut rt = m.rt.lock().unwrap();
        if rt.generation != generation {
            return;
        }
        // Dropping the job closes it and kills any process left in the tree.
        rt.job = None;
        rt.stopper = None;
        rt.pid = None;
        rt.exit_code = code;
        let code_s = code
            .map(|c| format!("code {c}"))
            .unwrap_or_else(|| "no exit code".into());

        if rt.state == Some(AppState::Stopping) {
            rt.state = Some(AppState::Stopped);
            let by = rt.stopped_by.take();
            drop(rt);
            m.logs.push(Stream::System, format!("Stopped ({code_s})"));
            self.event_by(&spec.id, EventKind::Stopped, "Stopped", by);
            return;
        }

        // A run that lasted counts as a success for the restart limit, even if it then
        // failed: the limit is for crash loops. Say so, or "attempt 1" twice reads as a bug.
        let count_reset = ran >= STABLE_RUN && rt.restarts > 0;
        if ran >= STABLE_RUN {
            rt.restarts = 0;
            rt.boot = false;
        }
        let failed = code != Some(0);
        let restart = match spec.restart {
            RestartPolicy::Never => false,
            RestartPolicy::OnFailure => failed,
            RestartPolicy::Always => true,
        };
        if !restart {
            rt.state = Some(AppState::Exited);
            drop(rt);
            m.logs.push(Stream::System, format!("Exited with {code_s}"));
            let kind = if failed {
                EventKind::Crashed
            } else {
                EventKind::Exited
            };
            self.event(&spec.id, kind, format!("Exited with {code_s}"));
            return;
        }
        if rt.boot {
            drop(rt);
            self.retry_boot(m, generation, format!("Exited with {code_s}."));
            return;
        }
        if spec.max_restarts > 0 && rt.restarts >= spec.max_restarts {
            rt.state = Some(AppState::Failed);
            drop(rt);
            let msg = format!("Exited with {code_s}. Gave up after {} restarts in a row. Check the logs, then Start.", spec.max_restarts);
            self.failed(m, EventKind::Failed, msg);
            return;
        }
        rt.restarts += 1;
        let n = rt.restarts;
        let delay = backoff(n);
        rt.state = Some(AppState::Restarting);
        rt.next_restart_at = Some(now_ms() + delay.as_millis() as u64);
        drop(rt);
        let of = if spec.max_restarts > 0 {
            format!(" of {}", spec.max_restarts)
        } else {
            String::new()
        };
        let reset = if count_reset {
            format!(
                " The count starts over: this run lasted {}, longer than {}s.",
                human_duration(ran),
                STABLE_RUN.as_secs()
            )
        } else {
            String::new()
        };
        let msg = format!(
            "Exited with {code_s}. Restarting in {}s (attempt {n}{of}).{reset}",
            delay.as_secs()
        );
        m.logs.push(Stream::System, msg.clone());
        self.event(
            &spec.id,
            if failed {
                EventKind::Crashed
            } else {
                EventKind::Exited
            },
            msg,
        );

        let why = format!("Restarted: the last run exited with {code_s} (attempt {n}{of}).");
        self.start_later(m, generation, delay, why);
    }

    /// Start again after `delay`, unless something else happened to the app by then.
    fn start_later(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        generation: u64,
        delay: Duration,
        why: String,
    ) {
        let sup = self.clone();
        let m = m.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(next) = Self::begin(&m, Some(generation), false, Some(why)) {
                // A task before start that failed runs again: without it the app would start
                // on a database that was never migrated. One that succeeded does not.
                let trigger = if m.rt.lock().unwrap().owes_prestart {
                    Trigger::Boot
                } else {
                    Trigger::Restart
                };
                let _ = sup.launch(&m, next, trigger);
            }
        });
    }

    /// The app did not come up after the agent started. Keep trying, at least once a minute,
    /// until it does: after a reboot nobody may be there to press Start once the database it
    /// waits for is up. Said once, not on every try.
    fn retry_boot(self: &Arc<Self>, m: &Arc<Managed>, generation: u64, how: String) {
        let max = match m.spec.read().unwrap().max_restarts {
            0 => BOOT_TRIES,
            n => n,
        };
        let (delay, tell) = {
            let mut rt = m.rt.lock().unwrap();
            if rt.generation != generation {
                return;
            }
            rt.restarts += 1;
            let delay = backoff(rt.restarts);
            rt.state = Some(AppState::Restarting);
            rt.next_restart_at = Some(now_ms() + delay.as_millis() as u64);
            let mut tell = false;
            if rt.restarts > max {
                tell = !std::mem::replace(&mut rt.boot_told, true);
                rt.failure = Some(format!(
                    "{how} The app has not come up since the agent started. Keeprun tries again every minute."
                ));
            }
            (delay, tell.then(|| rt.failure.clone()).flatten())
        };
        match tell {
            Some(msg) => self.failed(m, EventKind::Failed, msg),
            None => m.logs.push(
                Stream::System,
                format!("{how} Trying again in {}s.", delay.as_secs()),
            ),
        }
        let why = format!("Tried again after the agent started. Last time: {how}");
        self.start_later(m, generation, delay, why);
    }

    /// User stop. The app stays stopped across agent restarts.
    pub async fn stop(self: &Arc<Self>, id: &str) -> Result<AppView, SupError> {
        self.db.set_desired_running(id, false).ok();
        self.stop_inner(id).await?;
        self.view(id)
    }

    async fn stop_inner(&self, id: &str) -> Result<(), SupError> {
        let m = self.get(id)?;
        let (pid, job, stopper, generation) = {
            let mut rt = m.rt.lock().unwrap();
            match rt.state {
                Some(AppState::Starting) if rt.prestart => {
                    // The before-start task runs and there is no process yet: end the task.
                    rt.generation += 1;
                    rt.state = Some(AppState::Stopped);
                    rt.prestart = false;
                    drop(rt);
                    let mut slot = m.task.lock().unwrap();
                    if let Some(job) = slot.job.clone() {
                        slot.stop_requested = true;
                        job.terminate(1);
                    }
                    drop(slot);
                    m.logs.push(
                        Stream::System,
                        "Stopped before start. The before-start task was ended.".into(),
                    );
                    self.event(id, EventKind::Stopped, "Stopped before start");
                    return Ok(());
                }
                Some(AppState::Running | AppState::Starting) => {}
                Some(AppState::Stopping) => {
                    return Err(SupError::Conflict(format!(
                        "App \"{id}\" is already stopping."
                    )))
                }
                Some(AppState::Restarting) => {
                    // Cancel the pending restart.
                    rt.generation += 1;
                    rt.state = Some(AppState::Stopped);
                    rt.next_restart_at = None;
                    drop(rt);
                    self.event(
                        id,
                        EventKind::Stopped,
                        "Stopped. Pending restart cancelled.",
                    );
                    return Ok(());
                }
                Some(AppState::Failed | AppState::Exited) => {
                    rt.state = Some(AppState::Stopped);
                    return Ok(());
                }
                _ => return Ok(()),
            }
            rt.state = Some(AppState::Stopping);
            rt.stopped_by = crate::api::caller();
            (rt.pid, rt.job.clone(), rt.stopper.take(), rt.generation)
        };
        let timeout = Duration::from_millis(self.settings.stop_timeout_ms);
        m.logs.push(Stream::System, "Stopping (Ctrl+Break)".into());

        let sent = match stopper {
            // The helper that started the app sends the Ctrl+Break.
            Some(s) => {
                drop(s);
                true
            }
            None => pid.map(job::send_ctrl_break).unwrap_or(false),
        };
        if !sent || !wait_until_done(&m, generation, timeout).await {
            m.logs.push(
                Stream::System,
                "Did not stop in time. Ending the process tree.".into(),
            );
            if let Some(job) = &job {
                job.terminate(1);
            }
            if !wait_until_done(&m, generation, Duration::from_secs(5)).await {
                return Err(SupError::Internal(anyhow!(
                    "App \"{id}\" did not stop after its process tree was ended."
                )));
            }
        }
        Ok(())
    }

    /// Run a saved task or a one-off command in the app folder with the app environment.
    /// Returns once the process has started. Output goes to the app log, marked as task output.
    /// With `restart`, the app restarts once the task succeeds, or starts if it ended or failed.
    pub fn run_task(self: &Arc<Self>, id: &str, req: RunTask) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        if m.updating() {
            return Err(SupError::Conflict(format!(
                "\"{id}\" is being updated. Wait for the update to end, then run the task."
            )));
        }
        self.start_task(&m, id, req)?;
        self.view(id)
    }

    /// Start a task. Returns its sequence number, to wait for its end with `task_end`.
    fn start_task(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        id: &str,
        req: RunTask,
    ) -> Result<u64, SupError> {
        self.refuse_when_closing()?;
        if let Some(msg) = m.locked_error() {
            return Err(SupError::Conflict(msg));
        }
        let spec = m.spec.read().unwrap().clone();
        let restart = req.restart;
        let start = req.start;
        let (name, command) = match (req.name, req.command) {
            (Some(n), None) => {
                let t = spec.tasks.iter().find(|t| t.name == n).ok_or_else(|| {
                    SupError::NotFound(format!(
                        "App \"{id}\" has no task named \"{n}\". Run `keeprun tasks {id}` to see them."
                    ))
                })?;
                (Some(n), t.command.clone())
            }
            (None, Some(c)) if !c.trim().is_empty() => (None, c.trim().to_string()),
            _ => {
                return Err(SupError::BadRequest(
                    "Give either a task name or a command.".into(),
                ))
            }
        };
        let label = name.clone().unwrap_or_else(|| command.clone());

        let seq = {
            let mut slot = m.task.lock().unwrap();
            if let Some(r) = slot.run.as_ref().filter(|r| r.running) {
                return Err(SupError::Conflict(format!(
                    "A task is already running for \"{id}\": {}. Wait for it or stop it.",
                    r.name.as_deref().unwrap_or(&r.command)
                )));
            }
            slot.seq += 1;
            slot.stop_requested = false;
            slot.stopped_by = None;
            slot.run = Some(TaskRun {
                name: name.clone(),
                command: command.clone(),
                running: true,
                started_at: now_ms(),
                finished_at: None,
                exit_code: None,
            });
            slot.seq
        };

        m.logs.new_task();
        let (env, file) = m.effective_env(&spec);
        let env_error = file.and_then(Result::err);
        // As the same account as the app: it may be able to change what the task runs, and
        // would otherwise get LocalSystem's rights that way.
        let spawned = job::spawn_in_job(&spec.cwd, &command, &env, spec.run_as.as_deref());
        let (mut child, job, stopper) = match spawned {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("{e:#}");
                if let Some(r) = m.task.lock().unwrap().run.as_mut() {
                    r.running = false;
                    r.finished_at = Some(now_ms());
                }
                m.logs.push_line(
                    Stream::System,
                    format!("Task did not start: {msg}"),
                    true,
                    false,
                );
                self.event(
                    id,
                    EventKind::TaskFailed,
                    format!("Task {label} did not start: {msg}"),
                );
                return Err(SupError::BadRequest(msg));
            }
        };
        m.task.lock().unwrap().job = Some(Arc::new(job));
        m.logs.push_line(
            Stream::System,
            format!("Task started: {command}"),
            true,
            false,
        );
        // The task runs without the file's variables: say so where its output shows.
        if let Some(e) = env_error {
            m.logs.push_line(
                Stream::System,
                format!("Env file not loaded: {e}"),
                true,
                false,
            );
        }
        self.event(id, EventKind::TaskStarted, format!("Task {label} started"));
        tracing::info!(app = %id, task = %label, "task started");

        let mut pumps = vec![];
        if let Some(out) = child.stdout.take() {
            pumps.push(tokio::spawn(pump(out, m.clone(), Stream::Stdout, None)));
        }
        if let Some(err) = child.stderr.take() {
            pumps.push(tokio::spawn(pump(err, m.clone(), Stream::Stderr, None)));
        }
        let sup = self.clone();
        let m2 = m.clone();
        let id2 = id.to_string();
        tokio::spawn(async move {
            let code = child.wait().await.ok().and_then(|s| s.code());
            // Held until here: without it the task would be asked to stop.
            drop(stopper);
            // Ending the job closes pipes held by leftover child processes, so the output
            // is complete before the finish line. Clients use that line as the end marker.
            let job = m2.task.lock().unwrap().job.clone();
            if let Some(job) = job {
                job.terminate(1);
            }
            let flush = futures_util::future::join_all(pumps);
            let _ = tokio::time::timeout(Duration::from_secs(2), flush).await;
            let (stopped, by) = {
                let mut slot = m2.task.lock().unwrap();
                if slot.seq != seq {
                    return;
                }
                // Dropping the job ends any process the task left behind.
                slot.job = None;
                if let Some(r) = slot.run.as_mut() {
                    r.running = false;
                    r.finished_at = Some(now_ms());
                    r.exit_code = code;
                }
                (slot.stop_requested, slot.stopped_by.take())
            };
            let code_s = code.map_or_else(|| "no exit code".into(), |c| format!("exit code {c}"));
            let (kind, msg, line) = if stopped {
                (
                    EventKind::TaskFailed,
                    format!("Task {label} stopped"),
                    "Task stopped".to_string(),
                )
            } else if code == Some(0) {
                (
                    EventKind::TaskFinished,
                    format!("Task {label} finished"),
                    "Task finished with exit code 0".to_string(),
                )
            } else {
                (
                    EventKind::TaskFailed,
                    format!("Task {label} failed with {code_s}"),
                    format!("Task failed with {code_s}"),
                )
            };
            // Before the finish line, which clients take as the end of the output.
            if !stopped && code != Some(0) && job::runs_as_local_system() {
                m2.logs.push_line(
                    Stream::System,
                    format!("Note: {}", task_account_note(spec.run_as.as_deref())),
                    true,
                    false,
                );
            }
            m2.logs.push_line(Stream::System, line, true, false);
            sup.event_by(&id2, kind, msg, if stopped { by } else { None });
            if stopped || code != Some(0) {
                return;
            }
            let spec = m2.spec.read().unwrap().clone();
            if update::migrate_step(&spec).is_some_and(|t| Some(&t.name) == name.as_ref()) {
                sup.accept_migrations(&m2);
            }
            let is = |t: Option<&TaskSpec>| t.is_some_and(|t| Some(&t.name) == name.as_ref());
            if is(update::code_task(&spec)) {
                sup.accept_build(&m2);
            }
            // With no migrate task, applying migrations is the update command's work. With one,
            // only that task says they are applied.
            if is(update::update_task(&spec)) && update::migrate_step(&spec).is_none() {
                sup.accept_migrations(&m2);
            }
            if restart || start {
                let state = m2.state();
                let result = if state.is_active() {
                    if !restart {
                        return;
                    }
                    m2.logs.push(
                        Stream::System,
                        format!("Task {label} succeeded. Restarting."),
                    );
                    sup.restart(&id2).await.map(|_| ())
                } else if start || matches!(state, AppState::Failed | AppState::Exited) {
                    m2.logs
                        .push(Stream::System, format!("Task {label} succeeded. Starting."));
                    sup.start(&id2).map(|_| ())
                } else {
                    Ok(())
                };
                if let Err(e) = result {
                    m2.logs.push(
                        Stream::System,
                        format!("Restart after the task failed: {e}"),
                    );
                }
            }
        });
        Ok(seq)
    }

    /// Wait for task `seq` to end. Returns its exit code, or None when it was stopped, did not
    /// report one, or a newer task replaced it.
    async fn task_end(m: &Managed, seq: u64) -> Option<i32> {
        loop {
            {
                let slot = m.task.lock().unwrap();
                if slot.seq != seq {
                    return None;
                }
                if let Some(r) = slot.run.as_ref().filter(|r| !r.running) {
                    return if slot.stop_requested {
                        None
                    } else {
                        r.exit_code
                    };
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Start a claimed run: right away, or once the before-start task succeeds. Restarts after
    /// a crash skip that task, so a crash loop never runs a migration again and again.
    fn launch(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        generation: u64,
        trigger: Trigger,
    ) -> Result<(), SupError> {
        let spec = m.spec.read().unwrap().clone();
        let Some(task) = spec
            .before_start
            .clone()
            .filter(|_| trigger != Trigger::Restart)
        else {
            return self.spawn_run(m, generation, trigger);
        };
        {
            let mut rt = m.rt.lock().unwrap();
            rt.prestart = true;
            rt.owes_prestart = true;
        }
        m.logs
            .push(Stream::System, format!("Running task {task} before start"));
        let req = RunTask {
            name: Some(task.clone()),
            command: None,
            restart: false,
            start: false,
        };
        let seq = match self.start_task(m, &spec.id, req) {
            Ok(seq) => seq,
            Err(e) => {
                let msg = format!(
                    "Not started: task {task}, which runs before start, did not start: {e}"
                );
                self.prestart_failed(m, generation, &msg, trigger == Trigger::Boot);
                return if trigger == Trigger::User {
                    Err(SupError::Conflict(msg))
                } else {
                    Ok(())
                };
            }
        };
        let sup = self.clone();
        let m = m.clone();
        tokio::spawn(async move {
            let code = Self::task_end(&m, seq).await;
            {
                let mut rt = m.rt.lock().unwrap();
                // A stop during the task ends the start.
                if rt.generation != generation || rt.state != Some(AppState::Starting) {
                    return;
                }
                rt.prestart = false;
                rt.owes_prestart = code != Some(0);
            }
            if code == Some(0) {
                let _ = sup.spawn_run(&m, generation, trigger);
            } else {
                let how = code.map_or_else(
                    || "was stopped".to_string(),
                    |c| format!("failed with exit code {c}"),
                );
                let msg = format!("Not started: task {task}, which runs before start, {how}.");
                // Stopped by hand: the user does not want it to run now.
                let again = trigger == Trigger::Boot && code.is_some();
                sup.prestart_failed(&m, generation, &msg, again);
            }
        });
        Ok(())
    }

    fn prestart_failed(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        generation: u64,
        msg: &str,
        again: bool,
    ) {
        if again && m.spec.read().unwrap().restart != RestartPolicy::Never {
            m.rt.lock().unwrap().prestart = false;
            self.retry_boot(m, generation, msg.to_string());
            return;
        }
        {
            let mut rt = m.rt.lock().unwrap();
            if rt.generation != generation {
                return;
            }
            rt.prestart = false;
            if rt.state == Some(AppState::Starting) {
                rt.state = Some(AppState::Failed);
                rt.failure = Some(msg.to_string());
            }
        }
        self.failed(m, EventKind::StartFailed, msg.to_string());
    }

    fn migrations_path(&self, id: &str) -> PathBuf {
        self.settings.logs_dir().join(id).join("migrations.json")
    }

    /// Compare the app's migration files with the ones known at the last successful migrate
    /// run. The first check only records them: Keeprun cannot know what ran before it.
    fn check_migrations(&self, m: &Managed) {
        let (id, cwd) = {
            let spec = m.spec.read().unwrap();
            (spec.id.clone(), spec.cwd.clone())
        };
        let now = migrate::files(&cwd);
        let path = self.migrations_path(&id);
        let known: Option<Vec<String>> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let record = |files: &[String]| {
            if let Ok(json) = serde_json::to_string(files) {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&path, json);
            }
        };
        let mut added = match known {
            Some(k) => migrate::added(&k, &now),
            None => {
                record(&now);
                vec![]
            }
        };
        if !added.is_empty() && Self::ran_on_migrations(m, &cwd, &added) {
            record(&now);
            m.logs.push(
                Stream::System,
                format!(
                    "New migrations count as applied: the app has run on them for a minute with \
                     no database error, so it applies them itself ({}).",
                    added.join(", ")
                ),
            );
            added.clear();
        }
        *m.migration_files.lock().unwrap() = added;
    }

    /// An app without a migrate task that has run for a minute since the `added` files
    /// appeared, with no output saying the schema is behind, applies its migrations itself,
    /// like a Drizzle or Prisma app that migrates on start. Its files need no notice. An app
    /// that does not would print a schema error once it uses the new tables, which shows again.
    fn ran_on_migrations(m: &Managed, cwd: &std::path::Path, added: &[String]) -> bool {
        if update::migrate_step(&m.spec.read().unwrap()).is_some()
            || m.logs.migration.lock().unwrap().is_some()
        {
            return false;
        }
        let started_at = {
            let rt = m.rt.lock().unwrap();
            let stable = rt
                .started_instant
                .is_some_and(|t| t.elapsed() >= STABLE_RUN);
            match rt.started_at {
                Some(at) if rt.state == Some(AppState::Running) && stable => at,
                _ => return false,
            }
        };
        // Files that came after the run started, e.g. a pull while it runs, are not applied yet.
        added.iter().all(|f| {
            std::fs::metadata(cwd.join(f))
                .and_then(|md| md.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .is_some_and(|d| (d.as_millis() as u64) <= started_at)
        })
    }

    /// The migrations in the folder now count as applied, and an error that asked for them
    /// is over.
    fn accept_migrations(&self, m: &Managed) {
        let id = m.spec.read().unwrap().id.clone();
        let _ = std::fs::remove_file(self.migrations_path(&id));
        self.check_migrations(m);
        m.logs.clear_migration();
    }

    /// User action: the database is up to date, e.g. migrated from a terminal.
    pub fn dismiss_migration(&self, id: &str) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        self.accept_migrations(&m);
        self.view(id)
    }

    fn built_path(&self, id: &str) -> PathBuf {
        self.settings.logs_dir().join(id).join("built.json")
    }

    /// Compare the checked-out commit with the one the last build came from. The first look
    /// only records the commit: Keeprun cannot know what was built before it. Nothing is
    /// known without a build task or update command, outside a Git repository, or for a development server.
    fn check_build(&self, m: &Managed) {
        self.check_deployed(m);
        let (id, cwd, command, task, own) = {
            let spec = m.spec.read().unwrap();
            let task = update::code_task(&spec).map(|t| t.name.clone());
            let own = update::update_task(&spec).is_some();
            let command = spec.command.clone();
            (spec.id.clone(), spec.cwd.clone(), command, task, own)
        };
        let status = task.and_then(|task| {
            let commit = build::head(&cwd)?;
            let path = self.built_path(&id);
            let built: Option<Built> = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok());
            let built = match built {
                Some(b) => b,
                // A fresh clone: nothing was built, so there is nothing to record. The
                // project's own update command may build elsewhere, so it is judged by the
                // program it makes alone.
                None if (!own && build::never_built(&cwd))
                    || build::output_missing(&cwd, &command) =>
                {
                    return Some(BuildStatus {
                        task,
                        commit,
                        built_commit: None,
                        built_at: None,
                        stale: true,
                    });
                }
                None => {
                    let b = Built {
                        commit: commit.clone(),
                        at: now_ms(),
                    };
                    Self::record_built(&path, &b);
                    b
                }
            };
            Some(BuildStatus {
                task,
                stale: built.commit != commit,
                commit,
                built_commit: Some(built.commit),
                built_at: Some(built.at),
            })
        });
        *m.build.lock().unwrap() = status;
    }

    /// Look for what will make a start or a task of the app fail: see `preflight`.
    fn check_notices(&self, m: &Managed, listening: &[(u32, u16)]) {
        let spec = m.spec.read().unwrap().clone();
        let env = m.effective_env(&spec).0;
        let own: Vec<u32> = m.outside.lock().unwrap().iter().map(|c| c.pid).collect();
        let mut found =
            crate::preflight::check(&spec, &env, m.state().is_active(), listening, &own);
        if let Some(text) = m.locked_error() {
            found.insert(
                0,
                Notice {
                    kind: NoticeKind::SecretUnreadable,
                    text,
                    fix: None,
                },
            );
        }
        found.extend(m.auto.lock().unwrap().notice.clone());
        *m.notices.lock().unwrap() = found;
    }

    fn record_built(path: &std::path::Path, built: &Built) {
        if let Ok(json) = serde_json::to_string(built) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, json);
        }
    }

    /// The checked-out commit counts as built, from now: after the build task succeeded, or
    /// when the user says the app was built another way.
    fn accept_build(&self, m: &Managed) {
        let (id, cwd) = {
            let spec = m.spec.read().unwrap();
            (spec.id.clone(), spec.cwd.clone())
        };
        if let Some(commit) = build::head(&cwd) {
            Self::record_built(
                &self.built_path(&id),
                &Built {
                    commit,
                    at: now_ms(),
                },
            );
        }
        self.check_build(m);
    }

    /// User action: the app is built, e.g. from a terminal.
    pub fn dismiss_build(&self, id: &str) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        self.accept_build(&m);
        self.accept_deployed(&m);
        self.view(id)
    }

    /// End the running task and its process tree.
    pub fn stop_task(&self, id: &str) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        {
            let mut slot = m.task.lock().unwrap();
            let Some(job) = slot.job.clone() else {
                return Err(SupError::Conflict(format!(
                    "No task is running for \"{id}\"."
                )));
            };
            slot.stop_requested = true;
            slot.stopped_by = crate::api::caller();
            job.terminate(1);
        }
        self.view(id)
    }

    pub async fn restart(self: &Arc<Self>, id: &str) -> Result<AppView, SupError> {
        self.stop_inner(id).await?;
        let (sup, id) = (self.clone(), id.to_string());
        crate::api::off_thread(move || sup.start(&id)).await
    }

    /// Every 10 seconds, look for copies of the apps running outside Keeprun, e.g. started by
    /// a coding agent. They show on the app with a button that ends them. Ending them here
    /// without asking would only make an agent start its copy again.
    pub fn watch_copies(self: &Arc<Self>) {
        let sup = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(COPY_CHECK);
            loop {
                tick.tick().await;
                let sup = sup.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let apps: Vec<Arc<Managed>> = sup
                        .apps
                        .read()
                        .unwrap()
                        .values()
                        .filter(|m| !m.spec.read().unwrap().disabled)
                        .cloned()
                        .collect();
                    for m in &apps {
                        sup.check_migrations(m);
                        sup.check_build(m);
                    }
                    sup.record_copies(&apps);
                    // After the copies: a copy that holds the port has its own notice.
                    let listening = job::listening_ports();
                    for m in &apps {
                        sup.check_notices(m, &listening);
                    }
                })
                .await;
            }
        });
    }

    /// Look for copies of these apps running outside Keeprun and show them on each app.
    fn record_copies(&self, targets: &[Arc<Managed>]) {
        for (m, found) in self.find_copies(targets) {
            *m.outside.lock().unwrap() = found
                .iter()
                .filter(|(_, _, known)| *known != copies::Known::No)
                .map(|(c, ports, _)| OutsideCopy {
                    pid: c.root,
                    name: c.name.clone(),
                    ports: ports.clone(),
                })
                .collect();
        }
    }

    fn fingerprint_path(&self, id: &str) -> PathBuf {
        self.settings.logs_dir().join(id).join("fingerprint.json")
    }

    /// Copies of these apps running outside Keeprun, with the ports each listens on, and
    /// whether each is the app rather than a dev tool from its folder. Running apps
    /// also update their fingerprint here.
    #[allow(clippy::type_complexity)]
    fn find_copies(
        &self,
        targets: &[Arc<Managed>],
    ) -> Vec<(Arc<Managed>, Vec<(copies::Copy, Vec<u16>, copies::Known)>)> {
        let mut own = HashSet::new();
        let mut folders = vec![];
        for m in self.apps.read().unwrap().values() {
            for job in [
                m.rt.lock().unwrap().job.clone(),
                m.task.lock().unwrap().job.clone(),
            ]
            .into_iter()
            .flatten()
            {
                own.extend(job.process_ids());
            }
            folders.push(copies::folder_key(&m.spec.read().unwrap().cwd));
        }
        let ports = job::listening_ports();
        let listening: HashSet<u32> = ports.iter().map(|(p, _)| *p).collect();
        let procs: Vec<copies::Proc> = job::processes()
            .into_iter()
            .map(|(pid, parent, name)| copies::Proc { pid, parent, name })
            .collect();
        // Each process is read once per check, however many apps look at it.
        let cache = std::cell::RefCell::new(HashMap::new());
        let probe = |pid: u32| {
            if let Some(i) = cache.borrow().get(&pid) {
                return Option::clone(i);
            }
            let i = job::process_info(pid);
            cache.borrow_mut().insert(pid, i.clone());
            i
        };
        for m in targets {
            self.learn(m, &ports, &probe);
        }
        targets
            .iter()
            .map(|m| {
                let fp = m.fingerprint.lock().unwrap().clone();
                let spec = m.spec.read().unwrap().clone();
                if copies::not_an_app_folder(&spec.cwd) {
                    return (m.clone(), vec![]);
                }
                let folder = copies::folder_key(&spec.cwd);
                let own_port = job::port_of(&m.effective_env(&spec).0);
                let others: Vec<String> =
                    folders.iter().filter(|f| **f != folder).cloned().collect();
                let found = copies::find(&procs, &folder, &others, &own, &listening, &probe)
                    .into_iter()
                    .map(|c| {
                        let mut p: Vec<u16> = ports
                            .iter()
                            .filter(|(pid, _)| c.pids.contains(pid))
                            .map(|(_, port)| *port)
                            .collect();
                        p.sort();
                        p.dedup();
                        let runtime = procs.iter().any(|q| {
                            c.pids.contains(&q.pid)
                                && listening.contains(&q.pid)
                                && copies::is_runtime(&q.name)
                        });
                        let known = c.known(&fp, &p, own_port, runtime, &probe);
                        (c, p, known)
                    })
                    .collect();
                (m.clone(), found)
            })
            .collect()
    }

    /// Every 10 seconds, send each running app with a health check its request. A failure is
    /// logged when it starts and when it ends, not every time. With `health_restart`, the app
    /// restarts after 3 failures in a row.
    pub fn watch_health(self: &Arc<Self>) {
        let sup = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HEALTH_CHECK);
            loop {
                tick.tick().await;
                let apps: Vec<Arc<Managed>> = sup.apps.read().unwrap().values().cloned().collect();
                for m in apps {
                    let sup = sup.clone();
                    // One slow app must not delay the checks of the others.
                    tokio::spawn(async move { sup.check_health(&m).await });
                }
            }
        });
    }

    async fn check_health(self: &Arc<Self>, m: &Arc<Managed>) {
        let spec = m.spec.read().unwrap().clone();
        let Some(check) = spec.health_check.clone() else {
            return;
        };
        let (generation, young, auto_port) = {
            let rt = m.rt.lock().unwrap();
            if rt.state != Some(AppState::Running) {
                return;
            }
            let young = rt
                .started_instant
                .is_none_or(|t| t.elapsed() < HEALTH_GRACE);
            (rt.generation, young, rt.auto_port)
        };
        if young {
            return;
        }
        let port = {
            let ports = job::listeners();
            self.stats(m, &ports)
                .and_then(|s| s.main_port.or_else(|| s.ports.first().copied()))
                .or_else(|| job::port_of(&Self::spec_env(&spec)))
                .or(auto_port)
        };
        let result = match health::target(&check, port) {
            Ok(t) => health::check(&t).await,
            Err(e) => Err(e),
        };
        // The run may have ended while the request was out.
        if m.rt.lock().unwrap().generation != generation {
            return;
        }
        let prev = m.health.lock().unwrap().clone();
        if result.is_ok() {
            *m.health_restarted.lock().unwrap() = false;
        }
        let failures = match &result {
            Ok(_) => 0,
            Err(_) => prev.as_ref().map_or(0, |h| h.failures) + 1,
        };
        let status = HealthStatus {
            ok: result.is_ok(),
            detail: match &result {
                Ok(d) | Err(d) => d.clone(),
            },
            checked_at: now_ms(),
            failures,
        };
        let was_ok = prev.as_ref().is_none_or(|h| h.ok);
        match (&result, was_ok) {
            (Err(e), true) => m
                .logs
                .push(Stream::System, format!("Health check failed: {e}")),
            (Ok(_), false) => m
                .logs
                .push(Stream::System, "Health check passes again".into()),
            _ => {}
        }
        *m.health.lock().unwrap() = Some(status);
        if failures >= HEALTH_FAILURES && spec.health_restart {
            if *m.health_restarted.lock().unwrap() {
                if failures == HEALTH_FAILURES {
                    m.logs.push(
                        Stream::System,
                        "Health check still fails after a restart. Not restarting again until it passes: check the health check path in Settings.".into(),
                    );
                }
                return;
            }
            *m.health_restarted.lock().unwrap() = true;
            let msg = format!(
                "Health check failed {failures} times in a row ({}). Restarting.",
                result.err().unwrap_or_default()
            );
            m.logs.push(Stream::System, msg.clone());
            self.event(&spec.id, EventKind::Restarted, msg.clone());
            tracing::warn!(app = %spec.id, "health check failed, restarting");
            if let Err(e) = self.restart_unhealthy(m, &spec.id, msg).await {
                tracing::warn!(app = %spec.id, "restart after failed health checks: {e}");
            }
        }
    }

    /// Restart as after a crash, not as a start by hand: a failed start is tried again, and
    /// the task before start does not run again.
    async fn restart_unhealthy(
        self: &Arc<Self>,
        m: &Arc<Managed>,
        id: &str,
        why: String,
    ) -> Result<(), SupError> {
        self.stop_inner(id).await?;
        // The user may have stopped it meanwhile.
        if self.db.desired_running(id)? && !self.closing.load(Ordering::SeqCst) {
            if let Some(generation) = Self::begin(m, None, false, Some(why)) {
                // It did come up since the agent started: from here its own limit counts.
                m.rt.lock().unwrap().boot = false;
                let (sup, m) = (self.clone(), m.clone());
                crate::api::off_thread(move || sup.spawn_run(&m, generation, Trigger::Restart))
                    .await?;
            }
        }
        Ok(())
    }

    /// Add what a running app's own processes listen on, and run, to its fingerprint.
    fn learn(&self, m: &Managed, ports: &[(u32, u16)], probe: copies::Probe) {
        let Some(job) = m.rt.lock().unwrap().job.clone() else {
            return;
        };
        if m.state() != AppState::Running {
            return;
        }
        let pids: HashSet<u32> = job.process_ids().into_iter().collect();
        let mut fp = m.fingerprint.lock().unwrap();
        let before = fp.clone();
        for &(pid, port) in ports.iter().filter(|(pid, _)| pids.contains(pid)) {
            fp.ports.insert(port);
            if let Some(s) = probe(pid).and_then(|i| copies::signature(&i.cmd)) {
                fp.commands.insert(s);
            }
        }
        if *fp != before {
            let id = m.spec.read().unwrap().id.clone();
            if let Ok(json) = serde_json::to_string(&*fp) {
                let _ = std::fs::write(self.fingerprint_path(&id), json);
            }
        }
    }

    /// End copies of these apps running outside Keeprun, and wait until they have exited. Only
    /// the ones that are surely the app, so a start never takes down a dev tool such as Prisma
    /// Studio running from the same folder. With `asked`, every copy the app shows.
    fn end_copies(&self, targets: &[Arc<Managed>], asked: bool) {
        use copies::Known;
        for (m, found) in self.find_copies(targets) {
            let ends = |k: Known| k == Known::App || (asked && k == Known::Maybe);
            for (c, _, _) in found.iter().filter(|(_, _, known)| ends(*known)) {
                job::kill(&c.pids);
                let id = m.spec.read().unwrap().id.clone();
                tracing::info!(app = %id, pid = c.root, "ended a copy running outside Keeprun");
                m.logs.push(
                    Stream::System,
                    format!(
                        "Ended a copy of this app that was running outside Keeprun: {} (PID {})",
                        c.name, c.root
                    ),
                );
            }
            m.outside.lock().unwrap().clear();
        }
    }

    /// User action: end the copies of an app running outside Keeprun.
    pub async fn end_outside(self: &Arc<Self>, id: &str) -> Result<AppView, SupError> {
        let m = self.get(id)?;
        let sup = self.clone();
        tokio::task::spawn_blocking(move || sup.end_copies(&[m], true))
            .await
            .map_err(|e| anyhow!(e))?;
        self.view(id)
    }

    /// Stop every running app without changing desired state. Used on agent shutdown.
    pub async fn stop_all(&self) {
        self.closing.store(true, Ordering::SeqCst);
        // An app whose before-start task runs has no process: its task ends first.
        let apps = self.stop_active(|m| !m.rt.lock().unwrap().prestart);
        tokio::join!(apps, self.finish_tasks());
        self.stop_active(|_| true).await;
    }

    async fn stop_active(&self, which: impl Fn(&Managed) -> bool) {
        let ids: Vec<String> = self
            .apps
            .read()
            .unwrap()
            .iter()
            .filter(|(_, m)| m.state().is_active() && which(m))
            .map(|(k, _)| k.clone())
            .collect();
        let futs = ids.iter().map(|id| self.stop_inner(id));
        for r in futures_util::future::join_all(futs).await {
            if let Err(e) = r {
                tracing::warn!("stop on shutdown: {e}");
            }
        }
    }

    /// Give running tasks time to finish before they are ended: a migration or an install cut
    /// off halfway leaves a mess.
    async fn finish_tasks(&self) {
        let deadline =
            Instant::now() + Duration::from_millis(self.settings.stop_timeout_ms).saturating_mul(2);
        let jobs = || -> Vec<Arc<Job>> {
            let apps = self.apps.read().unwrap();
            apps.values()
                .filter_map(|m| m.task.lock().unwrap().job.clone())
                .collect()
        };
        while !jobs().is_empty() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for job in jobs() {
            tracing::warn!("a task did not finish in time and was ended");
            job.terminate(1);
        }
    }
}

fn clean_tags(tags: Vec<String>) -> Vec<String> {
    let mut t: Vec<String> = tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    t.sort();
    t.dedup();
    t
}

/// Trim names and commands, drop empty rows, and reject duplicate names.
fn clean_tasks(tasks: Vec<TaskSpec>) -> Result<Vec<TaskSpec>, SupError> {
    let mut out: Vec<TaskSpec> = vec![];
    for t in tasks {
        let name = t.name.trim().to_string();
        let command = t.command.trim().to_string();
        if name.is_empty() && command.is_empty() {
            continue;
        }
        if name.is_empty() || command.is_empty() {
            return Err(SupError::BadRequest(
                "Each task needs a name and a command.".into(),
            ));
        }
        if out.iter().any(|o| o.name == name) {
            return Err(SupError::BadRequest(format!(
                "Two tasks are named \"{name}\". Give each task its own name."
            )));
        }
        let about = t.about.as_deref().and_then(keeprun_core::detect::one_line);
        out.push(TaskSpec {
            name,
            command,
            about,
        });
    }
    Ok(out)
}

fn is_git_token(key: &str) -> bool {
    key.eq_ignore_ascii_case(keeprun_core::model::GIT_TOKEN)
}

fn needs_restart(a: &AppSpec, b: &AppSpec) -> bool {
    let env = |s: &AppSpec| {
        let mut env = s.env.clone();
        env.retain(|k, _| !is_git_token(k));
        env
    };
    a.cwd != b.cwd
        || a.command != b.command
        || env(a) != env(b)
        || a.env_file != b.env_file
        || a.run_as != b.run_as
}

/// Trim an env file name. Empty means no file.
fn clean_env_file(v: Option<String>) -> Option<String> {
    v.map(|f| f.trim().to_string()).filter(|f| !f.is_empty())
}

fn describe_changes(a: &AppSpec, b: &AppSpec) -> String {
    let mut parts = vec![];
    if a.name != b.name {
        parts.push("name".to_string());
    }
    if a.cwd != b.cwd {
        parts.push("folder".into());
    }
    if a.command != b.command {
        parts.push("command".into());
    }
    if a.env_file != b.env_file {
        parts.push(match &b.env_file {
            Some(f) => format!("env file to {f}"),
            None => "env file (unlinked)".into(),
        });
    }
    if a.env != b.env || a.secrets != b.secrets {
        let mut keys: Vec<&String> = a
            .env
            .keys()
            .chain(b.env.keys())
            .filter(|k| a.env.get(*k) != b.env.get(*k))
            .collect();
        keys.sort();
        keys.dedup();
        parts.push(if keys.is_empty() {
            "environment".into()
        } else {
            format!(
                "environment ({})",
                keys.iter()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
    }
    if a.tags != b.tags {
        parts.push("tags".into());
    }
    if a.autostart != b.autostart {
        parts.push(format!(
            "start with agent to {}",
            if b.autostart { "on" } else { "off" }
        ));
    }
    if a.restart != b.restart {
        parts.push(format!("restart policy to {}", b.restart.as_str()));
    }
    if a.max_restarts != b.max_restarts {
        parts.push(format!("max restarts to {}", b.max_restarts));
    }
    if a.tasks != b.tasks {
        parts.push("tasks".into());
    }
    if a.health_check != b.health_check {
        parts.push(match &b.health_check {
            Some(c) => format!("health check to {c}"),
            None => "health check off".into(),
        });
    }
    if a.before_start != b.before_start {
        parts.push(match &b.before_start {
            Some(t) => format!("task before start to {t}"),
            None => "task before start off".into(),
        });
    }
    if a.stop_to_build != b.stop_to_build {
        parts.push(format!(
            "stop before an update builds to {}",
            if b.stop_to_build { "on" } else { "off" }
        ));
    }
    if a.update_task != b.update_task {
        parts.push(match &b.update_task {
            Some(t) => format!("update command to the {t} task"),
            None => "update command off".into(),
        });
    }
    if a.update_self_restart != b.update_self_restart {
        parts.push(format!(
            "update command restarts the app itself to {}",
            if b.update_self_restart { "on" } else { "off" }
        ));
    }
    if a.run_as != b.run_as {
        parts.push(format!(
            "account to {}",
            b.run_as.as_deref().unwrap_or("LocalSystem")
        ));
    }
    if a.auto_update != b.auto_update {
        parts.push(match b.auto_update.as_deref() {
            Some("now") => "automatic update to as soon as new commits are found".into(),
            Some(t) => format!("automatic update to every day at {t}"),
            None => "automatic update off".into(),
        });
    }
    if a.health_restart != b.health_restart {
        parts.push(format!(
            "restart on failed health checks to {}",
            if b.health_restart { "on" } else { "off" }
        ));
    }
    if a.watch_errors != b.watch_errors {
        parts.push(format!(
            "watch for errors to {}",
            if b.watch_errors { "on" } else { "off" }
        ));
    }
    if a.disabled != b.disabled {
        parts.push(
            if b.disabled {
                "state to disabled"
            } else {
                "state to enabled"
            }
            .into(),
        );
    }
    parts.join(", ")
}

async fn wait_until_done(m: &Managed, generation: u64, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        {
            let rt = m.rt.lock().unwrap();
            if rt.generation != generation || rt.state != Some(AppState::Stopping) {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Read one stream of a process into the app's log. `run` is the app run the process belongs
/// to; None for task output.
async fn pump<R: AsyncRead + Unpin>(reader: R, m: Arc<Managed>, stream: Stream, run: Option<u64>) {
    let task = run.is_none();
    use tokio::io::AsyncReadExt;
    // Cap line length so output without newlines cannot grow memory without bound.
    const MAX_LINE: u64 = 64 * 1024;
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match (&mut reader)
            .take(MAX_LINE)
            .read_until(b'\n', &mut buf)
            .await
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = job::output_text(&buf);
                let stale = run.is_some_and(|r| m.rt.lock().unwrap().run != r);
                m.logs.push_line(
                    stream,
                    text.trim_end_matches(['\r', '\n']).to_string(),
                    task,
                    stale,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keeprun_core::Env;

    /// Supervisor on a fresh temp data folder.
    pub(super) fn sup(name: &str) -> Arc<Supervisor> {
        let dir = std::env::temp_dir().join(format!("keeprun-sup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Settings::defaults(Env::Dev);
        s.data_dir = dir;
        s.stop_timeout_ms = 1500;
        Supervisor::load(Arc::new(s)).unwrap()
    }

    pub(super) fn app(
        s: &Supervisor,
        name: &str,
        command: &str,
        restart: RestartPolicy,
        max: u32,
    ) -> String {
        s.add(NewApp {
            name: name.into(),
            cwd: std::env::temp_dir(),
            command: command.into(),
            env: Default::default(),
            secrets: Default::default(),
            tags: vec![],
            autostart: true,
            restart,
            max_restarts: max,
            tasks: vec![TaskSpec {
                name: "hello".into(),
                command: "echo task-output".into(),
                about: None,
            }],
            watch_errors: true,
            env_file: None,
            update_task: None,
            update_self_restart: false,
            project: None,
        })
        .unwrap()
        .spec
        .id
    }

    pub(super) async fn wait_for(s: &Supervisor, id: &str, want: AppState, secs: u64) -> AppState {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let st = s.view(id).unwrap().state;
            if st == want || Instant::now() > deadline {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_task(s: &Supervisor, id: &str, secs: u64) -> TaskRun {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let t = s.view(id).unwrap().task.unwrap();
            if !t.running || Instant::now() > deadline {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn env_file_is_read_on_start_and_changes_are_reported() {
        let s = sup("envfile");
        let dir = std::env::temp_dir().join(format!("keeprun-envfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env.local"), "GREETING=hi\nOTHER=1\n").unwrap();
        let id = app(
            &s,
            "envfile",
            "echo greet-%GREETING%-%OTHER% & ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            5,
        );
        let v = s
            .update(
                &id,
                UpdateApp {
                    cwd: Some(dir.clone()),
                    env_file: Some(".env.local".into()),
                    env: Some(BTreeMap::from([("OTHER".into(), "app".into())])),
                    ..Default::default()
                },
            )
            .unwrap();
        let status = v.env_file_status.unwrap();
        assert_eq!(status.keys, ["GREETING", "OTHER"]);
        assert!(status.changed.is_empty() && status.error.is_none());

        s.start(&id).unwrap();
        wait_for(&s, &id, AppState::Running, 10).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        // App variables override the file.
        while !s
            .recent_logs(&id, 50)
            .unwrap()
            .iter()
            .any(|l| l.text.contains("greet-hi-app"))
        {
            assert!(
                Instant::now() < deadline,
                "env file values not in the app output"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        std::fs::write(dir.join(".env.local"), "GREETING=hello\nOTHER=1\nNEW=x\n").unwrap();
        assert_eq!(
            s.view(&id).unwrap().env_file_status.unwrap().changed,
            ["GREETING", "NEW"]
        );

        std::fs::remove_file(dir.join(".env.local")).unwrap();
        let status = s.view(&id).unwrap().env_file_status.unwrap();
        assert!(status.error.unwrap().contains("does not exist"));
        assert_eq!(status.changed, ["GREETING", "OTHER"]);

        // Not running: nothing to restart for.
        s.stop(&id).await.unwrap();
        wait_for(&s, &id, AppState::Stopped, 10).await;
        assert!(s
            .view(&id)
            .unwrap()
            .env_file_status
            .unwrap()
            .changed
            .is_empty());
    }

    #[tokio::test]
    async fn disabled_apps_do_not_start() {
        let s = sup("disabled");
        let id = app(
            &s,
            "sleeper",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            5,
        );
        let disable = || UpdateApp {
            disabled: Some(true),
            ..Default::default()
        };

        // A running app must be stopped first.
        s.start(&id).unwrap();
        assert!(matches!(
            s.update(&id, disable()),
            Err(SupError::Conflict(_))
        ));
        s.stop(&id).await.unwrap();
        wait_for(&s, &id, AppState::Stopped, 10).await;

        assert!(s.update(&id, disable()).unwrap().spec.disabled);
        assert!(matches!(s.start(&id), Err(SupError::Conflict(_))));

        let enabled = s
            .update(
                &id,
                UpdateApp {
                    disabled: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!enabled.spec.disabled);
        assert_eq!(enabled.state, AppState::Stopped);
        s.start(&id).unwrap();
        s.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn tasks_run_once_and_are_marked_in_logs() {
        let s = sup("tasks");
        let id = app(
            &s,
            "tasker",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            5,
        );
        s.run_task(
            &id,
            RunTask {
                name: Some("hello".into()),
                command: None,
                restart: false,
                start: false,
            },
        )
        .unwrap();
        let t = wait_task(&s, &id, 10).await;
        assert_eq!(t.exit_code, Some(0));
        assert_eq!(t.name.as_deref(), Some("hello"));
        // Give the output pump a moment after the exit.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let logs = s.recent_logs(&id, 50).unwrap();
        assert!(logs
            .iter()
            .any(|l| l.task && l.text.contains("task-output")));
        // The app itself was never started by the task.
        assert_eq!(s.view(&id).unwrap().state, AppState::Stopped);

        // A failing one-off command reports its exit code.
        s.run_task(
            &id,
            RunTask {
                name: None,
                command: Some("exit /b 3".into()),
                restart: false,
                start: false,
            },
        )
        .unwrap();
        assert_eq!(wait_task(&s, &id, 10).await.exit_code, Some(3));

        // Unknown names and a second concurrent task are refused; stop ends a long task.
        assert!(matches!(
            s.run_task(
                &id,
                RunTask {
                    name: Some("nope".into()),
                    command: None,
                    restart: false,
                    start: false,
                }
            ),
            Err(SupError::NotFound(_))
        ));
        s.run_task(
            &id,
            RunTask {
                name: None,
                command: Some("ping -n 60 127.0.0.1 >nul".into()),
                restart: false,
                start: false,
            },
        )
        .unwrap();
        assert!(matches!(
            s.run_task(
                &id,
                RunTask {
                    name: Some("hello".into()),
                    command: None,
                    restart: false,
                    start: false,
                }
            ),
            Err(SupError::Conflict(_))
        ));
        assert!(matches!(s.remove(&id), Err(SupError::Conflict(_))));
        s.stop_task(&id).unwrap();
        assert!(!wait_task(&s, &id, 5).await.running);
        s.remove(&id).unwrap();
    }

    #[test]
    fn two_apps_cannot_share_a_port() {
        let s = sup("ports");
        let a = app(&s, "first", "x", RestartPolicy::Never, 5);
        let b = app(&s, "second", "x", RestartPolicy::Never, 5);
        let port = |p: &str| UpdateApp {
            env: Some(BTreeMap::from([("PORT".into(), p.into())])),
            ..Default::default()
        };
        s.update(&a, port("4100")).unwrap();
        assert!(matches!(
            s.update(&b, port("4100")),
            Err(SupError::Conflict(_))
        ));
        s.update(&b, port("4101")).unwrap();
        // Saving the same app again with its own port is fine.
        s.update(&a, port("4100")).unwrap();
    }

    #[test]
    fn task_list_is_validated() {
        let t = |n: &str, c: &str| TaskSpec {
            name: n.into(),
            command: c.into(),
            about: None,
        };
        assert_eq!(
            clean_tasks(vec![t(" a ", " x "), t("", "")]).unwrap(),
            vec![t("a", "x")]
        );
        assert!(clean_tasks(vec![t("a", "")]).is_err());
        assert!(clean_tasks(vec![t("a", "x"), t("a", "y")]).is_err());
    }

    #[tokio::test]
    async fn errors_in_output_become_an_issue() {
        let s = sup("issue");
        let id = app(
            &s,
            "broken",
            "echo TypeError: boom& echo TypeError: boom& ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        s.start(&id).unwrap();
        let mut issue = None;
        for _ in 0..50 {
            issue = s.view(&id).unwrap().issue;
            if issue.as_ref().is_some_and(|i| i.count == 2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let issue = issue.expect("no issue from error output");
        assert_eq!(issue.count, 2);
        assert_eq!(issue.summary, "TypeError: boom");
        let report = s.issue(&id).unwrap();
        let prompt = report.prompt.unwrap();
        assert!(prompt.contains("TypeError: boom"));
        assert!(prompt.contains(&format!("keeprun logs {id}")));

        // Task output does not count.
        s.clear_issue(&id).unwrap();
        s.run_task(
            &id,
            RunTask {
                name: None,
                command: Some("echo TypeError: from task".into()),
                restart: false,
                start: false,
            },
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(s.view(&id).unwrap().issue.is_none());

        // Muting hides it.
        s.app_logs_feed_for_test(&id, "ReferenceError: x");
        assert!(s.view(&id).unwrap().issue.is_some());
        s.update(
            &id,
            UpdateApp {
                watch_errors: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(s.view(&id).unwrap().issue.is_none());
        s.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn start_stop_and_double_start() {
        let s = sup("basic");
        let id = app(
            &s,
            "sleeper",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::OnFailure,
            5,
        );
        s.start(&id).unwrap();
        assert!(
            matches!(s.start(&id), Err(SupError::Conflict(_))),
            "second start must be refused"
        );
        assert_eq!(
            wait_for(&s, &id, AppState::Running, 5).await,
            AppState::Running
        );
        let pid = s.view(&id).unwrap().pid.unwrap();
        s.stop(&id).await.unwrap();
        assert_eq!(s.view(&id).unwrap().state, AppState::Stopped);
        assert!(
            job::process_name(pid).is_none(),
            "process {pid} still alive after stop"
        );
    }

    #[tokio::test]
    async fn start_by_hand_shows_the_new_run_alone() {
        let s = sup("new-run");
        let id = app(
            &s,
            "sleeper",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::OnFailure,
            5,
        );
        s.start(&id).unwrap();
        wait_for(&s, &id, AppState::Running, 5).await;
        let logs = &s.get(&id).unwrap().logs;
        logs.push_line(Stream::Stdout, "task output".into(), true, false);
        s.restart(&id).await.unwrap();
        let lines = s.recent_logs(&id, LOG_BUFFER_LINES).unwrap();
        let own: Vec<&LogLine> = lines.iter().filter(|l| !l.task).collect();
        // The first run's lines are gone, and one line tells open log views to drop them.
        let started = own.iter().filter(|l| l.text.starts_with("Started:"));
        assert_eq!(started.count(), 1, "{own:?}");
        assert_eq!(own.iter().filter(|l| l.new_run).count(), 1, "{own:?}");
        assert!(own[0].new_run, "{own:?}");
        // Task output is not part of a run.
        assert!(lines.iter().any(|l| l.task && l.text == "task output"));
        s.stop(&id).await.unwrap();
    }

    /// `npm start`: the shell ends on Ctrl+Break at once, the server behind it needs a moment.
    #[tokio::test]
    async fn a_stop_waits_for_the_server_behind_the_shell() {
        let s = sup("graceful");
        let dir = std::env::temp_dir().join(format!("keeprun-graceful-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = app(&s, "graceful", "x", RestartPolicy::Never, 5);
        // `start /b` leaves the second process running in the job when the first one ends.
        s.update(
            &id,
            UpdateApp {
                cwd: Some(dir.clone()),
                command: Some(
                    "start /b cmd /c \"ping -n 3 127.0.0.1 >nul & echo done>closed.txt\" & exit 0"
                        .into(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
        let m = s.get(&id).unwrap();
        let generation = Supervisor::begin(&m, None, true, None).unwrap();
        s.spawn_run(&m, generation, Trigger::User).unwrap();
        // The stop arrives before the shell has ended.
        m.rt.lock().unwrap().state = Some(AppState::Stopping);
        assert!(wait_until_done(&m, generation, Duration::from_secs(10)).await);
        assert!(dir.join("closed.txt").exists(), "the server was cut off");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_agent_stop_lets_a_task_finish_and_starts_nothing() {
        let s = sup("closing");
        let id = app(
            &s,
            "closing",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            5,
        );
        s.run_task(
            &id,
            RunTask {
                command: Some("ping -n 2 127.0.0.1 >nul".into()),
                start: true,
                ..Default::default()
            },
        )
        .unwrap();
        s.stop_all().await;
        assert_eq!(s.view(&id).unwrap().task.unwrap().exit_code, Some(0));
        assert!(!s.view(&id).unwrap().state.is_active());
        assert!(matches!(s.start(&id), Err(SupError::Conflict(_))));
    }

    #[tokio::test]
    async fn every_restart_shows_the_new_run_alone_and_keeps_the_last_one() {
        let s = sup("runs");
        let id = app(&s, "runs", "echo boom& exit 3", RestartPolicy::OnFailure, 1);
        s.start(&id).unwrap();
        wait_for(&s, &id, AppState::Failed, 10).await;
        let logs = &s.get(&id).unwrap().logs;
        let now = s.recent_logs(&id, 100).unwrap();
        assert!(now[0].new_run, "{now:?}");
        assert!(
            now[0].text.contains("exited with code 3 (attempt 1 of 1)"),
            "{now:?}"
        );
        assert_eq!(
            now.iter()
                .filter(|l| l.text.starts_with("Started:"))
                .count(),
            1
        );
        let before = s.previous_logs(&id, 100).unwrap();
        assert!(before.iter().any(|l| l.text == "boom"), "{before:?}");
        assert!(before.iter().any(|l| l.text.contains("Restarting in")));
        // Late output of the run before joins it, not the new one.
        logs.push_line(Stream::Stderr, "late".into(), false, true);
        assert_eq!(s.previous_logs(&id, 1).unwrap()[0].text, "late");
        assert!(!s
            .recent_logs(&id, 100)
            .unwrap()
            .iter()
            .any(|l| l.text == "late"));
        // After an agent restart the last run is read back from the file.
        let again = Supervisor::load(s.settings.clone()).unwrap();
        let read = again.previous_logs(&id, 100).unwrap();
        assert!(read.iter().any(|l| l.text == "boom"), "{read:?}");
        assert!(again.recent_logs(&id, 100).unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_the_last_task_stays_in_the_feed() {
        let s = sup("task-logs");
        let id = app(&s, "tasks", "x", RestartPolicy::Never, 5);
        for text in ["one", "two"] {
            let req = RunTask {
                command: Some(format!("echo {text}")),
                ..Default::default()
            };
            s.run_task(&id, req).unwrap();
            wait_task(&s, &id, 10).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let lines = s.recent_logs(&id, 100).unwrap();
        assert!(lines[0].task && lines[0].new_run, "{lines:?}");
        assert!(lines.iter().any(|l| l.text == "two"));
        assert!(!lines.iter().any(|l| l.text == "one"), "{lines:?}");
    }

    /// The computer restarted and the database is not up yet.
    #[tokio::test]
    async fn an_app_that_starts_with_the_agent_is_tried_until_it_runs() {
        let s = sup("boot");
        let dir = std::env::temp_dir().join(format!("keeprun-boot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let id = app(
            &s,
            "boot",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::OnFailure,
            1,
        );
        let up = dir.join("database-is-up");
        s.update(
            &id,
            UpdateApp {
                cwd: Some(dir.clone()),
                tasks: Some(vec![TaskSpec {
                    name: "migrate".into(),
                    command: "if not exist database-is-up exit 1".into(),
                    about: None,
                }]),
                before_start: Some("migrate".into()),
                ..Default::default()
            },
        )
        .unwrap();
        s.db.set_desired_running(&id, true).unwrap();
        s.autostart().unwrap();
        // More tries than the limit of 1, and it says so once.
        let deadline = Instant::now() + Duration::from_secs(20);
        while s.view(&id).unwrap().failure.is_none() {
            assert!(Instant::now() < deadline, "never told");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(s.view(&id).unwrap().state, AppState::Restarting);
        std::fs::write(&up, "").unwrap();
        assert_eq!(
            wait_for(&s, &id, AppState::Running, 15).await,
            AppState::Running
        );
        let failed = s.events(Some(&id), 50).unwrap();
        assert_eq!(
            failed
                .iter()
                .filter(|e| e.kind == EventKind::Failed)
                .count(),
            1
        );
        s.stop(&id).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_unreadable_secret_keeps_the_app_and_asks_for_the_value() {
        let s = sup("locked");
        let id = app(
            &s,
            "locked",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            5,
        );
        let env = |v: &str| UpdateApp {
            env: Some([("TOKEN".to_string(), v.to_string())].into()),
            secrets: Some(["TOKEN".to_string()].into()),
            ..Default::default()
        };
        s.update(&id, env("x")).unwrap();
        let m = s.get(&id).unwrap();
        m.locked
            .lock()
            .unwrap()
            .insert("TOKEN".into(), "dpapi:00ff".into());
        m.spec
            .write()
            .unwrap()
            .env
            .insert("TOKEN".into(), String::new());
        assert!(matches!(s.start(&id), Err(SupError::Conflict(_))));
        // Another change keeps it locked, and shows why.
        let name = UpdateApp {
            name: Some("other".into()),
            ..Default::default()
        };
        let v = s.update(&id, name).unwrap();
        assert_eq!(v.notices[0].kind, NoticeKind::SecretUnreadable);
        let stored = s.db.load_apps().unwrap().remove(0);
        assert_eq!(stored.locked["TOKEN"], "dpapi:00ff");
        // Entering it again unlocks the app.
        assert!(s.update(&id, env("new")).unwrap().notices.is_empty());
        s.start(&id).unwrap();
        s.stop(&id).await.unwrap();
        s.remove(&id).unwrap();
    }

    #[tokio::test]
    async fn concurrent_starts_run_one_process() {
        let s = sup("concurrent");
        let id = app(
            &s,
            "sleeper",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::OnFailure,
            5,
        );
        let (a, b) = (s.clone(), s.clone());
        let (id_a, id_b) = (id.clone(), id.clone());
        let ra = tokio::task::spawn_blocking(move || a.start(&id_a).is_ok());
        let rb = tokio::task::spawn_blocking(move || b.start(&id_b).is_ok());
        let (ra, rb) = (ra.await.unwrap(), rb.await.unwrap());
        assert!(ra ^ rb, "exactly one start must win (got {ra} and {rb})");
        s.stop(&id).await.unwrap();
        assert_eq!(s.view(&id).unwrap().state, AppState::Stopped);
    }

    #[tokio::test]
    async fn crash_loop_ends_in_failed_and_stop_cancels_restart() {
        let s = sup("crash");
        let id = app(&s, "crasher", "exit 3", RestartPolicy::OnFailure, 1);
        s.start(&id).unwrap();
        // Run 1 exits, restart 1 after 1s exits, then Failed.
        assert_eq!(
            wait_for(&s, &id, AppState::Failed, 10).await,
            AppState::Failed
        );
        assert_eq!(s.view(&id).unwrap().exit_code, Some(3));

        let id2 = app(&s, "crasher2", "exit 1", RestartPolicy::Always, 0);
        s.start(&id2).unwrap();
        assert_eq!(
            wait_for(&s, &id2, AppState::Restarting, 5).await,
            AppState::Restarting
        );
        s.stop(&id2).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            s.view(&id2).unwrap().state,
            AppState::Stopped,
            "stopped app was restarted"
        );

        let kinds: Vec<EventKind> = s
            .events(Some(&id), 20)
            .unwrap()
            .iter()
            .map(|e| e.kind)
            .collect();
        assert!(kinds.contains(&EventKind::Failed) && kinds.contains(&EventKind::Restarted));
    }

    #[tokio::test]
    async fn clean_exit_is_not_restarted_on_failure_policy() {
        let s = sup("clean");
        let id = app(&s, "once", "exit 0", RestartPolicy::OnFailure, 5);
        s.start(&id).unwrap();
        assert_eq!(
            wait_for(&s, &id, AppState::Exited, 5).await,
            AppState::Exited
        );
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(1));
        assert_eq!(backoff(2), Duration::from_secs(2));
        assert_eq!(backoff(4), Duration::from_secs(8));
        assert_eq!(backoff(7), Duration::from_secs(60));
        assert_eq!(backoff(200), Duration::from_secs(60));
    }

    #[test]
    fn durations_read_as_text() {
        assert_eq!(human_duration(Duration::from_secs(45)), "45s");
        assert_eq!(human_duration(Duration::from_secs(13 * 60 + 5)), "13 min");
        assert_eq!(human_duration(Duration::from_secs(7500)), "2 h 5 min");
    }

    #[test]
    fn change_description() {
        let a: AppSpec = serde_json::from_str(
            r#"{"id":"a","name":"a","cwd":"C:\\","command":"x","env":{"A":"1"}}"#,
        )
        .unwrap();
        let mut b = a.clone();
        b.command = "y".into();
        b.env.insert("B".into(), "2".into());
        b.autostart = false;
        assert_eq!(
            describe_changes(&a, &b),
            "command, environment (B), start with agent to off"
        );
        assert!(needs_restart(&a, &b));
    }

    /// A folder of its own, so migration files of one test do not show in another.
    fn own_folder(s: &Supervisor, id: &str, name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("keeprun-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        s.update(
            id,
            UpdateApp {
                cwd: Some(dir.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        dir
    }

    fn tasks(list: &[(&str, &str)]) -> UpdateApp {
        UpdateApp {
            tasks: Some(
                list.iter()
                    .map(|(n, c)| TaskSpec {
                        name: n.to_string(),
                        command: c.to_string(),
                        about: None,
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_task_can_start_an_app_never_started() {
        let s = sup("task-start");
        let id = app(
            &s,
            "fresh",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        s.update(
            &id,
            tasks(&[("install", "echo installing"), ("broken", "exit /b 4")]),
        )
        .unwrap();
        let run = |name: &str| RunTask {
            name: Some(name.into()),
            command: None,
            restart: false,
            start: true,
        };
        // A failed install leaves the app as it was.
        s.run_task(&id, run("broken")).unwrap();
        assert_eq!(wait_task(&s, &id, 10).await.exit_code, Some(4));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!s.view(&id).unwrap().state.is_active());
        s.run_task(&id, run("install")).unwrap();
        assert_eq!(
            wait_for(&s, &id, AppState::Running, 10).await,
            AppState::Running
        );
        s.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn task_before_start_gates_the_start() {
        let s = sup("prestart");
        let id = app(
            &s,
            "gated",
            "echo app-up& ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        s.update(
            &id,
            tasks(&[("migrate", "echo migrating"), ("broken", "exit /b 4")]),
        )
        .unwrap();
        // Only a saved task can run before start.
        assert!(matches!(
            s.update(
                &id,
                UpdateApp {
                    before_start: Some("nope".into()),
                    ..Default::default()
                }
            ),
            Err(SupError::BadRequest(_))
        ));
        s.update(
            &id,
            UpdateApp {
                before_start: Some("migrate".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // It cannot be removed while it runs before start.
        assert!(matches!(
            s.update(&id, tasks(&[("broken", "exit /b 4")])),
            Err(SupError::BadRequest(_))
        ));

        s.start(&id).unwrap();
        assert_eq!(
            wait_for(&s, &id, AppState::Running, 15).await,
            AppState::Running
        );
        let logs = s.recent_logs(&id, 100).unwrap();
        let at = |t: &str| logs.iter().position(|l| l.text.contains(t));
        assert!(at("migrating").unwrap() < at("Started:").unwrap());
        s.stop(&id).await.unwrap();

        // A failing task keeps the app from starting.
        s.update(
            &id,
            UpdateApp {
                before_start: Some("broken".into()),
                ..Default::default()
            },
        )
        .unwrap();
        s.start(&id).unwrap();
        assert_eq!(
            wait_for(&s, &id, AppState::Failed, 15).await,
            AppState::Failed
        );
        let logs = s.recent_logs(&id, 20).unwrap();
        assert!(logs
            .iter()
            .any(|l| l.text.contains("Not started: task broken")));
        assert!(!logs.iter().rev().take(3).any(|l| l.text.contains("app-up")));

        // A stop while the task runs ends the task and the start.
        s.update(
            &id,
            UpdateApp {
                before_start: Some("slow".into()),
                ..tasks(&[("slow", "ping -n 60 127.0.0.1 >nul")])
            },
        )
        .unwrap();
        s.start(&id).unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(s.view(&id).unwrap().state, AppState::Starting);
        s.stop(&id).await.unwrap();
        assert_eq!(s.view(&id).unwrap().state, AppState::Stopped);
        assert!(!wait_task(&s, &id, 5).await.running);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(s.view(&id).unwrap().state, AppState::Stopped);
    }

    #[tokio::test]
    async fn migration_needed_from_output_and_new_files() {
        let s = sup("migration");
        let id = app(
            &s,
            "schema",
            "echo error: relation \"users\" does not exist& ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        let dir = own_folder(&s, &id, "migration-app");
        s.update(&id, tasks(&[("migrate", "echo applied")]))
            .unwrap();
        s.check_migrations(&s.get(&id).unwrap());
        assert!(s.view(&id).unwrap().migration.is_none());

        // The output says the schema is behind.
        s.start(&id).unwrap();
        let mut m = None;
        for _ in 0..50 {
            m = s.view(&id).unwrap().migration;
            if m.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let m = m.expect("no migration notice from the output");
        assert_eq!(
            m.error.as_deref(),
            Some("error: relation \"users\" does not exist")
        );
        assert_eq!(m.task.as_deref(), Some("migrate"));

        // A new migration file shows too, and a successful migrate run clears both.
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::write(dir.join("migrations/0002_users.sql"), "").unwrap();
        s.check_migrations(&s.get(&id).unwrap());
        assert_eq!(
            s.view(&id).unwrap().migration.unwrap().new_files,
            ["migrations/0002_users.sql"]
        );
        s.run_task(
            &id,
            RunTask {
                name: Some("migrate".into()),
                command: None,
                restart: false,
                start: false,
            },
        )
        .unwrap();
        assert_eq!(wait_task(&s, &id, 10).await.exit_code, Some(0));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(s.view(&id).unwrap().migration.is_none());

        // Dismissing accepts new files without running anything.
        std::fs::write(dir.join("migrations/0003_orders.sql"), "").unwrap();
        s.check_migrations(&s.get(&id).unwrap());
        assert!(s.view(&id).unwrap().migration.is_some());
        assert!(s.dismiss_migration(&id).unwrap().migration.is_none());
        s.stop(&id).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn app_that_migrates_itself_clears_new_files() {
        let s = sup("selfmigrate");
        let id = app(
            &s,
            "selfmigrate",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        let dir = own_folder(&s, &id, "selfmigrate-app");
        s.check_migrations(&s.get(&id).unwrap());
        std::fs::create_dir_all(dir.join("drizzle")).unwrap();
        std::fs::write(dir.join("drizzle/0009_sessions.sql"), "").unwrap();
        s.start(&id).unwrap();
        assert_eq!(
            wait_for(&s, &id, AppState::Running, 10).await,
            AppState::Running
        );
        let m = s.get(&id).unwrap();
        let age = |secs: u64, started_at: u64| {
            let mut rt = m.rt.lock().unwrap();
            rt.started_instant = Instant::now().checked_sub(Duration::from_secs(secs));
            rt.started_at = Some(started_at);
        };

        let pending = || !m.migration_files.lock().unwrap().is_empty();

        // Without a migrate task new files show no notice: there is nothing to run.
        s.check_migrations(&m);
        assert!(pending());
        assert!(s.view(&id).unwrap().migration.is_none());

        // A file newer than the run is not applied by it, however long it runs.
        age(61, now_ms() - 60_000);
        s.check_migrations(&m);
        assert!(pending());

        // A minute on the files with no schema error: the app applied them, so adding a
        // migrate task later does not bring them back.
        age(61, now_ms() + 1_000);
        s.check_migrations(&m);
        assert!(!pending());

        // With a migrate task the notice stays until the task runs.
        std::fs::write(dir.join("drizzle/0010_orders.sql"), "").unwrap();
        s.update(&id, tasks(&[("migrate", "echo applied")]))
            .unwrap();
        age(61, now_ms() + 1_000);
        s.check_migrations(&m);
        assert!(s.view(&id).unwrap().migration.is_some());
        s.stop(&id).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn build_is_stale_once_the_commit_moves() {
        let s = sup("build");
        let id = app(
            &s,
            "builder",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        let dir = own_folder(&s, &id, "build-app");
        // Not in a Git repository, or no build task: nothing to say.
        s.update(&id, tasks(&[("build", "echo built")])).unwrap();
        s.check_build(&s.get(&id).unwrap());
        assert!(s.view(&id).unwrap().build.is_none());
        let git = dir.join(".git");
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(
            git.join("HEAD"),
            "ref: refs/heads/main
",
        )
        .unwrap();
        let commit = |c: char| {
            std::fs::write(git.join("refs/heads/main"), c.to_string().repeat(40)).unwrap()
        };
        commit('a');
        s.update(&id, tasks(&[])).unwrap();
        assert!(s.view(&id).unwrap().build.is_none());

        // The first look records the commit as built: Keeprun cannot know better.
        s.update(&id, tasks(&[("build", "echo built")])).unwrap();
        let b = s.view(&id).unwrap().build.expect("no build status");
        assert_eq!((b.task.as_str(), b.stale), ("build", false));
        assert_eq!(b.built_commit.as_deref(), Some(b.commit.as_str()));

        // A fresh clone of a Node project has no build: never built, and nothing is recorded
        // until there is one.
        std::fs::remove_file(s.built_path(&id)).unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
        s.check_build(&s.get(&id).unwrap());
        let b = s.view(&id).unwrap().build.unwrap();
        assert_eq!((b.stale, b.built_commit), (true, None));
        std::fs::create_dir_all(dir.join("build")).unwrap();
        s.check_build(&s.get(&id).unwrap());
        assert!(!s.view(&id).unwrap().build.unwrap().stale);

        // A pull moves the commit: the build is stale until the build task runs.
        commit('b');
        s.check_build(&s.get(&id).unwrap());
        assert!(s.view(&id).unwrap().build.unwrap().stale);
        s.run_task(
            &id,
            RunTask {
                name: Some("build".into()),
                command: None,
                restart: false,
                start: false,
            },
        )
        .unwrap();
        assert_eq!(wait_task(&s, &id, 10).await.exit_code, Some(0));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let b = s.view(&id).unwrap().build.unwrap();
        assert!(!b.stale);
        assert_eq!(b.built_commit.as_deref(), Some("b".repeat(40).as_str()));

        // Built from a terminal: the user marks it.
        commit('c');
        s.check_build(&s.get(&id).unwrap());
        assert!(s.view(&id).unwrap().build.unwrap().stale);
        assert!(!s.dismiss_build(&id).unwrap().build.unwrap().stale);

        // The project's own update command says whether the app is behind, not the build task.
        s.update(
            &id,
            UpdateApp {
                update_task: Some("update".into()),
                ..tasks(&[("build", "echo built"), ("update", "echo updated")])
            },
        )
        .unwrap();
        commit('d');
        s.check_build(&s.get(&id).unwrap());
        let b = s.view(&id).unwrap().build.unwrap();
        assert_eq!((b.task.as_str(), b.stale), ("update", true));
        let run = |name: &str| RunTask {
            name: Some(name.into()),
            command: None,
            restart: false,
            start: false,
        };
        s.run_task(&id, run("update")).unwrap();
        assert_eq!(wait_task(&s, &id, 10).await.exit_code, Some(0));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!s.view(&id).unwrap().build.unwrap().stale);

        // It must exist, and cannot be removed while updates use it.
        assert!(s.update(&id, tasks(&[("build", "echo built")])).is_err());
        let set = |t: &str| UpdateApp {
            update_task: Some(t.into()),
            ..Default::default()
        };
        assert!(s.update(&id, set("nope")).is_err());
        assert!(s.update(&id, set("")).unwrap().spec.update_task.is_none());
        s.update(&id, tasks(&[("build", "echo built")])).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn task_with_restart_restarts_the_app() {
        let s = sup("taskrestart");
        let id = app(
            &s,
            "restarter",
            "ping -n 60 127.0.0.1 >nul",
            RestartPolicy::Never,
            0,
        );
        s.start(&id).unwrap();
        wait_for(&s, &id, AppState::Running, 10).await;
        let first = s.view(&id).unwrap().pid;
        s.run_task(
            &id,
            RunTask {
                name: Some("hello".into()),
                command: None,
                restart: true,
                start: false,
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let v = s.view(&id).unwrap();
            if v.state == AppState::Running && v.pid.is_some() && v.pid != first {
                break;
            }
            assert!(Instant::now() < deadline, "not restarted: {:?}", v.state);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        s.stop(&id).await.unwrap();
    }
}
