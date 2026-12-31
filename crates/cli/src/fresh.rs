//! `keeprun check --fresh`: does the project work from what is in Git, on a computer that has
//! nothing else? Clones the last commit into a temporary folder, runs the install and build
//! steps, starts the app on a free port and waits until it listens. Everything it started is
//! stopped and the folder removed at the end, also when a step fails.
//!
//! It runs without the agent, as the user who runs the check.

use keeprun_core::model::TaskSpec;
use keeprun_core::{build, detect, git, update};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::File;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long an install or a build may take.
const TASK_LIMIT: Duration = Duration::from_secs(20 * 60);
/// Lines of output shown when a step fails.
const TAIL: usize = 30;

pub struct Options {
    pub mode: Option<String>,
    /// Variables for the tasks and the app, from `--env-file`.
    pub env: BTreeMap<String, String>,
    /// How long the app may take to listen.
    pub start_limit: Duration,
}

#[derive(Debug, Serialize)]
pub struct Step {
    /// "clone", the name of a task, or "start".
    pub name: String,
    pub ok: bool,
    pub seconds: u64,
    /// What happened, for a step that failed or that has something to add.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// The temporary folder. Dropping it removes it.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        // A process that just ended may hold a file for a moment.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        eprintln!("Warning: {} could not be removed.", self.0.display());
    }
}

/// A running command. Dropping it ends the command and every process it started.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &self.0.id().to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Start `command` through cmd.exe, as the agent does, with its output in `log`.
fn spawn(
    command: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    log: &Path,
) -> Result<Running, String> {
    let out = File::create(log).map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new("cmd.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(format!("/D /S /C \"{command}\""));
    }
    #[cfg(not(windows))]
    cmd.args(["/C", command]);
    // Set in some terminals, it stops cmd.exe from finding `start.cmd` in the app folder. The
    // agent has no such variable.
    cmd.env_remove("NoDefaultCurrentDirectoryInExePath");
    cmd.current_dir(cwd)
        .envs(env)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map(Running)
        .map_err(|e| format!("Cannot run {command}: {e}"))
}

/// The last lines of a step's output.
fn tail(log: &Path) -> String {
    let text = String::from_utf8_lossy(&std::fs::read(log).unwrap_or_default()).into_owned();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(TAIL)..].join("\n")
}

fn with_output(what: String, log: &Path) -> String {
    let out = tail(log);
    if out.is_empty() {
        format!("{what} It printed nothing.")
    } else {
        format!("{what} Its last output:\n{out}")
    }
}

fn run_task(
    command: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    log: &Path,
) -> Result<Option<String>, String> {
    let mut p = spawn(command, cwd, env, log)?;
    let start = Instant::now();
    loop {
        if let Some(s) = p.0.try_wait().map_err(|e| e.to_string())? {
            return if s.success() {
                Ok(None)
            } else {
                let code = s.code().unwrap_or(-1);
                Err(with_output(
                    format!("{command} failed with exit code {code}."),
                    log,
                ))
            };
        }
        if start.elapsed() > TASK_LIMIT {
            let minutes = TASK_LIMIT.as_secs() / 60;
            return Err(with_output(
                format!("{command} did not finish in {minutes} minutes."),
                log,
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn listens(port: u16) -> bool {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
    .iter()
    .any(|a| TcpStream::connect_timeout(a, Duration::from_millis(300)).is_ok())
}

/// Start the app and wait until it listens on `port`. `named` is the port keeprun.json names,
/// to tell an app that ignores PORT from one that does not start.
fn start_app(
    command: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    log: &Path,
    port: u16,
    named: Option<u16>,
    limit: Duration,
) -> Result<Option<String>, String> {
    // A port that is taken already says nothing about this app.
    let named = named.filter(|p| *p != port && !listens(*p));
    let mut p = spawn(command, cwd, env, log)?;
    let start = Instant::now();
    loop {
        if let Some(s) = p.0.try_wait().map_err(|e| e.to_string())? {
            let code = s.code().unwrap_or(-1);
            return Err(with_output(
                format!("The app ended with exit code {code} before it listened on a port."),
                log,
            ));
        }
        if listens(port) {
            return Ok(None);
        }
        if let Some(n) = named.filter(|n| listens(*n)) {
            return Err(format!(
                "The app listens on port {n} and ignores PORT, which was {port}. Read PORT, so \
                 the port can be chosen on the server."
            ));
        }
        if start.elapsed() > limit {
            let s = limit.as_secs();
            return Err(with_output(
                format!("The app did not listen on PORT ({port}) within {s} seconds."),
                log,
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Check the last commit of the project in `dir`. `report` is called after every step, so the
/// user sees where it is. Stops at the first step that fails.
pub fn run(dir: &Path, o: &Options, mut report: impl FnMut(&Step)) -> Result<Vec<Step>, String> {
    let (top, _) = build::repo(dir)
        .ok_or("The folder is not in a Git repository, so there is no commit to check.")?;
    let inside = dir
        .strip_prefix(&top)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let base = std::env::temp_dir().join(format!("keeprun-fresh-{}", std::process::id()));
    std::fs::create_dir(&base).map_err(|e| format!("Cannot create {}: {e}", base.display()))?;
    let temp = Temp(base);
    let log = temp.0.join("output.log");
    let clone = temp.0.join("app");
    let mut steps: Vec<Step> = vec![];
    let mut step = |name: &str, f: &mut dyn FnMut() -> Result<Option<String>, String>| {
        let start = Instant::now();
        let r = f();
        let s = Step {
            name: name.into(),
            ok: r.is_ok(),
            seconds: start.elapsed().as_secs(),
            text: r.unwrap_or_else(Some),
        };
        report(&s);
        steps.push(s);
        steps.last().is_some_and(|s| s.ok)
    };

    let url = format!("file:///{}", top.display().to_string().replace('\\', "/"));
    let cloned = step("clone", &mut || {
        git::clone(&url, &clone, None, false)?;
        let left = git::local_changes(dir).map_or(0, |b| b.files.len());
        Ok((left > 0).then(|| {
            format!("{left} changed files are not committed, so they are not part of this check.")
        }))
    });
    if !cloned {
        return Ok(steps);
    }

    let cwd = clone.join(inside);
    let d = detect::detect_in_mode(&cwd, o.mode.as_deref())?;
    let tasks: Vec<TaskSpec> = d
        .tasks
        .iter()
        .map(|t| TaskSpec {
            name: t.name.clone(),
            command: t.command.clone(),
        })
        .collect();
    let mut env = o.env.clone();
    // With a keeprun.json, its steps by name. Without, what an update would pick.
    let named = |step: &str| tasks.iter().find(|t| t.name == step);
    let (install, build) = match d.project {
        Some(_) => (named("install"), named("build")),
        None => (update::install_task(&tasks), build::task(&tasks)),
    };
    let build = build.filter(|b| install.is_none_or(|i| i.name != b.name));
    // As the agent does: the project's Python environment comes first.
    if let Some(scripts) = detect::venv_scripts(&cwd) {
        let own = env.keys().find(|k| k.eq_ignore_ascii_case("PATH")).cloned();
        let path = own
            .and_then(|k| env.remove(&k))
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        env.insert("PATH".into(), format!("{};{path}", scripts.display()));
    }
    for t in install.into_iter().chain(build) {
        if !step(&t.name, &mut || run_task(&t.command, &cwd, &env, &log)) {
            return Ok(steps);
        }
    }

    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .map_err(|e| format!("No free port was found: {e}"))?
        .port();
    env.insert("PORT".into(), port.to_string());
    let Some(run) = d.suggestions.first() else {
        step("start", &mut || Err("Nothing starts the app.".into()));
        return Ok(steps);
    };
    step("start", &mut || {
        start_app(&run.command, &cwd, &env, &log, port, d.port, o.start_limit)
    });
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, file: &str, script: &str) -> Option<PathBuf> {
        let dir =
            std::env::temp_dir().join(format!("keeprun-fresh-t-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keeprun.json"), file).unwrap();
        std::fs::write(dir.join("serve.ps1"), script).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        (git(&["init", "--quiet"]) && git(&["add", "."]) && git(&["commit", "--quiet", "-m", "x"]))
            .then_some(dir)
    }

    const LISTEN: &str = "$l = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, [int]$env:PORT); $l.Start(); Start-Sleep 60";

    fn options() -> Options {
        Options {
            mode: None,
            env: BTreeMap::new(),
            start_limit: Duration::from_secs(40),
        }
    }

    /// One test, since the temporary folder is named after the process.
    #[test]
    fn checks_the_commit_and_not_the_folder() {
        let run_ps = r#"powershell -NoProfile -ExecutionPolicy Bypass -File serve.ps1"#;
        let file = format!(
            r#"{{"run":"{run_ps}","build":"if not exist missing.txt (echo made> built.txt) else (exit 3)"}}"#
        );
        let Some(dir) = project("ok", &file, LISTEN) else {
            return;
        };
        // Not committed, so a clone does not have it: the build works all the same.
        std::fs::write(dir.join("missing.txt"), "").unwrap();
        std::fs::write(dir.join("serve.ps1"), "exit 9").unwrap();
        let steps = run(&dir, &options(), |_| {}).unwrap();
        let names: Vec<&str> = steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["clone", "build", "start"], "{steps:?}");
        assert!(steps.iter().all(|s| s.ok), "{steps:?}");
        assert!(steps[0].text.as_deref().unwrap().contains("not committed"));
        assert!(!dir.join("built.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);

        let bad = format!(r#"{{"run":"{run_ps}"}}"#);
        let dir = project("bad", &bad, "Write-Output 'no database'; exit 4").unwrap();
        let steps = run(&dir, &options(), |_| {}).unwrap();
        let last = steps.last().unwrap();
        assert!(!last.ok);
        let text = last.text.as_deref().unwrap();
        assert!(
            text.contains("exit code 4") && text.contains("no database"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);

        let left = std::env::temp_dir().join(format!("keeprun-fresh-{}", std::process::id()));
        assert!(!left.exists());
    }
}
