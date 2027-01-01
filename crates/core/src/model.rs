use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What to do when the app process ends without a Stop request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    /// Leave it stopped.
    Never,
    /// Restart when the exit code is not 0.
    #[default]
    OnFailure,
    /// Restart on any exit.
    Always,
}

impl RestartPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            RestartPolicy::Never => "never",
            RestartPolicy::OnFailure => "on-failure",
            RestartPolicy::Always => "always",
        }
    }
}

impl std::str::FromStr for RestartPolicy {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "never" => Ok(RestartPolicy::Never),
            "on-failure" => Ok(RestartPolicy::OnFailure),
            "always" => Ok(RestartPolicy::Always),
            o => Err(format!(
                "Restart policy \"{o}\" is not valid. Use never, on-failure or always."
            )),
        }
    }
}

fn yes() -> bool {
    true
}
fn five() -> u32 {
    5
}

/// A saved app definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppSpec {
    pub id: String,
    pub name: String,
    pub cwd: PathBuf,
    /// Command line run through `cmd.exe /d /s /c`.
    pub command: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Keys in `env` whose values are secret. Stored encrypted, masked in the UI.
    #[serde(default)]
    pub secrets: BTreeSet<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Start when the agent starts (on boot), unless the user stopped it.
    #[serde(default = "yes")]
    pub autostart: bool,
    #[serde(default)]
    pub restart: RestartPolicy,
    /// Restarts in a row before the app is marked Failed. 0 means no limit.
    #[serde(default = "five")]
    pub max_restarts: u32,
    /// One-off commands run on demand, e.g. a database migration.
    #[serde(default)]
    pub tasks: Vec<TaskSpec>,
    /// Kept but switched off: cannot start, never autostarts. The UI lists it apart.
    #[serde(default)]
    pub disabled: bool,
    /// Watch the output for errors while the app runs, and report them as an issue.
    #[serde(default = "yes")]
    pub watch_errors: bool,
    /// Env file read on every start, e.g. ".env.local". Relative to `cwd`, or absolute.
    /// Variables in `env` override the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// HTTP check while the app runs: a path on its port such as "/health", or a local
    /// `http://` URL. Any 2xx or 3xx answer within 5 seconds passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_check: Option<String>,
    /// Restart the app when the health check fails 3 times in a row.
    #[serde(default)]
    pub health_restart: bool,
    /// Saved task run before the app starts, e.g. "migrate". The app starts only when it
    /// succeeds. Runs on start, restart and agent start, never on a restart after a crash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_start: Option<String>,
    /// Bring the app to the new commits on its remote branch without being asked: "now", as
    /// soon as a background check finds them, or a local time of day such as "03:00". The
    /// agent does it: pull, install, build, migrate, restart. For a repository it cannot read,
    /// the desktop app does, as the signed-in user, while it runs.
    /// None: only when the user clicks Update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<String>,
    /// Stop the app before an update builds it, and start it again afterwards. For apps whose
    /// build writes over the files the running app serves, such as Next.js: building beside
    /// them would break the running app for the length of the build.
    #[serde(default)]
    pub stop_to_build: bool,
    /// The project's own update command, as a saved task. An update runs it after the pull,
    /// in place of the install, build and migrate tasks. None: Keeprun picks those steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_task: Option<String>,
    /// `update_task` puts the new code live itself, e.g. by swapping builds: Keeprun does not
    /// restart the app after it.
    #[serde(default)]
    pub update_self_restart: bool,
    /// The account the app and its tasks run as, as `account::parse` writes it. None:
    /// LocalSystem, the account of the service. Never read from the project's keeprun.json:
    /// a repository does not choose its own rights.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as: Option<String>,
    /// What the app took from its keeprun.json. None: the app does not follow the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Applied>,
}

/// The commands of the project's keeprun.json an app took over, as they stand in the file. An
/// update compares the file with them, and applies only what changed in the file since: a
/// command the user changed in Keeprun stays.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Applied {
    /// The mode whose commands were taken, when the file names commands per mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// "run", "install", "build", "migrate", "update" and the names of other tasks, with their
    /// commands.
    #[serde(default)]
    pub commands: BTreeMap<String, String>,
    /// The update command restarts the app itself.
    #[serde(default)]
    pub update_restarts: bool,
    /// What the tasks are for, by name, for those that say it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub about: BTreeMap<String, String>,
}

/// The variable of an app that holds a read-only access token for its Git repository, with which
/// the agent pulls a private one for an automatic update. Keeprun's own: the app and its tasks
/// do not get it.
pub const GIT_TOKEN: &str = "KEEPRUN_GIT_TOKEN";

/// Whether an `auto_update` value is "now" or a time of day "HH:MM".
pub fn valid_auto_update(v: &str) -> bool {
    v == "now" || time_of_day(v).is_some()
}

/// Hours and minutes of an "HH:MM" value.
pub fn time_of_day(v: &str) -> Option<(u8, u8)> {
    let (h, m) = v.split_once(':')?;
    let (h, m): (u8, u8) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60 && v.len() == 5).then_some((h, m))
}

/// A saved one-off command for an app. Runs in the app folder with the app environment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskSpec {
    pub name: String,
    pub command: String,
    /// What it is for, in the project's words. Shown next to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
}

/// Body of `POST /apps/{id}/tasks/run`: a saved task name or a command line.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunTask {
    pub name: Option<String>,
    pub command: Option<String>,
    /// When the task succeeds, restart the app, or start it if it ended or failed.
    #[serde(default)]
    pub restart: bool,
    /// When the task succeeds, start the app if it is not running, also one that was
    /// stopped or never started. For an install before the first start.
    #[serde(default)]
    pub start: bool,
}

/// The running or most recent task of an app.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskRun {
    /// Saved task name, or none for a one-off command.
    pub name: Option<String>,
    pub command: String,
    pub running: bool,
    /// Unix time in milliseconds.
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub exit_code: Option<i32>,
}

/// Body of `POST /apps`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewApp {
    pub name: String,
    pub cwd: PathBuf,
    pub command: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub secrets: BTreeSet<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "yes")]
    pub autostart: bool,
    #[serde(default)]
    pub restart: RestartPolicy,
    #[serde(default = "five")]
    pub max_restarts: u32,
    #[serde(default)]
    pub tasks: Vec<TaskSpec>,
    #[serde(default = "yes")]
    pub watch_errors: bool,
    #[serde(default)]
    pub env_file: Option<String>,
    /// Saved task an update runs in place of install, build and migrate.
    #[serde(default)]
    pub update_task: Option<String>,
    #[serde(default)]
    pub update_self_restart: bool,
    /// What was taken from the project's keeprun.json, so updates follow the file.
    #[serde(default)]
    pub project: Option<Applied>,
}

/// Body of `PATCH /apps/{id}`. Missing fields keep their value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateApp {
    pub name: Option<String>,
    pub cwd: Option<PathBuf>,
    pub command: Option<String>,
    pub env: Option<BTreeMap<String, String>>,
    pub secrets: Option<BTreeSet<String>>,
    pub tags: Option<Vec<String>>,
    pub autostart: Option<bool>,
    pub restart: Option<RestartPolicy>,
    pub max_restarts: Option<u32>,
    pub tasks: Option<Vec<TaskSpec>>,
    pub disabled: Option<bool>,
    pub watch_errors: Option<bool>,
    /// Env file to read on every start. An empty string unlinks it.
    pub env_file: Option<String>,
    /// Health check path or local URL. An empty string removes it.
    pub health_check: Option<String>,
    pub health_restart: Option<bool>,
    /// Saved task to run before every start. An empty string turns it off.
    pub before_start: Option<String>,
    /// "now", a time of day "HH:MM", or an empty string to turn automatic updates off.
    pub auto_update: Option<String>,
    pub stop_to_build: Option<bool>,
    /// Saved task an update runs in place of install, build and migrate. An empty string goes
    /// back to those.
    pub update_task: Option<String>,
    pub update_self_restart: Option<bool>,
    /// NetworkService, LocalService or a managed service account (`DOMAIN\name$`). An empty
    /// string goes back to LocalSystem.
    pub run_as: Option<String>,
    /// What was taken from the project's keeprun.json. Empty: the app no longer follows it.
    pub project: Option<Applied>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppState {
    Stopped,
    Starting,
    Running,
    Stopping,
    /// Ended and not restarted (policy says no).
    Exited,
    /// Waiting for the backoff delay before the next restart.
    Restarting,
    /// Crashed more than `max_restarts` times in a row.
    Failed,
}

impl AppState {
    /// A process exists or will exist soon.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            AppState::Starting | AppState::Running | AppState::Stopping | AppState::Restarting
        )
    }
}

impl std::fmt::Display for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            AppState::Stopped => "Stopped",
            AppState::Starting => "Starting",
            AppState::Running => "Running",
            AppState::Stopping => "Stopping",
            AppState::Exited => "Exited",
            AppState::Restarting => "Restarting",
            AppState::Failed => "Failed",
        };
        f.write_str(s)
    }
}

/// Live resource use of the whole process tree.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub processes: u32,
    /// TCP ports the tree is listening on.
    pub ports: Vec<u16>,
    /// Of those, the ports it listens on only at a loopback address (127.0.0.1, ::1): only
    /// this computer can open them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_only: Vec<u16>,
    /// The address other computers on the network reach the app at, for the ports not in
    /// `local_only`. None when the computer has no network address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_ip: Option<std::net::IpAddr>,
    /// The app's own port, the one to open: the port it is set to when it listens there,
    /// else the lowest port that is not a database's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_port: Option<u16>,
    /// Every port of `ports`, with the process that holds it and what it is for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<PortUse>,
    /// Every process of the tree with its own share, the largest memory first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tree: Vec<ProcUse>,
}

/// One process of an app's tree and what it uses.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProcUse {
    pub pid: u32,
    /// Executable file name, e.g. "chrome.exe". Empty when Windows does not say.
    pub name: String,
    /// Share of all processor cores, like the app's own `cpu_percent`.
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

/// A port the app's process tree listens on, and who holds it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PortUse {
    pub port: u16,
    pub pid: u32,
    /// Executable file name, e.g. "postgres.exe". Empty when Windows does not say.
    pub process: String,
    pub kind: PortKind,
    /// Only this computer can open it: every socket on it is at a loopback address.
    pub local_only: bool,
}

/// What a port of the app is for.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PortKind {
    /// The app's own port: its URL.
    App,
    /// A database the app starts as a child, e.g. an embedded Postgres.
    Database,
    /// Another port of the app's server runtime, e.g. a dev server's internal port.
    Internal,
    Other,
}

/// An app plus its live status, as returned by `GET /apps`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppView {
    #[serde(flatten)]
    pub spec: AppSpec,
    pub state: AppState,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    /// Unix time in milliseconds.
    pub started_at: Option<u64>,
    /// Restarts in a row since the last stable run.
    #[serde(default)]
    pub restarts: u32,
    /// Unix time in milliseconds of the next restart attempt.
    pub next_restart_at: Option<u64>,
    /// The port picked for `PORT=auto` on the current or last run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_port: Option<u16>,
    pub stats: Option<Stats>,
    /// The running or most recent task since the agent started.
    #[serde(default)]
    pub task: Option<TaskRun>,
    /// Errors in the output of the current run. Only while `watch_errors` is on.
    #[serde(default)]
    pub issue: Option<AppIssue>,
    /// State of the linked env file. None when the app has no env file.
    #[serde(default)]
    pub env_file_status: Option<EnvFileStatus>,
    /// Copies of the app running outside Keeprun, e.g. `npm run dev` in a terminal or
    /// started by a coding agent. Checked every 10 seconds. Starting the app ends them.
    #[serde(default)]
    pub outside: Vec<OutsideCopy>,
    /// Last health check of the current run. None without a check, before the first one, or
    /// when the app does not run.
    #[serde(default)]
    pub health: Option<HealthStatus>,
    /// The database seems to need migrating. None when nothing says so.
    #[serde(default)]
    pub migration: Option<MigrationStatus>,
    /// The build and the checked-out commit. None when the app has no build task or its
    /// folder is not in a Git repository.
    #[serde(default)]
    pub build: Option<BuildStatus>,
    /// The saved tasks an update runs, by step: "install", "build", "migrate" and "update".
    /// With "update", that one runs in place of the others.
    #[serde(default)]
    pub steps: BTreeMap<String, String>,
    /// The running or last update. None before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<crate::update::Run>,
    /// The commit of the last update that finished, or the one seen first. None in a fresh
    /// clone, and outside a Git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed: Option<String>,
    /// The checked-out commit is not the deployed one: an update has steps to run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub update_owed: bool,
    /// For an app with automatic updates, whether the agent does them itself. False: its Git
    /// cannot read the remote, so the desktop app does them while it runs. None before the
    /// first check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_updates: Option<bool>,
    /// The agent pulls the app's repository now, for an automatic update.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pulling: bool,
    /// The app runs, but not on the port it is set to: its command or code sets its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_mismatch: Option<PortMismatch>,
    /// Where a running app is in starting up. None when it does not run, or when it has no
    /// port and printed nothing that tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<RunPhase>,
    /// Things that will make a start or a task fail, found before anyone clicks. Checked
    /// every 10 seconds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<Notice>,
    /// Why the app is Failed when it did not crash its way there: the start itself failed, or
    /// the task set to run before it did. None after crashes in a row. Also set while the app
    /// is Restarting and has not come up since the agent started: it is tried every minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The folder, command or environment was changed since this run started, so the app
    /// still runs on the old ones until it restarts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart_needed: bool,
}

impl AppView {
    /// Nothing was installed or built in the app's folder yet, such as in a fresh clone: an
    /// update does that, and a start before it fails.
    pub fn not_set_up(&self) -> bool {
        (self.deployed.is_none() && self.update_owed)
            || self.build.as_ref().is_some_and(|b| b.never_built())
    }
}

/// Something about the app's folder, command, port or project file that will make a start or a
/// task fail, or leave a change without effect.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notice {
    pub kind: NoticeKind,
    /// What is wrong and what to do, as a sentence or two.
    pub text: String,
    /// A command that fixes it, to copy into a terminal. None when there is no single one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// The app folder is gone, or the account the agent runs as cannot reach it.
    FolderMissing,
    /// Every user of the computer can change the folder the agent runs programs from.
    FolderOpen,
    /// The account the app is set to run as cannot open its folder, or not change files in it.
    FolderAccess,
    /// Git refuses the repository for the account the agent runs as: another account owns it.
    GitOwner,
    /// The program a command starts with is not found for the account the agent runs as.
    ProgramMissing,
    /// Another program listens on the app's port.
    PortInUse,
    /// keeprun.json says something else than the app's settings, or is not valid.
    ProjectFile,
    /// An app that should update on its own cannot, or only while the desktop app runs.
    AutoUpdate,
    /// A saved secret cannot be read, e.g. after the data folder moved to another computer.
    SecretUnreadable,
}

/// Where a running app is: its process is up, but is it serving yet?
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RunPhase {
    /// The process runs, and its port does not answer yet.
    Starting,
    /// The start command makes a production build before it serves.
    Building,
    /// A dev server compiles, e.g. a page on its first request.
    Compiling,
    /// It listens on its port and compiles nothing.
    Ready,
}

impl RunPhase {
    /// The process is up, but it does not serve yet, or compiles.
    pub fn is_busy(self) -> bool {
        self != RunPhase::Ready
    }
}

impl std::fmt::Display for RunPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RunPhase::Starting => "starting",
            RunPhase::Building => "building",
            RunPhase::Compiling => "compiling",
            RunPhase::Ready => "ready",
        })
    }
}

/// An app set to one port that listens on others. Shown once it has lasted a few seconds,
/// so a server that opens a helper port first is not reported.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PortMismatch {
    /// The port the app is set to: PORT, or the free port picked for `PORT=auto`.
    pub wanted: u16,
    /// The ports it listens on instead.
    pub listening: Vec<u16>,
    /// What sets the other port, when Keeprun can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_by: Option<Pinned>,
}

/// A command, or an npm script it runs, that sets a port of its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pinned {
    /// The package.json script, e.g. "start". None when the app's command itself sets it.
    pub script: Option<String>,
    /// The command line or script body, e.g. "next start -H 0.0.0.0 -p 3000".
    pub text: String,
}

impl std::fmt::Display for Pinned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.script {
            Some(name) => write!(f, "the \"{name}\" script in package.json: {}", self.text),
            None => write!(f, "the command: {}", self.text),
        }
    }
}

/// Where the build stands against the code, for an app with a build task in a Git folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BuildStatus {
    /// The saved task that builds the app.
    pub task: String,
    /// The commit checked out now.
    pub commit: String,
    /// The commit the last build through Keeprun came from, or the one seen first. None when
    /// the app was never built.
    pub built_commit: Option<String>,
    /// Unix time in milliseconds of that build. None when nothing has been built yet.
    pub built_at: Option<u64>,
    /// The checked-out commit is not the built one: run the build task, then restart.
    pub stale: bool,
}

impl BuildStatus {
    /// Nothing was ever built in the app's folder, such as a fresh clone.
    pub fn never_built(&self) -> bool {
        self.stale && self.built_commit.is_none()
    }
}

/// Why Keeprun thinks an app's database needs migrating.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MigrationStatus {
    /// An output line of the current run that says so, e.g. "relation \"users\" does not
    /// exist". The strong signal.
    pub error: Option<String>,
    /// Migration files added since the last successful migrate run, relative to the app
    /// folder. The soft signal: a migration applied from a terminal also shows here.
    #[serde(default)]
    pub new_files: Vec<String>,
    /// Saved task that applies migrations. None when the app has none.
    pub task: Option<String>,
}

/// Result of the health check.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HealthStatus {
    pub ok: bool,
    /// e.g. "200 in 12 ms", "HTTP 503 from /health" or "Nothing answers on port 3000".
    pub detail: String,
    /// Unix time in milliseconds.
    pub checked_at: u64,
    /// Failed checks in a row.
    pub failures: u32,
}

/// A copy of an app running outside Keeprun.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutsideCopy {
    /// The topmost process of the copy that runs from the app folder.
    pub pid: u32,
    /// Its executable file name, e.g. "node.exe".
    pub name: String,
    /// Ports the copy listens on.
    pub ports: Vec<u16>,
}

/// The linked env file as the agent sees it. Keys only: values may be secret.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EnvFileStatus {
    /// Keys in the file now.
    pub keys: Vec<String>,
    /// PORT in the file, if any.
    pub port: Option<u16>,
    /// Keys added, removed or changed since the running process started. Empty when the
    /// app is not running or nothing changed.
    pub changed: Vec<String>,
    /// Why the file cannot be read, e.g. it was deleted.
    pub error: Option<String>,
}

/// Errors an app printed while it kept running, e.g. a dev server whose build broke.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppIssue {
    /// Unix time in milliseconds.
    pub first_at: u64,
    pub last_at: u64,
    /// Times the first error was printed.
    pub count: u32,
    /// The first error line.
    pub summary: String,
    /// Output around the first occurrence, with repeats removed.
    pub excerpt: Vec<String>,
    /// A cause Keeprun recognises in the error, with a fix it can offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<IssueHint>,
}

/// A cause Keeprun recognises in an app's error output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueHint {
    /// The app could not bind its port because Windows reserves it (an excluded port range,
    /// usually held for Hyper-V or WSL). Setting PORT to `auto` gets around it.
    ReservedPort,
}

/// The PORT value that makes Keeprun pick a free port on every start.
pub const AUTO_PORT: &str = "auto";

/// Whether PORT in `env` asks for an automatically chosen port.
pub fn wants_auto_port(env: &BTreeMap<String, String>) -> bool {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PORT"))
        .is_some_and(|(_, v)| v.trim().eq_ignore_ascii_case(AUTO_PORT))
}

/// Body of `GET /apps/{id}/issue`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueReport {
    pub issue: Option<AppIssue>,
    /// Text for a coding agent, when there is an issue.
    pub prompt: Option<String>,
    /// Text for a coding agent, when the app ignores its port or listens only on this
    /// computer. Missing from agents before 0.7.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_prompt: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    Added,
    ConfigChanged,
    Started,
    StartFailed,
    Stopped,
    Exited,
    Crashed,
    Restarted,
    Failed,
    TaskStarted,
    TaskFinished,
    TaskFailed,
    Updated,
    UpdateFailed,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Added => "added",
            EventKind::ConfigChanged => "config-changed",
            EventKind::Started => "started",
            EventKind::StartFailed => "start-failed",
            EventKind::Stopped => "stopped",
            EventKind::Exited => "exited",
            EventKind::Crashed => "crashed",
            EventKind::Restarted => "restarted",
            EventKind::Failed => "failed",
            EventKind::TaskStarted => "task-started",
            EventKind::TaskFinished => "task-finished",
            EventKind::TaskFailed => "task-failed",
            EventKind::Updated => "updated",
            EventKind::UpdateFailed => "update-failed",
        }
    }

    /// The kind `as_str` wrote.
    pub fn parse(s: &str) -> Option<Self> {
        serde_json::from_value(s.into()).ok()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub app_id: String,
    /// Unix time in milliseconds.
    pub ts: u64,
    pub kind: EventKind,
    pub message: String,
    /// The Windows account whose request caused the event, over the agent's pipe. None for
    /// what the agent did on its own, and for requests made with the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

/// How long a port handed out by `free_port` stays held for the caller.
pub const PORT_HOLD_SECS: u64 = 300;

/// Ask for a free port for a server a coding agent starts itself (tests, a scratch server).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FreePortRequest {
    /// The port to use when it is free, e.g. the one the project usually takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer: Option<u16>,
    /// Who the port is for, shown by `keeprun ports`: usually the caller's folder.
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// A free port, held for `hold_secs` so no other caller gets it while the server starts.
/// RigSweep's `free_port` answers with the same fields, so agent instructions work with
/// either; change them in both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreePort {
    pub port: u16,
    /// Unix time in seconds when the hold ends.
    pub held_until: u64,
    pub hold_secs: u64,
    /// Who handed it out: "keeprun" or "rigsweep".
    pub source: String,
}

/// A process listening on a TCP port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortHolder {
    pub port: u16,
    pub pid: u32,
    /// Executable name, e.g. "node.exe". Empty when Windows does not say.
    pub process: String,
    /// The addresses it listens at, e.g. ["0.0.0.0", "::"].
    pub addresses: Vec<String>,
    /// Only this computer can open it: every address is loopback.
    pub local_only: bool,
    /// The Keeprun app whose process tree holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The app's folder. Only for Keeprun apps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
}

/// A port `free_port` handed out that is still held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldPort {
    pub port: u16,
    /// Unix time in seconds when the hold ends.
    pub held_until: u64,
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Who listens on which port, and the ports held for callers of `free_port`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortsReport {
    pub listening: Vec<PortHolder>,
    pub held: Vec<HeldPort>,
    /// The range Windows keeps for itself that holds the port asked about, usually for Hyper-V
    /// or WSL. Nothing listens on it, and no program can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved: Option<(u16, u16)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
    System,
}

/// What a line of output reports, judged by its text. stderr alone says nothing: npm, Next.js
/// and many other tools print notices, warnings and progress there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// An error, or a line of the stack trace or code frame under one.
    Error,
    Warn,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogLine {
    /// Unix time in milliseconds.
    pub ts: u64,
    pub stream: Stream,
    pub text: String,
    /// Output of a task rather than the app itself.
    #[serde(default, skip_serializing_if = "is_false")]
    pub task: bool,
    /// Error or warning, by the text of the line. Null for other lines. Always sent, so a
    /// client can tell it from an older agent that did not set it.
    #[serde(default)]
    pub level: Option<LogLevel>,
    /// The first line of a run, or of a task when `task` is set. A log view drops the output of
    /// the run, or the task, it showed before this line.
    #[serde(default, skip_serializing_if = "is_false")]
    pub new_run: bool,
}

/// The lines of the current run: the app's, and those of tasks that ran since it began, such as
/// the task before start. `lines` is a feed, oldest first, with the last task of any age in it.
pub fn current_run(lines: &[LogLine]) -> Vec<&LogLine> {
    let start = lines
        .iter()
        .rposition(|l| l.new_run && !l.task)
        .unwrap_or(0);
    lines
        .iter()
        .enumerate()
        .filter(|(i, l)| !l.task || *i >= start)
        .map(|(_, l)| l)
        .collect()
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Response of `GET /health`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub ok: bool,
    pub env: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

/// Format a Unix millisecond timestamp as UTC, like `2026-11-11 18:58:25Z`.
pub fn format_utc(ts: u64) -> String {
    let secs = ts / 1000;
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    let (y, mo, d) = civil_from_days((secs / 86400) as i64);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}Z")
}

/// Days since 1970-01-01 to (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Turn a display name into a URL safe id: "HR Portal" becomes "hr-portal".
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Parse `.env` text into key/value pairs. Supports comments, `export`, and quoted values.
pub fn parse_dotenv(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            // Never quote the line: it can hold a secret, and this message is logged and
            // returned by the API.
            return Err(format!("Line {} is not KEY=VALUE.", i + 1));
        };
        let k = k.trim();
        if k.is_empty()
            || !k
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
        {
            return Err(format!(
                "Line {} has an invalid key. Use letters, digits, _ . and -.",
                i + 1
            ));
        }
        let v = v.trim();
        let v = if v.len() >= 2
            && ((v.starts_with('"') && v.ends_with('"'))
                || (v.starts_with('\'') && v.ends_with('\'')))
        {
            v[1..v.len() - 1].to_string()
        } else {
            // Strip a trailing comment on unquoted values.
            v.split(" #").next().unwrap_or("").trim().to_string()
        };
        out.insert(k.to_string(), v);
    }
    Ok(out)
}

/// Read and parse an app's linked env file. `file` is relative to `cwd`, or absolute.
/// A UTF-8 byte order mark is dropped: Windows editors often write one.
pub fn read_env_file(cwd: &Path, file: &str) -> Result<BTreeMap<String, String>, String> {
    let path = cwd.join(file);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("{file} does not exist in {}.", cwd.display())
        } else {
            format!("Cannot read {file}: {e}")
        }
    })?;
    parse_dotenv(text.strip_prefix('\u{feff}').unwrap_or(&text)).map_err(|e| format!("{file}: {e}"))
}

/// Keys whose value differs between two env maps, including added and removed keys.
pub fn changed_keys(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> Vec<String> {
    let mut keys: Vec<String> = a
        .keys()
        .chain(b.keys())
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// Key names that usually hold secrets. Used to pre-mark imported values.
pub fn looks_secret(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    [
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "TOKEN",
        "API_KEY",
        "APIKEY",
        "PRIVATE",
        "CONNECTION_STRING",
        "CREDENTIAL",
    ]
    .iter()
    .any(|w| k.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_names() {
        assert_eq!(slugify("HR Portal"), "hr-portal");
        assert_eq!(slugify("  sales_api v2 "), "sales-api-v2");
        assert_eq!(slugify("!!!"), "");
    }

    #[test]
    fn dotenv() {
        let env = parse_dotenv("# c\nPORT=3000\nexport A = \"x y\"\nB='q' \nC=1 # note\nEMPTY=\n")
            .unwrap();
        assert_eq!(env["PORT"], "3000");
        assert_eq!(env["A"], "x y");
        assert_eq!(env["B"], "q");
        assert_eq!(env["C"], "1");
        assert_eq!(env["EMPTY"], "");
        assert!(parse_dotenv("nope").is_err());
        // A malformed line is never quoted back: it may be a pasted secret.
        let e = parse_dotenv("A=1\nsk_live_SECRET\n").unwrap_err();
        assert_eq!(e, "Line 2 is not KEY=VALUE.");
        let e = parse_dotenv("pass word hunter2=x\n").unwrap_err();
        assert!(!e.contains("hunter2"), "{e}");
    }

    #[test]
    fn secrets() {
        assert!(looks_secret("DB_PASSWORD"));
        assert!(looks_secret("stripe_api_key"));
        assert!(!looks_secret("PORT"));
    }

    #[test]
    fn spec_defaults() {
        let s: AppSpec =
            serde_json::from_str(r#"{"id":"a","name":"a","cwd":"C:\\","command":"x"}"#).unwrap();
        assert!(s.autostart);
        assert_eq!(s.restart, RestartPolicy::OnFailure);
        assert_eq!(s.max_restarts, 5);
        assert!(s.watch_errors);
    }

    #[test]
    fn utc() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(format_utc(1_709_210_096_000), "2024-02-29 12:34:56Z");
    }
}
