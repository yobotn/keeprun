//! `keeprun` command line client. Talks to the local agent API.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use keeprun_core::client::{AgentError, Method, StatusCode};
use keeprun_core::detect;
use keeprun_core::model::{
    looks_secret, parse_dotenv, AppState, AppView, Event, FreePort, FreePortRequest, Health,
    IssueReport, LogLine, NewApp, PortsReport, RestartPolicy, RunPhase, RunTask, Stream, TaskSpec,
    UpdateApp,
};
use keeprun_core::{ports, update, Env, Settings};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use tokio_tungstenite::tungstenite::Message;

/// `--port`: a number, `auto` for a free port on every start, or 0 to remove PORT.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PortArg {
    Fixed(u16),
    Auto,
    Remove,
}

impl PortArg {
    /// The PORT value to save, or None to remove it.
    fn value(&self) -> Option<String> {
        match self {
            PortArg::Fixed(p) => Some(p.to_string()),
            PortArg::Auto => Some(keeprun_core::model::AUTO_PORT.into()),
            PortArg::Remove => None,
        }
    }
}

fn parse_port(s: &str) -> Result<PortArg, String> {
    let s = s.trim();
    if s.eq_ignore_ascii_case(keeprun_core::model::AUTO_PORT) {
        return Ok(PortArg::Auto);
    }
    match s.parse::<u16>() {
        Ok(0) => Ok(PortArg::Remove),
        Ok(p) => Ok(PortArg::Fixed(p)),
        Err(_) => Err("expected a port number from 1 to 65535, auto, or 0".into()),
    }
}

#[derive(Parser)]
#[command(
    name = "keeprun",
    version,
    about = "Run and manage internal apps on Windows"
)]
struct Cli {
    /// Environment: dev or prod. Defaults to KEEPRUN_ENV, then to dev for debug builds and
    /// prod for release builds.
    #[arg(long, global = true)]
    env: Option<Env>,
    /// Print JSON instead of tables.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the app in this folder: state, URL, errors, and whether its database needs
    /// migrating. Outside an app folder: the agent and the active environment.
    Status {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
    },
    /// List apps with status, CPU, memory and ports.
    #[command(alias = "ls")]
    List,
    /// Show what Keeprun detects in a folder.
    Detect {
        /// Folder. Defaults to the current folder.
        dir: Option<PathBuf>,
        /// Mode to show the commands of, when keeprun.json names commands per mode.
        /// Defaults to the mode set with `keeprun mode`.
        #[arg(long)]
        mode: Option<String>,
    },
    /// Write keeprun.json for a project, from what Keeprun detects.
    Init {
        /// Folder. Defaults to the current folder.
        dir: Option<PathBuf>,
    },
    /// Check that a project is ready to run under Keeprun, before it ships. Exits with code 1
    /// when there is a problem.
    Check {
        /// Folder. Defaults to the current folder.
        dir: Option<PathBuf>,
        /// Also clone the last commit into a temporary folder, install, build and start it
        /// there. Removed again at the end.
        #[arg(long)]
        fresh: bool,
        /// With --fresh: env file with test values, for an app that cannot start without some.
        #[arg(long, requires = "fresh")]
        env_file: Option<PathBuf>,
        /// With --fresh: seconds the app may take until it listens on its port.
        #[arg(long, requires = "fresh", default_value_t = 180)]
        timeout: u64,
        /// When keeprun.json names commands per mode: the mode to check. Defaults to the mode
        /// set with `keeprun mode`.
        #[arg(long)]
        mode: Option<String>,
    },
    /// Add an app from a folder, or clone it from a Git URL first. Without a command, the
    /// project's keeprun.json or the best detected command is used.
    ///
    /// Examples:
    ///   keeprun add --cwd C:\Users\me\apps\hr-portal --start
    ///   keeprun add web --cwd C:\Users\me\apps\web -e PORT=3001 -- npm run start
    ///   keeprun add https://github.com/acme/hr-portal.git --branch main --start
    Add {
        /// App name, or a Git URL to clone (https or git@). The name defaults to the detected
        /// name.
        #[arg(value_name = "NAME | URL")]
        name: Option<String>,
        /// App name, after a Git URL.
        #[arg(value_name = "NAME")]
        url_name: Option<String>,
        /// App folder. Defaults to the current folder.
        #[arg(long, conflicts_with = "dir")]
        cwd: Option<PathBuf>,
        /// With a Git URL: the folder to clone into. Defaults to <clone folder>\<repo name>.
        /// Set the clone folder with `keeprun clone-dir` or in the desktop app's Preferences.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// With a Git URL: the branch to check out. Defaults to the remote's default branch.
        #[arg(long)]
        branch: Option<String>,
        /// Environment variable as KEY=VALUE. Repeat for more.
        #[arg(short = 'e', long = "set")]
        vars: Vec<String>,
        /// Env file the agent reads on every start, e.g. .env.local. A bare name is looked up
        /// in the app folder. By default the folder's .env is linked, or else its first other
        /// .env.* file that is not a template such as .env.example.
        #[arg(long, conflicts_with = "no_env_file")]
        env_file: Option<PathBuf>,
        /// Do not link an env file.
        #[arg(long)]
        no_env_file: bool,
        /// Tag for grouping. Repeat for more.
        #[arg(short, long = "tag")]
        tags: Vec<String>,
        /// Restart policy: never, on-failure, always.
        #[arg(long, default_value = "on-failure")]
        restart: RestartPolicy,
        /// Do not start this app when the agent starts.
        #[arg(long)]
        no_autostart: bool,
        /// Start it right after adding.
        #[arg(long)]
        start: bool,
        /// Port the app listens on. Sets PORT. "auto" picks a free port on every start.
        /// Defaults to the detected port.
        #[arg(long, value_parser = parse_port)]
        port: Option<PortArg>,
        /// When keeprun.json names commands per mode, e.g. demo and production: the mode to
        /// add the app in. Defaults to the mode set with `keeprun mode`.
        #[arg(long)]
        mode: Option<String>,
        /// Command line that starts the app.
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Change app settings.
    Set {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        command: Option<String>,
        /// never, on-failure or always.
        #[arg(long)]
        restart: Option<RestartPolicy>,
        /// Restarts in a row before giving up. 0 means no limit.
        #[arg(long)]
        max_restarts: Option<u32>,
        /// Start with the agent: true or false.
        #[arg(long)]
        autostart: Option<bool>,
        /// Replace tags (comma separated).
        #[arg(long)]
        tags: Option<String>,
        /// Port the app listens on. Sets PORT. "auto" picks a free port on every start, 0
        /// removes it.
        #[arg(long, value_parser = parse_port)]
        port: Option<PortArg>,
        /// Watch the output for errors: true or false.
        #[arg(long)]
        watch_errors: Option<bool>,
        /// Env file read on every start, e.g. .env.local. "none" unlinks it.
        #[arg(long)]
        env_file: Option<String>,
        /// HTTP health check while the app runs: a path on its port such as /health, or a
        /// local http:// URL. "none" removes it.
        #[arg(long, value_name = "PATH")]
        health: Option<String>,
        /// Restart the app when the health check fails 3 times in a row: true or false.
        #[arg(long)]
        health_restart: Option<bool>,
        /// Saved task to run before every start, e.g. migrate. The app starts only when it
        /// succeeds. Not run on restarts after a crash. "none" turns it off.
        #[arg(long, value_name = "TASK")]
        before_start: Option<String>,
        /// Update the app on its own when its remote branch has new commits: "now" (as soon as
        /// the desktop app's check finds them), a time of day such as 03:00, or "none". Needs
        /// the desktop app running, which does the pull as you.
        #[arg(long, value_name = "WHEN")]
        auto_update: Option<String>,
        /// Stop the app before an update builds it, and start it again afterwards: true or
        /// false. For apps whose build writes over the files they serve, such as Next.js.
        #[arg(long)]
        stop_to_build: Option<bool>,
        /// Saved task that is the project's own update command. An update pulls, then runs it
        /// in place of the install, build and migrate tasks. "none" goes back to those.
        #[arg(long, value_name = "TASK")]
        update_task: Option<String>,
        /// The update command restarts the app itself, so Keeprun does not: true or false.
        #[arg(long)]
        update_self_restart: Option<bool>,
        /// Windows account the app and its tasks run as, instead of LocalSystem:
        /// NetworkService, LocalService or a managed service account (DOMAIN\name$). "none"
        /// goes back to LocalSystem.
        #[arg(long, value_name = "ACCOUNT")]
        run_as: Option<String>,
        /// Use what the project's keeprun.json says now: the start command, the tasks it names
        /// and the update command. Tasks of your own stay, and so does the port.
        #[arg(long, conflicts_with_all = ["command", "cwd", "update_task", "update_self_restart"])]
        from_file: bool,
        /// With --from-file, when it names commands per mode: the mode to use. Defaults to
        /// the one the app runs in now.
        #[arg(long, requires = "from_file")]
        mode: Option<String>,
    },
    /// Show, set or remove environment variables.
    Env {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// KEY=VALUE to set. Repeat for more.
        #[arg(short = 'e', long = "set")]
        set: Vec<String>,
        /// Mark the keys set in this call as secret.
        #[arg(long)]
        secret: bool,
        /// KEY to remove. Repeat for more.
        #[arg(long)]
        unset: Vec<String>,
        /// Import a .env file.
        #[arg(long)]
        import: Option<PathBuf>,
        /// Print secret values instead of masking them.
        #[arg(long)]
        reveal: bool,
    },
    /// Remove a stopped app.
    #[command(alias = "rm")]
    Remove { app: String },
    /// Start an app and wait until it runs. Prints its URL, or the errors of the run.
    ///
    /// Examples:
    ///   kr start
    ///   kr start hr-portal
    Start {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Return without waiting for the app to run.
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop an app and its process tree.
    Stop {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
    },
    /// Restart an app and wait until it runs. Prints its URL, or the errors of the new run.
    ///
    /// Examples:
    ///   kr restart
    ///   kr restart the app
    ///   kr restart hr-portal
    Restart {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Return without waiting for the app to run.
        #[arg(long)]
        no_wait: bool,
    },
    /// Apply database migrations: run the app's migrate task, then restart the app.
    ///
    /// The migrate task is the saved task named migrate, or else the first one whose name or
    /// command applies migrations (prisma migrate deploy, manage.py migrate, alembic upgrade,
    /// dotnet ef database update). Tasks that create, reset or roll back migrations are never
    /// picked.
    ///
    /// Examples:
    ///   kr migrate
    ///   kr migrate hr-portal --no-restart
    ///   kr migrate --dismiss
    Migrate {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Migrate, but leave the app running as it is.
        #[arg(long)]
        no_restart: bool,
        /// Run nothing: the database is up to date, e.g. migrated from a terminal. Clears the
        /// "migration needed" notice.
        #[arg(long, conflicts_with = "no_restart")]
        dismiss: bool,
    },
    /// Show app logs.
    Logs {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Keep streaming new lines.
        #[arg(short, long)]
        follow: bool,
        /// Number of recent lines to show.
        #[arg(short = 'n', long, default_value_t = 200)]
        tail: usize,
        /// Show the run before the current one, e.g. to see why it crashed.
        #[arg(short, long, conflicts_with = "follow")]
        previous: bool,
    },
    /// Show errors an app printed while running, as a prompt for a coding agent.
    ///
    /// Examples:
    ///   keeprun issue hr-portal
    ///   keeprun issue hr-portal --clear
    Issue {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Forget the current issue. A new error starts a new one.
        #[arg(long)]
        clear: bool,
    },
    /// Show recent events for one app, or all apps.
    Events {
        app: Option<String>,
        #[arg(short = 'n', long, default_value_t = 30)]
        limit: u32,
    },
    /// List, add or remove an app's saved tasks (one-off commands such as migrations).
    ///
    /// Examples:
    ///   keeprun tasks hr-portal
    ///   keeprun tasks hr-portal --add migrate -- npm run db:migrate
    ///   keeprun tasks hr-portal --rm migrate
    Tasks {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Save a task with this name. The command follows --.
        #[arg(long, value_name = "NAME", conflicts_with = "rm")]
        add: Option<String>,
        /// Remove the saved task with this name.
        #[arg(long, value_name = "NAME")]
        rm: Option<String>,
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Run a saved task, or a one-off command, in the app folder with the app environment.
    /// Shows the output and exits with the task's exit code. Ctrl+C stops the task.
    ///
    /// Examples:
    ///   keeprun run hr-portal migrate
    ///   keeprun run hr-portal -- npm run seed
    ///   kr run seed               (the app in the current folder)
    Run {
        /// App id, then the saved task name. The app defaults to the one whose folder holds
        /// the current folder. See `keeprun tasks <app>`.
        #[arg(value_name = "APP TASK")]
        words: Vec<String>,
        /// Start the task and return without waiting for it.
        #[arg(long)]
        no_wait: bool,
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Bring an app to the newest code: fast-forward its Git branch, then run what the change
    /// needs, in order: the install task when a dependency list changed, the build task when
    /// the app has one, the migrate task when a migration changed, and a restart when the app
    /// runs. Stops at the first step that fails, and the app keeps running as it was. Never
    /// merges, never commits, never pushes.
    ///
    /// Examples:
    ///   keeprun update hr-portal
    ///   keeprun update hr-portal --no-restart
    #[command(alias = "pull")]
    Update {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Pull, install, build and migrate, but leave the app running as it is.
        #[arg(long)]
        no_restart: bool,
        /// Do not run the migrate task when migrations changed.
        #[arg(long)]
        no_migrate: bool,
    },
    /// Get a free port for a server you start yourself (tests, a scratch server). Prints only
    /// the number. Keeprun holds it for 5 minutes, so no other agent, and no PORT=auto app,
    /// gets it while your server starts. Ports Keeprun apps are set to are skipped.
    ///
    /// Examples:
    ///   $env:PORT = kr port; npm run dev
    ///   kr port --prefer 5173
    ///   kr port --json
    Port {
        /// Use this port when it is free.
        #[arg(long)]
        prefer: Option<u16>,
        /// Who the port is for, shown by `keeprun ports`. Defaults to the current folder's name.
        #[arg(long = "for", value_name = "LABEL")]
        label: Option<String>,
    },
    /// Show who listens on which port: process, PID, address and the Keeprun app, plus the
    /// ports `keeprun port` is holding.
    ///
    /// Examples:
    ///   keeprun ports
    ///   keeprun ports 3000
    Ports {
        /// Only this port.
        port: Option<u16>,
    },
    /// Tell coding agents in an app folder to use Keeprun: adds a short note to its CLAUDE.md
    /// or AGENTS.md (restart with `kr restart`, migrate with `kr migrate`, never start the app
    /// themselves), and adds the keeprun and free-port skills and the Keeprun MCP server to
    /// Claude Code when it is installed.
    ///
    /// Examples:
    ///   kr agent-setup
    ///   kr agent-setup hr-portal --no-mcp
    #[command(alias = "setup-agent")]
    AgentSetup {
        /// App id. Defaults to the app whose folder holds the current folder.
        app: Vec<String>,
        /// Do not add the MCP server to Claude Code. The note and the skills are still added.
        #[arg(long)]
        no_mcp: bool,
    },
    /// Print what coding agents are told about Keeprun: the rules of the keeprun skill, as this
    /// Keeprun knows them. Works without the agent.
    ///
    /// Examples:
    ///   kr guide
    ///   kr guide --check 1a2b3c4d5e6f
    Guide {
        /// The rules hash a skill was made with. Prints `Up to date.` when it matches; else
        /// says the skill is out of date, prints the current rules and exits with code 1.
        #[arg(long, value_name = "HASH")]
        check: Option<String>,
    },
    /// Show or set the folder where `keeprun add <url>` clones apps. Each clone goes to
    /// <folder>\<repo name>. Shared with the desktop app's Preferences.
    ///
    /// Examples:
    ///   keeprun clone-dir
    ///   keeprun clone-dir C:\Users\me\apps
    CloneDir {
        /// New folder. "default" goes back to %USERPROFILE%\apps.
        dir: Option<String>,
    },
    /// Show or set the mode new apps are added in when a project's keeprun.json names
    /// commands per mode, e.g. "run": {"demo": "npm run dev", "production": "start.cmd"}.
    /// Shared with the desktop app and the MCP server.
    ///
    /// Examples:
    ///   keeprun mode demo
    ///   keeprun mode none
    Mode {
        /// Mode name. "none" removes it: such projects then need --mode each time.
        mode: Option<String>,
    },
    /// Run a saved task of the app in the current folder, as `kr run <task>` does.
    #[command(external_subcommand)]
    Task(Vec<String>),
    /// Run an MCP server over stdio, so coding agents check status, read logs and restart
    /// apps with typed tools. Tools default to the app in the current folder.
    ///
    /// Add it to Claude Code:
    ///   claude mcp add --scope user keeprun -- keeprun mcp
    Mcp {
        /// Only read status, logs, errors and events. No start, stop, restart or migrate.
        #[arg(long)]
        read_only: bool,
        /// Also allow running saved tasks (build, migrate, test) and adding apps, which runs
        /// the commands a project's keeprun.json names.
        #[arg(long)]
        allow_tasks: bool,
    },
}

mod fresh;
mod mcp;

/// Unix time in milliseconds.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The agent, over its named pipe. Windows checks the account; no token is read or sent.
struct Client {
    settings: Settings,
}

impl Client {
    fn new(settings: Settings) -> Result<Self> {
        Ok(Client { settings })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl serde::Serialize>,
    ) -> Result<Option<T>> {
        let body = body.map(serde_json::to_vec).transpose()?;
        let res = keeprun_core::client::request(&self.settings, method, path, body)
            .await
            .map_err(|e| self.agent_error(e))?;
        if res.status == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        if !res.status.is_success() {
            bail!("{}", res.error());
        }
        Ok(Some(
            serde_json::from_slice(&res.body).context("Unexpected response from the agent")?,
        ))
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.call(Method::GET, path, None::<&()>)
            .await?
            .context("Empty response")
    }

    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T> {
        self.call(method, path, Some(body))
            .await?
            .context("Empty response")
    }

    /// Wait for a start to settle: running with a port, or not active. Up to 20 seconds, and
    /// as long as a task that runs before start keeps going, up to 10 minutes.
    pub(crate) async fn settle(&self, id: &str) -> Result<AppView> {
        let started = std::time::Instant::now();
        let mut waited = std::time::Duration::ZERO;
        let mut last = None;
        while waited < std::time::Duration::from_secs(20)
            && started.elapsed() < std::time::Duration::from_secs(600)
        {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let a: AppView = self.get(&format!("/apps/{}", enc(id))).await?;
            let listening = a.stats.as_ref().is_some_and(|s| !s.ports.is_empty());
            let prestart = a.state == AppState::Starting
                && a.pid.is_none()
                && a.task.as_ref().is_some_and(|t| t.running);
            if !prestart {
                waited += std::time::Duration::from_millis(500);
            }
            let done = match a.state {
                AppState::Running => {
                    listening || a.issue.is_some() || waited >= std::time::Duration::from_secs(10)
                }
                AppState::Starting | AppState::Stopping => false,
                _ => true,
            };
            if done {
                return Ok(a);
            }
            last = Some(a);
        }
        last.context("The app did not answer.")
    }

    fn unreachable(&self) -> anyhow::Error {
        self.agent_error(AgentError::NotRunning)
    }

    fn agent_error(&self, e: AgentError) -> anyhow::Error {
        match e {
            AgentError::NotRunning => anyhow::anyhow!(
                "Cannot reach the {} agent. Start it with `keeprun-agent run` or start the service.",
                self.settings.env
            ),
            e => anyhow::anyhow!("{e}"),
        }
    }

    /// The live log stream of an app.
    async fn logs(
        &self,
        app: &str,
    ) -> Result<tokio_tungstenite::WebSocketStream<tokio::net::windows::named_pipe::NamedPipeClient>>
    {
        keeprun_core::client::websocket(&self.settings, &format!("/apps/{}/logs", enc(app)))
            .await
            .map_err(|e| match e {
                Ok(s) if s == StatusCode::NOT_FOUND => {
                    anyhow::anyhow!("No app with id \"{app}\". Run `keeprun list` to see app ids.")
                }
                Ok(s) => anyhow::anyhow!("The agent refused the log stream: {s}"),
                Err(e) => self.agent_error(e),
            })
    }
}

/// Words that may surround an app id, so `kr restart the app` works as `kr restart`.
const FILLER: &[&str] = &[
    "the", "this", "my", "app", "it", "please", "now", "again", "here", "server", "service",
];

/// The app whose folder is the current folder or holds it. The deepest wins. Two apps may run
/// from one folder: then none is picked for the user.
pub(crate) fn owner<'a>(apps: &'a [AppView], cwd: &std::path::Path) -> Result<Option<&'a AppView>> {
    match owners(apps, cwd)[..] {
        [] => Ok(None),
        [a] => Ok(Some(a)),
        ref many => bail!(
            "More than one app runs from {}. Name one: {}.",
            many[0].spec.cwd.display(),
            many.iter()
                .map(|a| a.spec.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The apps of the deepest folder that is the current folder or holds it.
pub(crate) fn owners<'a>(apps: &'a [AppView], cwd: &std::path::Path) -> Vec<&'a AppView> {
    let key = |p: &std::path::Path| {
        let mut s = p.to_string_lossy().replace('/', "\\").to_lowercase();
        if !s.ends_with('\\') {
            s.push('\\');
        }
        s
    };
    let here = key(cwd);
    let depth = |a: &AppView| key(&a.spec.cwd).len();
    let holds = |a: &&AppView| here.starts_with(&key(&a.spec.cwd));
    let deepest = apps.iter().filter(holds).map(depth).max();
    apps.iter()
        .filter(holds)
        .filter(|a| Some(depth(a)) == deepest)
        .collect()
}

/// The app with the id `word`, or else the only one with that name.
fn find<'a>(apps: &'a [AppView], word: &str) -> Result<Option<&'a AppView>> {
    if let Some(a) = apps.iter().find(|a| a.spec.id.eq_ignore_ascii_case(word)) {
        return Ok(Some(a));
    }
    let named: Vec<&AppView> = apps
        .iter()
        .filter(|a| a.spec.name.eq_ignore_ascii_case(word))
        .collect();
    match named[..] {
        [] => Ok(None),
        [a] => Ok(Some(a)),
        _ => bail!(
            "More than one app is named \"{word}\". Use the id: {}.",
            named
                .iter()
                .map(|a| a.spec.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The id of the app `word` names. Never the app of the current folder: for commands where a
/// wrong guess does harm.
async fn named(c: &Client, word: &str) -> Result<String> {
    let apps: Vec<AppView> = c.get("/apps").await?;
    match find(&apps, word)? {
        Some(a) => Ok(a.spec.id.clone()),
        None => bail!("No app with id \"{word}\". Run `keeprun list` to see app ids."),
    }
}

/// `v` for `--json`: secret values are masked, as everywhere else. `kr env --reveal` shows them.
fn masked(mut v: AppView) -> AppView {
    for (k, value) in v.spec.env.iter_mut() {
        if v.spec.secrets.contains(k) {
            *value = MASK.into();
        }
    }
    v
}

const MASK: &str = "********";

fn print_json(v: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// The app named by the first word, or else the app in the current folder, and the words
/// left over. Filler words such as "the app" are skipped.
async fn target(c: &Client, words: &[String]) -> Result<(AppView, Vec<String>)> {
    let apps: Vec<AppView> = c.get("/apps").await?;
    let words: Vec<&String> = words
        .iter()
        .filter(|w| {
            !FILLER.contains(&w.to_lowercase().as_str()) || !matches!(find(&apps, w), Ok(None))
        })
        .collect();
    let first = words.first().map(|w| find(&apps, w)).transpose()?.flatten();
    if let Some(a) = first {
        return Ok((
            a.clone(),
            words[1..].iter().map(|w| w.to_string()).collect(),
        ));
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let ids = || {
        if apps.is_empty() {
            "none yet, add one with: keeprun add --cwd <folder>".to_string()
        } else {
            apps.iter()
                .map(|a| a.spec.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    };
    match owner(&apps, &cwd)? {
        Some(a) => Ok((a.clone(), words.iter().map(|w| w.to_string()).collect())),
        None if words.is_empty() => bail!(
            "No app runs from {}. Name one, e.g. kr restart <app>. Apps: {}.",
            cwd.display(),
            ids()
        ),
        None => bail!("No app with id \"{}\". Apps: {}.", words[0], ids()),
    }
}

/// The one app the words name. Words left over are an error.
async fn one(c: &Client, words: &[String]) -> Result<AppView> {
    let (a, rest) = target(c, words).await?;
    if let Some(w) = rest.first() {
        bail!(
            "No app with id \"{w}\". Run `keeprun list` to see app ids, or leave it out to use {}.",
            a.spec.id
        );
    }
    Ok(a)
}

fn url(a: &AppView) -> Option<String> {
    keeprun_core::ports::main_port(a).map(|p| format!("http://localhost:{p}"))
}

/// What the migration notice says, in one line.
fn migration_text(a: &AppView) -> Option<String> {
    let m = a.migration.as_ref()?;
    let why = match (&m.error, m.new_files.len()) {
        (Some(e), _) => format!("the app printed: {e}"),
        (None, 1) => format!("new migration {}", m.new_files[0]),
        (None, n) => format!("{n} new migrations, e.g. {}", m.new_files[0]),
    };
    let fix = match &m.task {
        Some(_) => format!("Run: kr migrate {}", a.spec.id),
        None => format!(
            "Add a migrate task first: kr tasks {} --add migrate -- <command>",
            a.spec.id
        ),
    };
    Some(format!("Database needs migrating: {why}. {fix}"))
}

/// Print where an app stands: its URL, or why it does not run, and what needs doing. With
/// `since`, the output of a run that did not stay up, from that time on. Returns false when
/// the app does not run.
async fn report(c: &Client, a: &AppView, since: Option<u64>) -> Result<bool> {
    let id = &a.spec.id;
    let pid = a.pid.map(|p| format!(" (PID {p})")).unwrap_or_default();
    let running = a.state == AppState::Running;
    // "Running, compiling": the process is up, but it does not serve yet.
    let phase = match a.phase {
        Some(p) if p.is_busy() => format!(", {p}"),
        _ => String::new(),
    };
    match url(a) {
        Some(u) if running => println!("{id}: Running{phase} on {u}{pid}"),
        _ => println!("{id}: {}{pid}", status_text(a)),
    }
    for u in ports::lan_urls(a) {
        println!("On the network: {u}");
    }
    let others = ports::other_ports_text(a);
    if !others.is_empty() {
        println!("Also listening: {}", others.join(", "));
    }
    if let Some(p) = ports::problem_text(a) {
        println!("{p}. Fix prompt: kr issue {id}");
    }
    if let Some(i) = &a.issue {
        println!("Errors in this run: {}. Details: kr issue {id}", i.summary);
    }
    if let Some(m) = migration_text(a) {
        println!("{m}");
    }
    for n in &a.notices {
        if n.kind == keeprun_core::model::NoticeKind::ProjectFile {
            println!("{} {}", n.text, n.fix.as_deref().unwrap_or_default());
        }
    }
    if a.build.as_ref().is_some_and(|b| b.never_built()) {
        println!("Build needed: the app was never built here. Run: kr update {id}");
    } else if let Some(b) = a.build.as_ref().filter(|b| b.stale) {
        println!(
            "Build needed: the code changed since the last build (built from {}, now {}). Run: kr update {id}",
            keeprun_core::build::short(b.built_commit.as_deref().unwrap_or("?")),
            keeprun_core::build::short(&b.commit)
        );
    }
    if !running && a.state != AppState::Starting {
        let Some(since) = since else {
            return Ok(false);
        };
        let lines: Vec<LogLine> = c
            .get(&format!("/apps/{}/logs/recent?tail=30", enc(id)))
            .await?;
        let new: Vec<&LogLine> = lines.iter().filter(|l| l.ts >= since && !l.task).collect();
        if !new.is_empty() {
            println!("Output of the run:");
            new.iter().for_each(|l| print_line(l));
        }
        return Ok(false);
    }
    Ok(true)
}

/// Percent-encode an app id for a URL path.
pub(crate) fn enc(id: &str) -> String {
    id.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn print_line(l: &LogLine) {
    match l.stream {
        Stream::Stderr => eprintln!("{}", l.text),
        Stream::System => println!("-- {}", l.text),
        Stream::Stdout => println!("{}", l.text),
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1024.0 / 1024.0)
}

/// The app's processes, one per line, the largest memory first.
fn print_tree(a: &AppView) {
    let Some(s) = a.stats.as_ref().filter(|s| !s.tree.is_empty()) else {
        return;
    };
    println!(
        "{:<28} {:>7} {:>5} {:>9}",
        "PROCESS", "PID", "CPU", "MEMORY"
    );
    for p in &s.tree {
        let name = if p.name.is_empty() { "-" } else { &p.name };
        println!(
            "{:<28} {:>7} {:>5} {:>9}",
            name,
            p.pid,
            format!("{:.0}%", p.cpu_percent),
            mb(p.memory_bytes)
        );
    }
}

fn status_text(a: &AppView) -> String {
    if a.spec.disabled {
        return "Disabled".into();
    }
    match (a.state, a.exit_code) {
        (AppState::Exited, Some(c)) => format!("Exited {c}"),
        (AppState::Restarting, _) => format!("Restarting ({})", a.restarts),
        (AppState::Running, _) if a.health.as_ref().is_some_and(|h| !h.ok) => {
            "Running, unhealthy".into()
        }
        (s, _) if a.issue.is_some() => format!("{s}, errors"),
        (s, _) if a.migration.as_ref().is_some_and(|m| m.error.is_some()) => {
            format!("{s}, migrate")
        }
        // The process is up and serves nothing yet: not what people call running.
        (AppState::Running, _) if a.phase == Some(RunPhase::Starting) => {
            "Starting, no answer yet".into()
        }
        (s, _) if a.phase.is_some_and(RunPhase::is_busy) => {
            format!("{s}, {}", a.phase.unwrap())
        }
        (s, _) => s.to_string(),
    }
}

fn print_apps(apps: &[AppView]) {
    if apps.is_empty() {
        println!("No apps yet. Add one with: keeprun add --cwd <folder>");
        return;
    }
    let w = apps
        .iter()
        .map(|a| a.spec.id.len())
        .max()
        .unwrap_or(2)
        .max(2);
    println!(
        "{:<w$}  {:<16}  {:>6}  {:>5}  {:>8}  {:<12}  COMMAND",
        "ID", "STATUS", "PID", "CPU", "MEMORY", "PORTS"
    );
    for a in apps {
        let pid = a.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into());
        let (cpu, mem, ports) = match &a.stats {
            Some(s) => (
                format!("{:.0}%", s.cpu_percent),
                mb(s.memory_bytes),
                // The app's own port, and how many more it holds: `kr status` names them.
                match (ports::main_port(a), s.ports.len()) {
                    (Some(p), n) if n > 1 => format!("{p} (+{})", n - 1),
                    (Some(p), _) => p.to_string(),
                    (None, _) => String::new(),
                },
            ),
            None => ("-".into(), "-".into(), String::new()),
        };
        let ports = if ports.is_empty() { "-".into() } else { ports };
        println!(
            "{:<w$}  {:<16}  {:>6}  {:>5}  {:>8}  {:<12}  {}",
            a.spec.id,
            status_text(a),
            pid,
            cpu,
            mem,
            ports,
            a.spec.command
        );
    }
}

fn time(ts: u64) -> String {
    keeprun_core::model::format_utc(ts)
}

fn parse_vars(vars: &[String]) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for v in vars {
        let (k, val) = v
            .split_once('=')
            .with_context(|| format!("\"{v}\" is not KEY=VALUE."))?;
        env.insert(k.trim().to_string(), val.to_string());
    }
    Ok(env)
}

/// The name to store for an env file: relative to the app folder when it is inside it,
/// otherwise absolute. The agent resolves it against the app folder.
fn link_env_file(cwd: &std::path::Path, f: &std::path::Path) -> Result<String> {
    let in_app = cwd.join(f);
    let path = if f.is_relative() && in_app.is_file() {
        in_app
    } else {
        std::path::absolute(f)?
    };
    anyhow::ensure!(path.is_file(), "Env file {} does not exist.", f.display());
    Ok(match path.strip_prefix(cwd) {
        Ok(rel) => rel.display().to_string(),
        Err(_) => path.display().to_string(),
    })
}

fn read_env_file(p: &PathBuf) -> Result<BTreeMap<String, String>> {
    let text =
        std::fs::read_to_string(p).with_context(|| format!("Cannot read {}", p.display()))?;
    parse_dotenv(&text).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))
}

/// The future of `run` holds every command's, and grows with each option: in debug builds it
/// overflowed the main thread's 1 MB stack on Windows. It runs on a thread with room.
const STACK: usize = 16 * 1024 * 1024;

fn main() {
    let result = std::thread::Builder::new()
        .name("keeprun".into())
        .stack_size(STACK)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("Cannot start")?
                .block_on(Box::pin(run()))
        })
        .expect("cannot start a thread")
        .join();
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            eprintln!("Error: {e:#}");
            std::process::exit(1);
        }
        // The panic printed its message already.
        Err(_) => std::process::exit(101),
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    if let Some(env) = cli.env {
        std::env::set_var("KEEPRUN_ENV", env.as_str());
    }
    let settings = Settings::load()?;
    let json = cli.json;
    if json && !gives_json(&cli.cmd) {
        bail!("--json works with status, list, detect, check, start, stop, restart, logs, env, tasks, events, issue, port and ports.");
    }
    // Installed skills and app notes follow what this Keeprun tells agents.
    #[cfg(windows)]
    keeprun_core::agent_rules::refresh(&settings).await;

    match &cli.cmd {
        Cmd::Status { app } => {
            // In an app folder, or with an app named: that app.
            if let Ok(c) = Client::new(settings.clone()) {
                match one(&c, app).await {
                    Ok(a) => {
                        if json {
                            return print_json(&masked(a));
                        }
                        report(&c, &a, None).await?;
                        print_tree(&a);
                        if let Some(h) = a.health.as_ref().filter(|h| !h.ok) {
                            println!("Health check failing: {}", h.detail);
                        }
                        if !a.outside.is_empty() {
                            println!(
                                "A copy runs outside Keeprun (PID {}). kr start {} ends it.",
                                a.outside[0].pid, a.spec.id
                            );
                        }
                        if let Some(t) = a.task.as_ref().filter(|t| t.running) {
                            println!("Task running: {}", t.name.as_deref().unwrap_or(&t.command));
                        }
                        return Ok(());
                    }
                    Err(e) if !app.is_empty() => return Err(e),
                    Err(_) => {}
                }
            }
            if json {
                let health = keeprun_core::client::get::<Health>(&settings, "/health").await;
                let unreadable = keeprun_core::client::get::<Vec<String>>(&settings, "/unreadable")
                    .await
                    .unwrap_or_default();
                print_json(&serde_json::json!({
                    "environment": settings.env.to_string(),
                    "pipe": settings.pipe_name(),
                    "url": settings.base_url(),
                    "data_dir": settings.data_dir,
                    "agent": health.as_ref().ok(),
                    "error": health.as_ref().err().map(|e| e.to_string()),
                    "not_loaded": unreadable,
                }))?;
                if health.is_err() {
                    std::process::exit(1);
                }
                return Ok(());
            }
            println!("Environment  {}", settings.env);
            println!("Agent pipe   {}", settings.pipe_name());
            println!("Script URL   {}", settings.base_url());
            println!("Data folder  {}", settings.data_dir.display());
            match keeprun_core::client::get::<Health>(&settings, "/health").await {
                Ok(h) => {
                    println!("Agent        running (v{}, env {})", h.version, h.env);
                    if h.version != env!("CARGO_PKG_VERSION") {
                        println!(
                            "             This keeprun is v{}. Restart the Keeprun Agent service, or install again, so both are the same version.",
                            env!("CARGO_PKG_VERSION")
                        );
                    }
                    let unreadable =
                        keeprun_core::client::get::<Vec<String>>(&settings, "/unreadable")
                            .await
                            .unwrap_or_default();
                    if !unreadable.is_empty() {
                        println!(
                            "Not loaded   {}: saved, but the agent could not read them, so they are missing from the list. The reason is in agent.log in the data folder.",
                            unreadable.join(", ")
                        );
                    }
                }
                Err(e) => {
                    println!("Agent        not reachable: {e}");
                    std::process::exit(1);
                }
            }
            return Ok(());
        }
        Cmd::Detect { dir, mode } => {
            let dir = dir.clone().map_or_else(std::env::current_dir, Ok)?;
            let mut d = detect::detect_in_mode(
                &std::path::absolute(&dir)?,
                mode_or_saved(mode.clone()).as_deref(),
            )
            .map_err(anyhow::Error::msg)?;
            if json {
                for (k, v) in d.env_files.iter_mut().flat_map(|f| f.vars.iter_mut()) {
                    if looks_secret(k) {
                        *v = MASK.into();
                    }
                }
                return print_json(&d);
            }
            println!("Type     {:?}", d.kind);
            println!("Name     {}", d.name);
            if let Some(src) = &d.source {
                println!("Settings {src}");
            }
            if let Some(p) = d.port {
                println!("Port     {p}");
            }
            if !d.modes.is_empty() {
                match &d.mode {
                    Some(m) => println!("Modes    {} (using {m})", d.modes.join(", ")),
                    None => println!("Modes    {} (none chosen)", d.modes.join(", ")),
                }
            }
            println!("Commands");
            for (i, s) in d.suggestions.iter().enumerate() {
                println!(
                    "  {}{}  {}",
                    if i == 0 && (d.modes.is_empty() || d.mode.is_some()) {
                        "* "
                    } else {
                        "  "
                    },
                    s.label,
                    s.command
                );
                if let Some(m) = s.detail.as_deref().and_then(|d| d.split_once(", mode ")) {
                    println!("      mode {}", m.1);
                }
            }
            if !d.tasks.is_empty() {
                println!("Tasks (saved with the app, run on demand)");
                for t in &d.tasks {
                    println!("    {:<16}  {}", t.name, t.command);
                }
            }
            if let Some(t) = &d.update_task {
                println!("Update   {}", update_line(t, d.update_self_restart));
            }
            let default_env = d.default_env_file().map(|f| f.name.clone());
            for f in &d.env_files {
                let mark = if Some(&f.name) == default_env.as_ref() {
                    "*"
                } else {
                    " "
                };
                println!("Env    {mark} {:<16}  {} variables", f.name, f.vars.len());
            }
            for w in d.warnings.iter().cloned().chain(d.install_note()) {
                println!("Warning  {w}");
            }
            return Ok(());
        }
        Cmd::Init { dir } => {
            let dir = project_dir(dir.clone())?;
            let text = keeprun_core::check::init(&dir).map_err(anyhow::Error::msg)?;
            let path = dir.join(detect::PROJECT_FILE);
            // Never over a file that appeared since.
            use std::io::Write;
            std::fs::File::create_new(&path)
                .and_then(|mut f| f.write_all(text.as_bytes()))
                .with_context(|| format!("Cannot write {}", path.display()))?;
            println!("Wrote {}:\n\n{text}", path.display());
            println!("Read it, commit it, then run: keeprun check");
            return Ok(());
        }
        Cmd::Check {
            dir,
            fresh,
            env_file,
            timeout,
            mode,
        } => {
            let dir = project_dir(dir.clone())?;
            let options = fresh::Options {
                mode: mode_or_saved(mode.clone()),
                env: env_file
                    .as_ref()
                    .map_or(Ok(BTreeMap::new()), read_env_file)?,
                start_limit: std::time::Duration::from_secs(*timeout),
            };
            if !check_project(&dir, *fresh, &options, json)? {
                std::process::exit(1);
            }
            return Ok(());
        }
        Cmd::Guide { check } => {
            guide(check.as_deref());
            return Ok(());
        }
        Cmd::Mode { mode } => {
            let mut user = keeprun_core::user::UserSettings::load();
            if let Some(m) = mode {
                let m = m.trim();
                if m.is_empty() {
                    bail!("Give a mode name, or none.");
                }
                user.mode = (!m.eq_ignore_ascii_case("none")).then(|| m.to_string());
                user.save().map_err(anyhow::Error::msg)?;
            }
            match user.mode() {
                Some(m) => println!("{m}"),
                None => println!("none (a project whose keeprun.json names modes needs --mode)"),
            }
            return Ok(());
        }
        Cmd::CloneDir { dir } => {
            let mut user = keeprun_core::user::UserSettings::load();
            if let Some(dir) = dir {
                user.clone_dir = if dir.trim().eq_ignore_ascii_case("default") {
                    None
                } else {
                    let p = std::path::absolute(dir.trim())?;
                    if p.is_file() {
                        bail!("{} is a file. Give a folder.", p.display());
                    }
                    Some(p)
                };
                user.save().map_err(anyhow::Error::msg)?;
            }
            println!("{}", user.clone_dir().display());
            return Ok(());
        }
        _ => {}
    }

    let c = Client::new(settings)?;
    match cli.cmd {
        Cmd::Status { .. }
        | Cmd::Detect { .. }
        | Cmd::Init { .. }
        | Cmd::Check { .. }
        | Cmd::CloneDir { .. }
        | Cmd::Mode { .. }
        | Cmd::Guide { .. } => {
            unreachable!()
        }
        Cmd::Task(words) => {
            let word = words.first().cloned().unwrap_or_default();
            let not_command = format!("\"{word}\" is not a keeprun command");
            let Ok(a) = one(&c, &[]).await else {
                bail!("{not_command}. Run keeprun --help to see the commands.");
            };
            let app = a.spec.id;
            if !a.spec.tasks.iter().any(|t| t.name == word) {
                bail!(
                    "{not_command} or a saved task of {app}. Run keeprun --help, or keeprun tasks to list the tasks."
                );
            }
            if words.len() > 1 {
                bail!("A task takes no arguments. Run it as: kr {word}");
            }
            let body = RunTask {
                name: Some(word),
                command: None,
                restart: false,
                start: false,
            };
            let code = run_task(&c, &app, &body, false).await?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Mcp {
            read_only,
            allow_tasks,
        } => {
            let access = mcp::Access {
                control: !read_only,
                tasks: allow_tasks && !read_only,
            };
            mcp::serve(c, access).await?;
        }
        Cmd::List => {
            let apps: Vec<AppView> = c.get("/apps").await?;
            if json {
                print_json(&apps.into_iter().map(masked).collect::<Vec<_>>())?;
            } else {
                print_apps(&apps);
            }
        }
        Cmd::Add {
            name,
            url_name,
            cwd,
            dir,
            branch,
            vars,
            env_file,
            no_env_file,
            tags,
            restart,
            no_autostart,
            start,
            port,
            mode,
            command,
        } => {
            // `kr add .` or `kr add ..\web`: a folder, not a name.
            let (name, cwd) = match (name, cwd) {
                (Some(n), None) if url_name.is_none() && looks_like_path(&n) => {
                    (None, Some(PathBuf::from(n)))
                }
                (n, c) => (n, c),
            };
            let mode = mode_or_saved(mode);
            let url = name.clone().filter(|n| keeprun_core::git::is_url(n));
            let name = match (&url, url_name) {
                (Some(_), n) => n,
                (None, None) => name,
                (None, Some(extra)) => bail!(
                    "Give one app name. \"{extra}\" follows the name, and only a Git URL takes a name after it."
                ),
            };
            if url.is_some() && cwd.is_some() {
                bail!("--cwd is for a folder. With a Git URL, use --dir for the folder to clone into.");
            }
            if url.is_none() && (dir.is_some() || branch.is_some()) {
                bail!("--dir and --branch go with a Git URL, e.g. keeprun add https://host/team/app.git --dir C:\\Users\\me\\apps\\app");
            }
            let cwd = match &url {
                Some(url) => clone_for_add(url, dir, branch.as_deref())?,
                None => cwd.map_or_else(std::env::current_dir, Ok)?,
            };
            let cwd = std::path::absolute(&cwd).unwrap_or(cwd);
            let mut env = BTreeMap::new();
            let mut project = None;
            // Detected one-off commands (install, migrate, build) are saved as tasks, never run.
            let detected = detect::detect_in_mode(&cwd, mode.as_deref()).ok();
            if let Some(d) = detected.as_ref() {
                if command.is_empty() {
                    check_file(d)?;
                }
                check_mode(d, mode.as_deref(), command.is_empty())?;
                if let Some(m) = &d.mode {
                    println!("Mode: {m}.");
                }
                project.clone_from(&d.project);
            }
            let detected_port = detected.as_ref().and_then(|d| d.port);
            if let Some(src) = detected.as_ref().and_then(|d| d.source.as_ref()) {
                println!("Using the settings in {src}.");
            }
            let env_file = match (env_file, no_env_file) {
                (_, true) => None,
                (Some(f), _) => Some(link_env_file(&cwd, &f)?),
                (None, _) => detected
                    .as_ref()
                    .and_then(|d| d.default_env_file())
                    .map(|f| f.name.clone()),
            };
            let file_vars = match &env_file {
                Some(f) => {
                    let vars =
                        keeprun_core::model::read_env_file(&cwd, f).map_err(anyhow::Error::msg)?;
                    println!(
                        "Env file: {f} ({} variables, read on every start). Pick another with --env-file or none with --no-env-file.",
                        vars.len()
                    );
                    vars
                }
                None => BTreeMap::new(),
            };
            let (update_task, update_self_restart) = detected
                .as_ref()
                .map(|d| (d.update_task.clone(), d.update_self_restart))
                .unwrap_or_default();
            let tasks: Vec<TaskSpec> = detected
                .map(|d| d.tasks)
                .unwrap_or_default()
                .into_iter()
                .map(|t| TaskSpec {
                    name: if t.name.is_empty() { t.label } else { t.name },
                    command: t.command,
                })
                .collect();
            let (name, command) = match (name, command.is_empty()) {
                (Some(name), false) => (name, join_command(&command)),
                (name, _) => {
                    let d = detect::detect_in_mode(&cwd, mode.as_deref())
                        .map_err(anyhow::Error::msg)?;
                    for w in d.warnings.iter().cloned().chain(d.install_note()) {
                        eprintln!("Warning: {w}");
                    }
                    let command = if command.is_empty() {
                        let best = d.suggestions.first().with_context(|| {
                            format!(
                                "Nothing to run was detected in {}. Pass the command after --.",
                                cwd.display()
                            )
                        })?;
                        println!("Detected: {}", best.label);
                        best.command.clone()
                    } else {
                        join_command(&command)
                    };
                    (name.unwrap_or(d.name), command)
                }
            };
            env.extend(parse_vars(&vars)?);
            // Detected commands may read %PORT%, so give the app a port whenever one is known.
            // A PORT in the env file is left to the file, so editing it there takes effect.
            if let Some(p) = port.as_ref().and_then(PortArg::value) {
                env.insert("PORT".into(), p);
            } else if let Some(p) = detected_port
                .filter(|_| !env.contains_key("PORT") && !file_vars.contains_key("PORT"))
            {
                env.insert("PORT".into(), p.to_string());
            }
            let secrets: BTreeSet<String> =
                env.keys().filter(|k| looks_secret(k)).cloned().collect();
            let body = NewApp {
                name,
                cwd,
                command,
                env,
                secrets,
                tags,
                autostart: !no_autostart,
                restart,
                max_restarts: 5,
                tasks,
                watch_errors: true,
                env_file,
                update_task,
                update_self_restart,
                project,
            };
            let app: AppView = c.send(Method::POST, "/apps", &body).await?;
            println!("Added {} ({}).", app.spec.id, app.spec.command);
            if !app.spec.tasks.is_empty() {
                let names: Vec<&str> = app.spec.tasks.iter().map(|t| t.name.as_str()).collect();
                println!(
                    "Saved tasks: {}. Run one with: keeprun run {} <task>",
                    names.join(", "),
                    app.spec.id
                );
            }
            if let Some(t) = &app.spec.update_task {
                println!("Updates: {}", update_line(t, app.spec.update_self_restart));
            }
            if let Some(o) = app.outside.first() {
                // Starting ends that copy. Never without the user knowing.
                println!(
                    "A copy of this app already runs outside Keeprun: {} (PID {}). Starting the app in Keeprun ends that copy.",
                    o.name, o.pid
                );
                if start {
                    println!(
                        "Not started, so that copy keeps running. Stop it yourself, or run: keeprun start {}",
                        app.spec.id
                    );
                    return Ok(());
                }
            }
            if app.not_set_up() {
                println!(
                    "{}Nothing is installed or built here yet. Do that first: keeprun update {id}\nThen start it: keeprun start {id}",
                    if start { "Not started. " } else { "" },
                    id = app.spec.id
                );
                println!("{}", update_steps(&app));
                return Ok(());
            }
            if start {
                action(&c, &app.spec.id, "start", false).await?;
            } else {
                println!("Start it with: keeprun start {}", app.spec.id);
            }
        }
        Cmd::Set {
            app,
            name,
            cwd,
            command,
            restart,
            max_restarts,
            autostart,
            tags,
            port,
            watch_errors,
            env_file,
            health,
            health_restart,
            before_start,
            auto_update,
            stop_to_build,
            update_task,
            update_self_restart,
            run_as,
            from_file,
            mode,
        } => {
            let view = one(&c, &app).await?;
            let from_file = if from_file {
                let spec = &view.spec;
                let mode = mode
                    .or_else(|| spec.project.as_ref().and_then(|p| p.mode.clone()))
                    .or_else(|| keeprun_core::check::mode_of(&spec.cwd, spec))
                    .or_else(|| mode_or_saved(None));
                let d = detect::detect_in_mode(&spec.cwd, mode.as_deref())
                    .map_err(anyhow::Error::msg)?;
                check_mode(&d, mode.as_deref(), true)?;
                keeprun_core::check::apply(&spec.cwd, &d, spec).map_err(anyhow::Error::msg)?
            } else {
                UpdateApp::default()
            };
            let command = command.or(from_file.command);
            let update_task = update_task.or(from_file.update_task);
            let update_self_restart = update_self_restart.or(from_file.update_self_restart);
            let app = view.spec.id;
            let old_account = view.spec.run_as;
            let changes_account = run_as.is_some();
            let needs_restart = cwd.is_some()
                || command.is_some()
                || port.is_some()
                || env_file.is_some()
                || run_as.is_some();
            let env = match port {
                Some(p) => {
                    let v: AppView = c.get(&format!("/apps/{app}")).await?;
                    let mut env = v.spec.env;
                    match p.value() {
                        Some(p) => env.insert("PORT".into(), p),
                        None => env.remove("PORT"),
                    };
                    Some(env)
                }
                None => None,
            };
            let u = UpdateApp {
                name,
                cwd: cwd.map(|p| std::path::absolute(&p).unwrap_or(p)),
                command,
                restart,
                max_restarts,
                autostart,
                tags: tags.map(|t| t.split(',').map(str::to_string).collect()),
                env,
                watch_errors,
                env_file: env_file.map(|f| {
                    if f.eq_ignore_ascii_case("none") {
                        String::new()
                    } else {
                        f
                    }
                }),
                health_check: health.map(|h| {
                    if h.eq_ignore_ascii_case("none") {
                        String::new()
                    } else {
                        h
                    }
                }),
                health_restart,
                before_start: before_start.map(|t| {
                    if t.eq_ignore_ascii_case("none") {
                        String::new()
                    } else {
                        t
                    }
                }),
                stop_to_build,
                update_task: update_task.map(|t| {
                    if t.eq_ignore_ascii_case("none") {
                        String::new()
                    } else {
                        t
                    }
                }),
                update_self_restart,
                run_as,
                tasks: from_file.tasks,
                project: from_file.project,
                auto_update: auto_update.map(|t| {
                    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("off") {
                        String::new()
                    } else {
                        t
                    }
                }),
                ..Default::default()
            };
            let v: AppView = c.send(Method::PATCH, &format!("/apps/{app}"), &u).await?;
            println!("Saved {}.", v.spec.id);
            if let Some(t) = &v.spec.before_start {
                println!("Task {t} runs before every start. The app starts only when it succeeds.");
            }
            if let Some(t) = &v.spec.update_task {
                println!("Updates: {}", update_line(t, v.spec.update_self_restart));
            }
            if changes_account {
                println!(
                    "The app and its tasks run as {}.",
                    v.spec.run_as.as_deref().unwrap_or("LocalSystem")
                );
                if let Some(old) = old_account.filter(|o| v.spec.run_as.as_ref() != Some(o)) {
                    println!(
                        "If {old} was given access to the folder for this app, take it away: it \
                         could still change what the app runs. In a terminal opened as \
                         administrator:\n  {}",
                        keeprun_core::account::revoke_command(&old, &v.spec.cwd)
                    );
                }
                for n in v
                    .notices
                    .iter()
                    .filter(|n| n.kind == keeprun_core::model::NoticeKind::FolderAccess)
                {
                    println!("{}\n  {}", n.text, n.fix.as_deref().unwrap_or_default());
                }
            }
            if needs_restart && v.state.is_active() {
                println!("Restart to apply: keeprun restart {}", v.spec.id);
            }
        }
        Cmd::Env {
            app,
            set,
            secret,
            unset,
            import,
            reveal,
        } => {
            let v = one(&c, &app).await?;
            let app = v.spec.id.clone();
            let mut env = v.spec.env.clone();
            let mut secrets = v.spec.secrets.clone();
            let changing = !set.is_empty() || !unset.is_empty() || import.is_some();
            if let Some(f) = &import {
                let vars = read_env_file(f)?;
                secrets.extend(vars.keys().filter(|k| looks_secret(k)).cloned());
                env.extend(vars);
            }
            let vars = parse_vars(&set)?;
            // A new variable that looks like a secret is one. Those there already keep what the
            // user chose for them.
            secrets.extend(
                vars.keys()
                    .filter(|k| secret || (looks_secret(k) && !env.contains_key(*k)))
                    .cloned(),
            );
            env.extend(vars);
            for k in &unset {
                env.remove(k);
                secrets.remove(k);
            }
            let v = if changing {
                let u = UpdateApp {
                    env: Some(env),
                    secrets: Some(secrets),
                    ..Default::default()
                };
                let v: AppView = c.send(Method::PATCH, &format!("/apps/{app}"), &u).await?;
                if !json {
                    println!("Saved. Restart the app to apply.");
                }
                v
            } else {
                v
            };
            if json {
                return print_json(&if reveal { v } else { masked(v) }.spec.env);
            }
            if let (Some(f), Some(st)) = (&v.spec.env_file, &v.env_file_status) {
                match &st.error {
                    Some(e) => println!("# Env file {f}: {e}"),
                    None => println!("# Env file {f}: {}", st.keys.join(", ")),
                }
                if !st.changed.is_empty() {
                    println!(
                        "# Changed since start: {}. Apply with: keeprun restart {}",
                        st.changed.join(", "),
                        v.spec.id
                    );
                }
                if !v.spec.env.is_empty() {
                    println!("# Set in Keeprun (override the file):");
                }
            }
            for (k, val) in &v.spec.env {
                let shown = if v.spec.secrets.contains(k) && !reveal {
                    MASK
                } else {
                    val
                };
                println!("{k}={shown}");
            }
        }
        Cmd::Remove { app } => {
            let app = named(&c, &app).await?;
            c.call::<serde_json::Value>(
                Method::DELETE,
                &format!("/apps/{}", enc(&app)),
                None::<&()>,
            )
            .await?;
            println!("Removed {app}.");
        }
        Cmd::Start { app, no_wait } => {
            let a = one(&c, &app).await?;
            start(&c, &a.spec.id, "start", no_wait, json).await?
        }
        Cmd::Stop { app } => {
            let a = one(&c, &app).await?;
            action(&c, &a.spec.id, "stop", json).await?
        }
        Cmd::Restart { app, no_wait } => {
            let a = one(&c, &app).await?;
            start(&c, &a.spec.id, "restart", no_wait, json).await?
        }
        Cmd::Migrate {
            app,
            no_restart,
            dismiss,
        } => {
            let a = one(&c, &app).await?;
            if dismiss {
                c.call::<AppView>(
                    Method::DELETE,
                    &format!("/apps/{}/migration", enc(&a.spec.id)),
                    None::<&()>,
                )
                .await?;
                println!("Marked {} as migrated.", a.spec.id);
                return Ok(());
            }
            migrate(&c, &a, !no_restart).await?;
        }
        Cmd::Port { prefer, label } => {
            let label = label.or_else(|| {
                // the folder's name only: every Keeprun user sees hold labels
                std::env::current_dir()
                    .ok()
                    .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
            });
            let p: FreePort = c
                .send(
                    Method::POST,
                    "/ports/free",
                    &FreePortRequest { prefer, label },
                )
                .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&p)?);
            } else {
                println!("{}", p.port);
            }
        }
        Cmd::Ports { port } => {
            let path = match port {
                Some(p) => format!("/ports?port={p}"),
                None => "/ports".into(),
            };
            let r: PortsReport = c.get(&path).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print_ports(&r, port);
            }
        }
        Cmd::AgentSetup { app, no_mcp } => {
            let a = one(&c, &app).await?;
            agent_setup(&a, no_mcp)?;
        }
        Cmd::Issue { app, clear } => {
            let app = one(&c, &app).await?.spec.id;
            if clear {
                c.call::<AppView>(Method::DELETE, &format!("/apps/{app}/issue"), None::<&()>)
                    .await?;
                println!("Cleared. A new error starts a new issue.");
                return Ok(());
            }
            let r: IssueReport = c.get(&format!("/apps/{app}/issue")).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else if r.prompt.is_none() && r.port_prompt.is_none() {
                println!("No errors in the output of {app}.");
            } else {
                let prompts: Vec<String> = r.prompt.into_iter().chain(r.port_prompt).collect();
                print!(
                    "{}",
                    prompts.join(
                        "
---

"
                    )
                );
            }
        }
        Cmd::Events { app, limit } => {
            let path = match &app {
                Some(a) => format!("/apps/{}/events?limit={limit}", enc(&named(&c, a).await?)),
                None => format!("/events?limit={limit}"),
            };
            let mut events: Vec<Event> = c.get(&path).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&events)?);
                return Ok(());
            }
            events.reverse();
            for e in events {
                let by = e.user.map(|u| format!("  ({u})")).unwrap_or_default();
                if app.is_some() {
                    println!("{}  {}{by}", time(e.ts), e.message);
                } else {
                    println!("{}  {:<16}  {}{by}", time(e.ts), e.app_id, e.message);
                }
            }
        }
        Cmd::Tasks {
            app,
            add,
            rm,
            command,
        } => {
            let v = one(&c, &app).await?;
            let app = v.spec.id.clone();
            let mut tasks = v.spec.tasks.clone();
            let changed = if let Some(name) = add {
                if command.is_empty() {
                    bail!("Give the task command after --, e.g. keeprun tasks {app} --add {name} -- npm run migrate");
                }
                let command = join_command(&command);
                match tasks.iter_mut().find(|t| t.name == name) {
                    Some(t) => t.command = command,
                    None => tasks.push(TaskSpec { name, command }),
                }
                true
            } else if let Some(name) = rm {
                let before = tasks.len();
                tasks.retain(|t| t.name != name);
                if tasks.len() == before {
                    bail!("App \"{app}\" has no task named \"{name}\".");
                }
                true
            } else {
                false
            };
            let v = if changed {
                let u = UpdateApp {
                    tasks: Some(tasks),
                    ..Default::default()
                };
                c.send::<AppView>(Method::PATCH, &format!("/apps/{app}"), &u)
                    .await?
            } else {
                v
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&v.spec.tasks)?);
                return Ok(());
            }
            // The start command first, then every task the way it is typed.
            let rows: Vec<(String, &str)> =
                std::iter::once(("kr start".to_string(), v.spec.command.as_str()))
                    .chain(
                        v.spec
                            .tasks
                            .iter()
                            .map(|t| (task_command(&t.name), t.command.as_str())),
                    )
                    .collect();
            let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(0);
            for (name, command) in &rows {
                println!("{name:<w$}  {command}");
            }
            if v.spec.tasks.is_empty() {
                println!(
                    "No saved tasks. Add one with: keeprun tasks {app} --add <name> -- <command>"
                );
            }
            println!("\n{}", update_steps(&v));
            if let Some(t) = &v.spec.before_start {
                println!("Runs before every start: {t}");
            }
            if let Some(r) = &v.task {
                let what = r.name.as_deref().unwrap_or(&r.command);
                let state = match (r.running, r.exit_code) {
                    (true, _) => "running".to_string(),
                    (false, Some(code)) => format!("exit code {code}"),
                    (false, None) => "ended".to_string(),
                };
                println!(
                    "\nLast run: {what}, {state}, started {}",
                    time(r.started_at)
                );
            }
        }
        Cmd::Update {
            app,
            no_restart,
            no_migrate,
        } => {
            let v = one(&c, &app).await?;
            let id = v.spec.id.clone();
            update_allowed(&v, !no_restart, !no_migrate)?;
            println!("Pulling in {} ...", v.spec.cwd.display());
            let r = pull_app(&v, true).await?;
            let branch = r.status.branch.as_deref().unwrap_or("HEAD");
            if r.commits > 0 {
                println!("Pulled {branch}. New commits: {}.", r.commits);
            }
            let body = update_request(&v, &r, !no_restart, !no_migrate)?;
            if body.settings.is_some() {
                println!("keeprun.json changed. The app takes its new commands.");
            }
            let Some(run) = follow_update(&c, &id, &body).await? else {
                println!("{id} is up to date ({branch}).");
                return Ok(());
            };
            for note in &run.notes {
                println!("{}", note.text(&id));
            }
            if let Some(e) = &run.error {
                let a: AppView = c.get(&format!("/apps/{}", enc(&id))).await?;
                let next = if a.update_owed {
                    format!(" Fix the cause, then run kr update {id} again: it runs the steps that are left. {id} is {}.", a.state.to_string().to_lowercase())
                } else {
                    format!(" See kr logs {id}, or with --previous once it has restarted.")
                };
                bail!("{e}{next}");
            }
            println!("{}", update::summary(r.commits, &run.done));
            if v.spec.update_self_restart && run.done.iter().any(|s| s.kind() == "update") {
                println!("The update command puts the new code live itself: Keeprun did not restart {id}.");
            }
            let a: AppView = c.get(&format!("/apps/{}", enc(&id))).await?;
            if a.state == AppState::Running {
                report(&c, &a, None).await?;
            }
        }
        Cmd::Run {
            words,
            no_wait,
            command,
        } => {
            let (a, rest) = target(&c, &words).await?;
            let app = a.spec.id;
            if rest.len() > 1 {
                bail!("Give one task name, e.g. kr run {app} {}.", rest[0]);
            }
            let task = rest.into_iter().next();
            let body = match (task, command.is_empty()) {
                (Some(name), true) => RunTask {
                    name: Some(name),
                    command: None,
                    restart: false,
                    start: false,
                },
                (None, false) => RunTask {
                    name: None,
                    command: Some(join_command(&command)),
                    restart: false,
                    start: false,
                },
                (Some(_), false) => bail!("Give a task name or a command after --, not both."),
                (None, true) => bail!(
                    "Give a task name or a command, e.g. keeprun run {app} migrate. See: keeprun tasks {app}"
                ),
            };
            let code = run_task(&c, &app, &body, no_wait).await?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Cmd::Logs {
            app,
            follow,
            tail,
            previous,
        } => {
            let app = one(&c, &app).await?.spec.id;
            if !follow {
                let lines: Vec<LogLine> = c
                    .get(&format!(
                        "/apps/{app}/logs/recent?tail={tail}{}",
                        if previous { "&run=previous" } else { "" }
                    ))
                    .await?;
                let lines = keeprun_core::model::current_run(&lines);
                if json {
                    return print_json(&lines);
                }
                lines.into_iter().for_each(print_line);
                return Ok(());
            }
            let mut ws = c.logs(&app).await?;
            // The agent sends its buffer first. Show only the last `tail` lines of it.
            let mut history = Vec::new();
            loop {
                tokio::select! {
                    msg = ws.next() => match msg {
                        Some(Ok(Message::Text(t))) => {
                            if let Ok(l) = serde_json::from_str::<LogLine>(&t) { history.push(l) }
                        }
                        Some(Ok(_)) => {}
                        _ => return Ok(()),
                    },
                    _ = tokio::time::sleep(std::time::Duration::from_millis(300)) => break,
                }
            }
            let history = keeprun_core::model::current_run(&history);
            history
                .iter()
                .skip(history.len().saturating_sub(tail))
                .for_each(|l| print_line(l));
            loop {
                tokio::select! {
                    msg = ws.next() => match msg {
                        Some(Ok(Message::Text(t))) => {
                            if let Ok(l) = serde_json::from_str::<LogLine>(&t) { print_line(&l) }
                        }
                        Some(Ok(_)) => {}
                        _ => { println!("-- Connection to the agent closed."); return Ok(()) }
                    },
                    _ = tokio::signal::ctrl_c() => return Ok(()),
                }
            }
        }
    }
    Ok(())
}

/// A name given to `kr add` that is a folder: ".", "..", or anything with a path separator.
fn looks_like_path(name: &str) -> bool {
    // A Git URL has slashes too.
    if keeprun_core::git::is_url(name) {
        return false;
    }
    let n = name.trim();
    n == "." || n == ".." || n.contains(['\\', '/']) || (n.len() >= 2 && n.as_bytes()[1] == b':')
}

/// What to type in the app's folder to run a saved task: `kr build`, or `kr run update` when
/// Keeprun has a command of that name itself.
fn task_command(name: &str) -> String {
    use clap::CommandFactory;
    if name.contains(char::is_whitespace) {
        return format!("kr run \"{name}\"");
    }
    let own = name == "help"
        || Cli::command()
            .get_subcommands()
            .any(|c| c.get_name() == name || c.get_all_aliases().any(|a| a == name));
    format!("kr {}{name}", if own { "run " } else { "" })
}

/// The folder given, or the current one, as an absolute path.
fn project_dir(dir: Option<PathBuf>) -> Result<PathBuf> {
    Ok(std::path::absolute(
        dir.map_or_else(std::env::current_dir, Ok)?,
    )?)
}

/// Whether a command prints JSON with `--json`. The others refuse it: a script that parses the
/// output has to know.
fn gives_json(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Status { .. }
            | Cmd::List
            | Cmd::Detect { .. }
            | Cmd::Check { .. }
            | Cmd::Start { .. }
            | Cmd::Stop { .. }
            | Cmd::Restart { .. }
            | Cmd::Logs { follow: false, .. }
            | Cmd::Env { .. }
            | Cmd::Tasks { .. }
            | Cmd::Events { .. }
            | Cmd::Issue { clear: false, .. }
            | Cmd::Port { .. }
            | Cmd::Ports { .. }
    )
}

/// A keeprun.json with a mistake in it: refuse to add the app on a guess in its place.
pub(crate) fn check_file(d: &detect::Detection) -> Result<()> {
    match d.warnings.iter().find(|w| w.contains("was ignored")) {
        Some(w) if d.source.is_none() => bail!("{w} Fix it, then add the app again."),
        _ => Ok(()),
    }
}

/// `keeprun check`: print what is wrong, and whether the project is ready.
fn check_project(
    dir: &std::path::Path,
    fresh: bool,
    options: &fresh::Options,
    json: bool,
) -> Result<bool> {
    use keeprun_core::check::{check, Level};
    let findings = check(dir, options.mode.as_deref()).map_err(anyhow::Error::msg)?;
    if !json {
        for f in &findings {
            let level = match f.level {
                Level::Problem => "Problem",
                Level::Warning => "Warning",
            };
            println!("{level}  {:<12}  {}", f.rule, f.text);
        }
    }
    let mut ok = findings.iter().all(|f| f.level != Level::Problem);
    let mut steps = vec![];
    if fresh && ok {
        if !json {
            println!("Trying the last commit in a temporary folder.");
        }
        steps = fresh::run(dir, options, |s| {
            if !json {
                let result = if s.ok { "ok" } else { "failed" };
                println!("  {:<12}  {result} ({} s)", s.name, s.seconds);
                if let Some(t) = &s.text {
                    println!("{t}");
                }
            }
        })
        .map_err(anyhow::Error::msg)?;
        ok = steps.iter().all(|s| s.ok);
    }
    if json {
        let v = serde_json::json!({ "ready": ok, "findings": findings, "steps": steps });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if ok {
        println!(
            "{}",
            if fresh {
                "Ready: a fresh clone installs, builds and starts."
            } else {
                "Ready. To try a fresh clone: keeprun check --fresh"
            }
        );
    } else {
        println!("Not ready. The rules: https://keeprun.app/docs/playbook.html");
    }
    Ok(ok)
}

/// The mode given, or else the one saved with `kr mode`.
pub(crate) fn mode_or_saved(mode: Option<String>) -> Option<String> {
    mode.map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .or_else(|| {
            keeprun_core::user::UserSettings::load()
                .mode()
                .map(str::to_string)
        })
}

/// What an update of the app runs: "An update runs: install (when packages changed), build,
/// migrate (when a migration changed), restart."
fn update_steps(v: &AppView) -> String {
    if let Some(t) = &v.spec.update_task {
        return format!("Updates: {}", update_line(t, v.spec.update_self_restart));
    }
    let step = |step: &str, when: &str| {
        v.steps
            .get(step)
            .map(|t| format!("{}{when}", task_command(t)))
    };
    let mut parts: Vec<String> = [
        step("install", " (when packages changed)"),
        step("build", ""),
        step("migrate", " (when a migration changed)"),
    ]
    .into_iter()
    .flatten()
    .collect();
    parts.push("restart".into());
    format!("An update runs: {}.", parts.join(", "))
}

/// Refuse to add a project whose keeprun.json names commands per mode when no mode applies:
/// picking one for the user is how a developer machine once ran the production launcher.
/// A command given on the command line needs no mode for the run, only for the tasks.
pub(crate) fn check_mode(d: &detect::Detection, mode: Option<&str>, need_run: bool) -> Result<()> {
    if d.modes.is_empty() || d.mode.is_some() {
        return Ok(());
    }
    let src = d.source.as_deref().unwrap_or(detect::PROJECT_FILE);
    let list = d.modes.join(", ");
    match mode {
        Some(m) => bail!("{src} has no mode \"{m}\". Its modes: {list}."),
        None if need_run => bail!(
            "{src} names commands for {list}. Choose one: keeprun add --mode {first}, or set a default with keeprun mode {first}.",
            first = d.modes[0]
        ),
        None => Ok(()),
    }
}

/// An app with what was detected in `cwd`: the project file's or the best command, the
/// default env file, the detected port when the env file sets none, and the tasks. Used by
/// the MCP server's add_app.
pub(crate) fn detected_app(
    cwd: &std::path::Path,
    name: Option<String>,
    mode: Option<String>,
) -> Result<(NewApp, Vec<String>)> {
    let mode = mode_or_saved(mode);
    let d = detect::detect_in_mode(cwd, mode.as_deref()).map_err(anyhow::Error::msg)?;
    check_file(&d)?;
    let warnings = d.warnings.iter().cloned().chain(d.install_note()).collect();
    check_mode(&d, mode.as_deref(), true)?;
    let command = d
        .suggestions
        .first()
        .with_context(|| {
            format!(
                "Nothing to run was detected in {}. Add a keeprun.json with a \"run\" command, or add it with `keeprun add --cwd <folder> -- <command>`.",
                cwd.display()
            )
        })?
        .command
        .clone();
    let env_file = d.default_env_file().map(|f| f.name.clone());
    let mut env = BTreeMap::new();
    if let Some(p) = d.port.filter(|_| {
        !d.default_env_file()
            .is_some_and(|f| f.vars.contains_key("PORT"))
    }) {
        env.insert("PORT".to_string(), p.to_string());
    }
    let (update_task, update_self_restart) = (d.update_task.clone(), d.update_self_restart);
    let project = d.project.clone();
    let app = NewApp {
        name: name.unwrap_or_else(|| d.name.clone()),
        cwd: cwd.to_path_buf(),
        command,
        env,
        secrets: BTreeSet::new(),
        tags: vec![],
        autostart: true,
        restart: RestartPolicy::OnFailure,
        max_restarts: 5,
        tasks: d
            .tasks
            .into_iter()
            .map(|t| TaskSpec {
                name: if t.name.is_empty() { t.label } else { t.name },
                command: t.command,
            })
            .collect(),
        watch_errors: true,
        env_file,
        update_task,
        update_self_restart,
        project,
    };
    Ok((app, warnings))
}

/// Clone `url` for `keeprun add`, into `dir` or the clone folder setting. Git's progress and
/// any credential prompt show in this terminal. Returns the new folder.
fn clone_for_add(url: &str, dir: Option<PathBuf>, branch: Option<&str>) -> Result<PathBuf> {
    let dest = match dir {
        Some(d) => std::path::absolute(&d).unwrap_or(d),
        None => keeprun_core::user::clone_dest(url).with_context(|| {
            format!("Cannot tell a folder name from {url}. Pass --dir <folder>.")
        })?,
    };
    keeprun_core::git::clone_target(&dest).map_err(anyhow::Error::msg)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Cannot create {}", parent.display()))?;
    }
    println!("Cloning {url} into {}", dest.display());
    let mut args = keeprun_core::git::clone_args(url, &dest, branch);
    // Git shows its progress only on a terminal, and its messages go through here.
    args.insert(1, "--progress".into());
    let mut child = std::process::Command::new("git")
        .args(keeprun_core::git::SAFE_CONFIG)
        .args(args)
        .env("LC_ALL", "C")
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => anyhow::anyhow!(
                "Git is not installed or not on PATH. Install Git for Windows, then try again."
            ),
            _ => anyhow::anyhow!("Cannot run git: {e}"),
        })?;
    // Shown as it comes, and kept to say what went wrong.
    let mut said = vec![];
    if let Some(mut err) = child.stderr.take() {
        use std::io::{Read, Write};
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = err.read(&mut buf) {
            let _ = std::io::stderr().write_all(&buf[..n]);
            said.extend_from_slice(&buf[..n]);
        }
    }
    if !child.wait()?.success() {
        let said = String::from_utf8_lossy(&said);
        let why = keeprun_core::git::explain_clone(url, branch, &said);
        if why == said.trim() {
            bail!("git clone failed. Git's message is above. Nothing was added.");
        }
        bail!("{why}\nNothing was added.");
    }
    Ok(dest)
}

/// Start a task and stream its output until it ends. Returns the exit code to exit with.
async fn run_task(c: &Client, app: &str, body: &RunTask, no_wait: bool) -> Result<i32> {
    if no_wait {
        let v: AppView = c
            .send(Method::POST, &format!("/apps/{app}/tasks/run"), body)
            .await?;
        if let Some(r) = v.task {
            println!(
                "Started {}. Output: keeprun logs {app} -f",
                r.name.unwrap_or(r.command)
            );
        }
        return Ok(0);
    }
    // Connect first so no output is missed, then skip the history the agent sends.
    let mut ws = c.logs(app).await?;
    loop {
        tokio::select! {
            msg = ws.next() => if msg.is_none() { return Err(c.unreachable()) },
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => break,
        }
    }
    let v: AppView = c
        .send(Method::POST, &format!("/apps/{app}/tasks/run"), body)
        .await?;
    let started = v.task.map(|t| t.started_at).unwrap_or(0);
    let mut interrupted = false;
    loop {
        tokio::select! {
            msg = ws.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let Ok(l) = serde_json::from_str::<LogLine>(&t) else { continue };
                    if !l.task || l.ts < started {
                        continue;
                    }
                    print_line(&l);
                    if l.stream == Stream::System
                        && ["Task finished", "Task failed", "Task stopped"]
                            .iter()
                            .any(|p| l.text.starts_with(p))
                    {
                        break;
                    }
                }
                Some(Ok(_)) => {}
                _ => bail!("Connection to the agent closed. The task may still be running."),
            },
            _ = tokio::signal::ctrl_c(), if !interrupted => {
                interrupted = true;
                let _ = c
                    .call::<AppView>(Method::POST, &format!("/apps/{app}/tasks/stop"), None::<&()>)
                    .await;
            }
        }
    }
    let v: AppView = c.get(&format!("/apps/{app}")).await?;
    Ok(match v.task {
        Some(r) if !r.running => r.exit_code.unwrap_or(1),
        _ => 1,
    })
}

/// Start or restart, then wait until the app runs and print its URL or what went wrong.
/// Exits with 1 when it does not run.
async fn start(c: &Client, app: &str, verb: &str, no_wait: bool, json: bool) -> Result<()> {
    if no_wait {
        return action(c, app, verb, json).await;
    }
    let since = now_ms();
    let v: AppView = c
        .call(
            Method::POST,
            &format!("/apps/{}/{verb}", enc(app)),
            None::<&()>,
        )
        .await?
        .context("Empty response")?;
    if let Some(t) = v
        .spec
        .before_start
        .as_ref()
        .filter(|_| v.state == AppState::Starting && !json)
    {
        println!("Running task {t} before start.");
    }
    let a = c.settle(app).await?;
    if json {
        let up = matches!(a.state, AppState::Running | AppState::Starting);
        print_json(&masked(a))?;
        if !up {
            std::process::exit(1);
        }
        return Ok(());
    }
    if !report(c, &a, Some(since)).await? {
        std::process::exit(1);
    }
    Ok(())
}

/// Run the app's migrate task with its output, then restart the app, or start it when it
/// ended or failed, for example on the missing migration.
async fn migrate(c: &Client, a: &AppView, restart: bool) -> Result<()> {
    let id = &a.spec.id;
    let Some(t) = update::migrate_step(&a.spec) else {
        bail!(
            "{id} has no migrate task. Add one, e.g.: kr tasks {id} --add migrate -- npx prisma migrate deploy"
        );
    };
    println!("Running {}: {}", t.name, t.command);
    let body = RunTask {
        name: Some(t.name.clone()),
        command: None,
        restart: false,
        start: false,
    };
    let code = run_task(c, id, &body, false).await?;
    if code != 0 {
        eprintln!(
            "The {} task failed with exit code {code}. The app was not restarted.",
            t.name
        );
        std::process::exit(code);
    }
    if !restart {
        return Ok(());
    }
    let now: AppView = c.get(&format!("/apps/{}", enc(id))).await?;
    match now.state {
        s if s.is_active() => start(c, id, "restart", false, false).await,
        AppState::Failed | AppState::Exited => start(c, id, "start", false, false).await,
        _ => {
            println!("{id} is stopped. Start it with: kr start {id}");
            Ok(())
        }
    }
}

/// Write the note for coding agents, and add the MCP server to Claude Code when it is
/// installed and does not have it yet.
/// Unix time in seconds.
fn now_secs() -> u64 {
    now_ms() / 1000
}

/// Lines for `keeprun ports`, one per listening process, then the held ports.
fn ports_text(r: &PortsReport, only: Option<u16>, now: u64) -> Vec<String> {
    let mut out = vec![];
    if let (Some((lo, hi)), Some(p)) = (r.reserved, only) {
        out.push(format!(
            "Windows reserves port {p} (range {lo} to {hi}, usually for Hyper-V or WSL): no program can use it."
        ));
        return out;
    }
    if r.listening.is_empty() && r.held.is_empty() {
        out.push(match only {
            Some(p) => format!("Nothing listens on port {p}, and it is not held."),
            None => "Nothing listens on a TCP port.".into(),
        });
        return out;
    }
    for h in &r.listening {
        let process = match h.process.as_str() {
            "" => "?",
            p => p,
        };
        let mut line = format!(
            "{:<6} {:<7} {:<22} {}",
            h.port,
            h.pid,
            process,
            h.addresses.join(", ")
        );
        if let Some(app) = &h.app {
            line.push_str(&format!("  app {app}"));
        }
        out.push(line.trim_end().to_string());
    }
    for h in &r.held {
        let left = h.held_until.saturating_sub(now);
        let mut line = format!("{:<6} held for {}:{:02} more", h.port, left / 60, left % 60);
        if let Some(l) = &h.label {
            line.push_str(&format!(" for {l}"));
        }
        out.push(line);
    }
    if let Some(app) = r.listening.iter().find_map(|h| h.app.as_ref()) {
        if only.is_some() {
            out.push(format!(
                "Keeprun runs {app}. Restart it with `kr restart {app}`, or stop it with `kr stop {app}`."
            ));
        }
    }
    out
}

fn print_ports(r: &PortsReport, only: Option<u16>) {
    for line in ports_text(r, only, now_secs()) {
        println!("{line}");
    }
}

/// `kr guide`: the rules, or with `check`, whether a skill made with that hash is up to date.
fn guide(check: Option<&str>) {
    use keeprun_core::agent_rules;
    let hash = agent_rules::hash();
    let Some(theirs) = check.map(str::trim) else {
        print!("{}", agent_rules::guide());
        return;
    };
    if theirs == hash {
        println!("Up to date.");
        return;
    }
    // The refresh every command starts with may have updated it already.
    if let Some(d) = agent_rules::skills_dir() {
        let _ = agent_rules::install_skills(&d, false);
    }
    let updated = agent_rules::installed_skill_current();
    println!(
        "The keeprun skill is out of date: it has rules {theirs}, and Keeprun {} installed here has {hash}.",
        env!("CARGO_PKG_VERSION")
    );
    if updated {
        println!(
            "The skill in Claude Code is up to date now; new sessions read it. Replace other copies with skills/keeprun/SKILL.md of Keeprun {}.",
            env!("CARGO_PKG_VERSION")
        );
    } else {
        println!(
            "To update the skill: kr agent-setup in an app folder. When the skill is newer than this Keeprun, update Keeprun."
        );
    }
    println!("Follow these rules instead of the skill's:\n");
    print!("{}", agent_rules::guide());
    std::process::exit(1);
}

fn agent_setup(a: &AppView, no_mcp: bool) -> Result<()> {
    use keeprun_core::agent_note::{write, Written};
    let cwd = &a.spec.cwd;
    match write(cwd, &a.spec.id).map_err(anyhow::Error::msg)? {
        Written::Added(f) => println!("Added the Keeprun note to {}.", cwd.join(f).display()),
        Written::Updated(f) => println!("Updated the Keeprun note in {}.", cwd.join(f).display()),
        Written::Unchanged(f) => {
            println!("{} already has the Keeprun note.", cwd.join(f).display())
        }
    }
    if detect::which("kr").is_none() {
        println!(
            "Note: `kr` is not on PATH. Installed Keeprun adds it next to keeprun.exe; until then agents can use `keeprun`."
        );
    }
    let Some(claude) = detect::which("claude") else {
        println!("Claude Code is not installed, so no skills or MCP server were added. Other agents: skills/keeprun/SKILL.md in the Keeprun repository, or `keeprun mcp --help`.");
        return Ok(());
    };
    use keeprun_core::agent_rules::{install_skills, skills_dir};
    match skills_dir().map(|d| install_skills(&d, true)) {
        Some(Ok(paths)) => {
            for p in paths {
                println!("Added the skill {} to Claude Code.", p.display());
            }
        }
        Some(Err(e)) => println!("Could not add the skills: {e}"),
        None => println!("Could not add the skills: USERPROFILE is not set."),
    }
    if no_mcp {
        return Ok(());
    }
    let has = std::process::Command::new(&claude)
        .args(["mcp", "get", "keeprun"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if has {
        println!("Claude Code already has the Keeprun MCP server.");
        return Ok(());
    }
    let ok = std::process::Command::new(&claude)
        .args([
            "mcp", "add", "--scope", "user", "keeprun", "--", "keeprun", "mcp",
        ])
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        println!("Added the Keeprun MCP server to Claude Code. It applies to new sessions.");
    } else {
        println!("Could not add the MCP server. Add it yourself: claude mcp add --scope user keeprun -- keeprun mcp");
    }
    Ok(())
}

/// How an app with its own update command updates, in one line.
fn update_line(task: &str, self_restart: bool) -> String {
    format!(
        "pull, then the {task} task, then {}.",
        if self_restart {
            "the task restarts the app itself"
        } else {
            "a restart"
        }
    )
}

/// Whether an update can begin, asked before the pull: the agent would refuse after it, with
/// the new commits already checked out.
fn update_allowed(v: &AppView, restart: bool, migrate: bool) -> Result<()> {
    let id = &v.spec.id;
    // The project's own command decides these: refused, not ignored.
    if let Some(t) = &v.spec.update_task {
        if !migrate {
            bail!("{id} updates with its own {t} task, which decides about migrations. Run the update without --no-migrate.");
        }
        if !restart && v.spec.update_self_restart {
            bail!("{id} updates with its own {t} task, which restarts the app itself. Run the update without --no-restart.");
        }
    }
    if v.update.as_ref().is_some_and(|u| u.running) {
        bail!("{id} is being updated already.");
    }
    if let Some(t) = v.task.as_ref().filter(|t| t.running) {
        bail!(
            "A task is running for {id}: {}. Wait for it to end, then update.",
            t.name.as_deref().unwrap_or(&t.command)
        );
    }
    Ok(())
}

/// Pull the app's folder for an update, as the user who runs this. `interactive` lets Git ask
/// for credentials. Prints nothing: the MCP server's output is its protocol.
async fn pull_app(v: &AppView, interactive: bool) -> Result<keeprun_core::git::Pulled> {
    let (cwd, since) = (v.spec.cwd.clone(), v.deployed.clone());
    tokio::task::spawn_blocking(move || {
        keeprun_core::git::pull_since(&cwd, since.as_deref(), interactive).map_err(|e| {
            if e == "no-git" {
                return anyhow::anyhow!("Git is not installed or not on PATH.");
            }
            match keeprun_core::git::blocked_pull(&cwd, &e) {
                Some(b) => anyhow::anyhow!(
                    "Git did not pull in {}: the pull would overwrite changes made to these files on this computer: {}. {}",
                    cwd.display(),
                    b.files.join(", "),
                    if b.tools_only {
                        format!(
                            "Only npm and TypeScript tools rewrite these files by themselves. Discard their changes with git checkout -- {}, then update again.",
                            b.files.join(" ")
                        )
                    } else {
                        "Commit, stash or undo the changes, then update again.".to_string()
                    }
                ),
                None => anyhow::anyhow!("git pull in {}: {e}", cwd.display()),
            }
        })
    })
    .await?
}

/// What to ask the agent after the pull.
fn update_request(
    v: &AppView,
    pulled: &keeprun_core::git::Pulled,
    restart: bool,
    migrate: bool,
) -> Result<update::Request> {
    let id = &v.spec.id;
    let body = update::Request::after_pull(&v.spec, pulled).map_err(|e| {
        anyhow::anyhow!("{e}\n{id} runs on as it was, and the update is still owed.")
    })?;
    Ok(update::Request {
        restart,
        migrate,
        ..body
    })
}

/// Start the update in the agent and print its steps and their output until it ends. None
/// when the app is up to date. Ctrl+C ends the running step; the update then stops there.
async fn follow_update(
    c: &Client,
    id: &str,
    body: &update::Request,
) -> Result<Option<update::Run>> {
    // Connect first so no output is missed, then skip the history the agent sends.
    let mut ws = c.logs(id).await?;
    loop {
        tokio::select! {
            msg = ws.next() => if msg.is_none() { return Err(c.unreachable()) },
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => break,
        }
    }
    let begun: update::Started = c
        .send(Method::POST, &format!("/apps/{}/update", enc(id)), body)
        .await?;
    if !begun.started {
        return Ok(None);
    }
    let since = begun.app.update.map_or(0, |u| u.started_at);
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(300));
    let mut told = String::new();
    loop {
        tokio::select! {
            msg = ws.next() => match msg {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(l) = serde_json::from_str::<LogLine>(&t) {
                        if l.task && l.ts >= since {
                            print_line(&l);
                        }
                    }
                }
                Some(Ok(_)) => {}
                _ => bail!("Connection to the agent closed. The update goes on in the agent: kr status {id}"),
            },
            _ = tick.tick() => {
                let a: AppView = c.get(&format!("/apps/{}", enc(id))).await?;
                let Some(run) = a.update else { return Ok(None) };
                if !run.running {
                    // The last lines of a failed build say why it failed.
                    while let Ok(Some(Ok(msg))) =
                        tokio::time::timeout(std::time::Duration::from_millis(200), ws.next()).await
                    {
                        let Message::Text(t) = msg else { continue };
                        if let Ok(l) = serde_json::from_str::<LogLine>(&t) {
                            if l.task && l.ts >= since {
                                print_line(&l);
                            }
                        }
                    }
                    return Ok(Some(run));
                }
                let step = run.step.unwrap_or_default();
                if step != told {
                    match step.as_str() {
                        "stop" => println!("Stopping {id} for the build."),
                        "start" | "restart" => println!("Starting {id} on the new code."),
                        _ => {}
                    }
                    told = step;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                let _ = c
                    .call::<AppView>(Method::POST, &format!("/apps/{}/tasks/stop", enc(id)), None::<&()>)
                    .await;
            }
        }
    }
}

async fn action(c: &Client, app: &str, verb: &str, json: bool) -> Result<()> {
    let v: AppView = c
        .call(
            Method::POST,
            &format!("/apps/{}/{verb}", enc(app)),
            None::<&()>,
        )
        .await?
        .context("Empty response")?;
    if json {
        return print_json(&masked(v));
    }
    let pid = v.pid.map(|p| format!(" (PID {p})")).unwrap_or_default();
    println!("{}: {}{}", v.spec.id, v.state, pid);
    Ok(())
}

/// The command after `--` as one command line for cmd.exe. The shell already split it into
/// arguments and took off their quotes, so an argument with spaces or cmd.exe signs, such as
/// `C:\Program Files\nodejs\node.exe` or `console.log(a, b)`, gets its quotes back. One
/// argument is a whole command line (`-- "npm run migrate"`) unless it names a file.
fn join_command(args: &[String]) -> String {
    let needs_quotes = |a: &str| {
        !a.contains('"')
            && (a.is_empty() || a.contains([' ', '\t', '&', '|', '<', '>', '^', '(', ')']))
    };
    match args {
        [one] if !(needs_quotes(one) && std::path::Path::new(one).is_file()) => one.clone(),
        _ => args
            .iter()
            .map(|a| {
                if needs_quotes(a) {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[cfg(test)]
mod tests {
    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tasks_are_named_as_they_are_typed() {
        use super::{task_command, Cli};
        assert_eq!(task_command("build"), "kr build");
        assert_eq!(task_command("update"), "kr run update");
        assert_eq!(task_command("pull"), "kr run pull");
        assert_eq!(task_command("load data"), "kr run \"load data\"");
        // The desktop app has the same words.
        use clap::CommandFactory;
        let ts = include_str!("../../../apps/desktop/src/lib/api.ts");
        let words = ts.split_once("KR_WORDS = new Set(").unwrap().1;
        let words = words.split('"').nth(1).unwrap();
        for c in Cli::command().get_subcommands() {
            for n in std::iter::once(c.get_name()).chain(c.get_all_aliases()) {
                assert!(
                    words.split(' ').any(|w| w == n),
                    "KR_WORDS in api.ts misses {n}"
                );
            }
        }
    }

    fn view(id: &str, name: &str) -> super::AppView {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "cwd": "C:\\x", "command": "x",
            "env": { "API_KEY": "hidden", "PORT": "1" }, "secrets": ["API_KEY"],
            "state": "running", "pid": 1, "exit_code": null, "started_at": null,
            "next_restart_at": null, "stats": null
        }))
        .unwrap()
    }

    #[test]
    fn an_id_wins_over_a_name_and_a_shared_name_picks_nothing() {
        use super::find;
        // "web" was renamed, and another app took its old name.
        let apps = [
            view("old", "web"),
            view("web", "Shop"),
            view("a", "Same"),
            view("b", "same"),
        ];
        assert_eq!(find(&apps, "WEB").unwrap().unwrap().spec.id, "web");
        assert_eq!(find(&apps, "shop").unwrap().unwrap().spec.id, "web");
        assert!(find(&apps, "same")
            .unwrap_err()
            .to_string()
            .contains("a, b"));
        assert!(find(&apps, "none").unwrap().is_none());
    }

    #[test]
    fn json_output_masks_secrets() {
        let text = serde_json::to_string(&super::masked(view("a", "a"))).unwrap();
        assert!(
            !text.contains("hidden") && text.contains("API_KEY"),
            "{text}"
        );
        assert!(text.contains(r#""PORT":"1""#), "{text}");
    }

    #[test]
    fn a_git_url_is_not_a_folder() {
        use super::looks_like_path;
        for url in [
            "https://github.com/acme/x.git",
            "git@github.com:acme/x.git",
            "file:///C:/x",
        ] {
            assert!(!looks_like_path(url), "{url}");
        }
        for dir in [".", r"..\web", r"C:\apps\x", "apps/x"] {
            assert!(looks_like_path(dir), "{dir}");
        }
    }

    #[test]
    fn ports_lines() {
        use keeprun_core::model::{HeldPort, PortHolder, PortsReport};
        let r = PortsReport {
            listening: vec![PortHolder {
                port: 3000,
                pid: 4120,
                process: "node.exe".into(),
                addresses: vec!["0.0.0.0".into(), "::".into()],
                local_only: false,
                app: Some("hr-portal".into()),
                folder: None,
            }],
            held: vec![HeldPort {
                port: 3001,
                held_until: 1_090,
                label: Some(r"C:\src\api".into()),
            }],
            reserved: None,
        };
        let lines = super::ports_text(&r, Some(3000), 1_000);
        assert_eq!(
            lines[0],
            "3000   4120    node.exe               0.0.0.0, ::  app hr-portal"
        );
        assert_eq!(lines[1], r"3001   held for 1:30 more for C:\src\api");
        assert!(lines[2].contains("kr restart hr-portal"));
        let none = super::ports_text(&PortsReport::default(), Some(5173), 0);
        assert_eq!(none, ["Nothing listens on port 5173, and it is not held."]);
    }

    #[test]
    fn add_takes_a_path_as_the_folder() {
        use super::looks_like_path;
        for p in [".", "..", r"..\web", "./web", r"C:\apps\web", "C:"] {
            assert!(looks_like_path(p), "{p}");
        }
        for n in ["web", "hr-portal", "my app"] {
            assert!(!looks_like_path(n), "{n}");
        }
    }

    #[test]
    fn command_after_dashes_keeps_its_arguments() {
        use super::join_command;
        assert_eq!(
            join_command(&args(&["npm", "run", "db:migrate"])),
            "npm run db:migrate"
        );
        assert_eq!(
            join_command(&args(&[
                r"C:\Program Files\nodejs\node.exe",
                "-e",
                "console.log(1, 2)"
            ])),
            r#""C:\Program Files\nodejs\node.exe" -e "console.log(1, 2)""#
        );
        // already quoted by the user, e.g. '"C:\Program Files\x.exe"' in PowerShell
        assert_eq!(
            join_command(&args(&[r#""C:\Program Files\x.exe""#, "a"])),
            r#""C:\Program Files\x.exe" a"#
        );
        assert_eq!(join_command(&args(&["echo", ""])), r#"echo """#);
        // one argument is a whole command line
        assert_eq!(join_command(&args(&["npm run migrate"])), "npm run migrate");
    }

    #[test]
    fn dates() {
        assert_eq!(super::time(0), "1970-01-01 00:00:00Z");
        assert_eq!(super::time(951_782_400_000), "2000-02-29 00:00:00Z");
    }
}
