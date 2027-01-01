//! `keeprun mcp`: a Model Context Protocol server over stdio, so coding agents and MCP clients
//! check status, read logs and restart apps with typed tools instead of a shell.
//!
//! JSON-RPC 2.0, one message per line. It uses the agent's local API with the user's token,
//! so there is no new port or service. Environment values are never returned, only keys.
//! Tools that take an app default to the app whose folder holds the current folder: an agent
//! started in a project folder names nothing.

use crate::{enc, owner, Client};
use anyhow::{anyhow, bail, Context, Result};
use keeprun_core::client::Method;
use keeprun_core::model::{
    AppState, AppView, Event, FreePort, FreePortRequest, IssueReport, LogLevel, LogLine,
    PortsReport, RunTask, Stream,
};
use keeprun_core::update::Started;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Protocol versions this server speaks, newest first.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_LOG_LINES: usize = 2000;

/// What the agent may do through this server.
#[derive(Clone, Copy)]
pub struct Access {
    /// Start, stop and restart apps.
    pub control: bool,
    /// Run saved tasks.
    pub tasks: bool,
}

pub async fn serve(client: Client, access: Access) -> Result<()> {
    let server = Server {
        client,
        access,
        cwd: std::env::current_dir().unwrap_or_default(),
    };
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let mut replies = vec![];
                for msg in batch {
                    if let Some(r) = server.handle(msg).await {
                        replies.push(r);
                    }
                }
                (!replies.is_empty()).then_some(Value::Array(replies))
            }
            Ok(msg) => server.handle(msg).await,
            Err(e) => Some(error(Value::Null, -32700, &format!("Parse error: {e}"))),
        };
        if let Some(r) = reply {
            out.write_all(format!("{r}\n").as_bytes()).await?;
            out.flush().await?;
        }
    }
    Ok(())
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

struct Server {
    client: Client,
    access: Access,
    cwd: PathBuf,
}

impl Server {
    /// Answer one message. Notifications get no answer.
    async fn handle(&self, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let id = id?;
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools() })),
            "tools/call" => Ok(self.call(&params).await),
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            _ => Err(error(
                id.clone(),
                -32601,
                &format!("Method not found: {method}"),
            )),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => e,
        })
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = asked
            .filter(|v| VERSIONS.contains(v))
            .unwrap_or(VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "keeprun", "version": env!("CARGO_PKG_VERSION") },
            "instructions": keeprun_core::agent_rules::mcp_instructions()
        })
    }

    fn tools(&self) -> Vec<Value> {
        let app = json!({
            "type": "string",
            "description": "App id from list_apps. Defaults to the app whose folder holds the current folder."
        });
        let read_only = json!({ "readOnlyHint": true, "openWorldHint": false });
        let mut tools = vec![
            json!({
                "name": "list_apps",
                "title": "List apps",
                "description": "Every app Keeprun runs, with state, URL, ports, folder and command, and any errors it is printing.",
                "inputSchema": { "type": "object", "properties": {} },
                "annotations": read_only,
            }),
            json!({
                "name": "app_status",
                "title": "App status",
                "description": "State, URL, ports, CPU, memory (in total and for each process), uptime, restarts and current errors of one app, whether its database needs migrating, plus copies running outside Keeprun.",
                "inputSchema": { "type": "object", "properties": { "app": app } },
                "annotations": read_only,
            }),
            json!({
                "name": "read_logs",
                "title": "Read logs",
                "description": "Output of the current run of an app, oldest first. After a crash or a restart, run \"previous\" gives the output of the run before it. Errors and the stack traces under them are marked ERR, warnings WRN, Keeprun's own lines SYS.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "app": app,
                        "tail": { "type": "integer", "minimum": 1, "maximum": MAX_LOG_LINES, "default": 200, "description": "Number of recent lines." },
                        "errors_only": { "type": "boolean", "default": false, "description": "Only error lines, with the stack traces and code frames under them. Notices and warnings that tools print to stderr are left out." },
                        "search": { "type": "string", "description": "Only lines that contain this text, ignoring case." },
                        "run": { "type": "string", "enum": ["current", "previous"], "default": "current", "description": "Which run to read." }
                    }
                },
                "annotations": read_only,
            }),
            json!({
                "name": "get_errors",
                "title": "Get errors",
                "description": "Errors the app printed while running, with the output around them and the folder and commands to fix and check it. Also a fix prompt when the app ignores the port Keeprun gives it or listens only on this computer. Empty when there is nothing to fix.",
                "inputSchema": { "type": "object", "properties": { "app": app } },
                "annotations": read_only,
            }),
            json!({
                "name": "list_events",
                "title": "List events",
                "description": "Recent events, newest first: started, stopped, crashed, restarted, config changed.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "app": { "type": "string", "description": "App id. Leave out for every app." },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 30 }
                    }
                },
                "annotations": read_only,
            }),
            json!({
                "name": "free_port",
                "title": "Free port",
                "description": "A free TCP port for a server you start yourself (tests, a scratch or preview server, a second worktree). Call it before starting such a server instead of trying 3000, 3001... and pass the port to it (PORT=<port>, --port <port>). Keeprun holds the port for hold_secs (5 minutes), so no other agent, and no app Keeprun runs, gets it meanwhile; start the server within that time. Ports Keeprun apps are set to are skipped. Not for an app Keeprun runs: restart that with restart_app. Returns {port, held_until (Unix seconds), hold_secs, source}.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "prefer": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "Use this port when it is free, e.g. the port the project usually takes." },
                        "for": { "type": "string", "description": "Who the port is for, shown by who_is_on_port. Defaults to the current folder." }
                    }
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            }),
            json!({
                "name": "who_is_on_port",
                "title": "Who is on a port",
                "description": "Which process listens on a TCP port (e.g. why port 3000 is already in use): process name, PID, the addresses it listens at, whether only this computer can open it, and the Keeprun app it belongs to, with that app's folder. Also the ports free_port is holding. Leave out port for every listening port.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "port": { "type": "integer", "minimum": 1, "maximum": 65535 }
                    }
                },
                "annotations": read_only,
            }),
        ];
        if self.access.control {
            for (name, title, description) in [
                ("start_app", "Start app", "Start an app and wait until it runs. Copies of it running outside Keeprun are ended first."),
                ("stop_app", "Stop app", "Stop an app and its whole process tree. It stays stopped until started again."),
                ("restart_app", "Restart app", "Restart an app, e.g. after changing config, env files or dependencies, and wait until it runs. Returns its state and the first output of the new run."),
            ] {
                tools.push(json!({
                    "name": name,
                    "title": title,
                    "description": description,
                    "inputSchema": { "type": "object", "properties": { "app": app } },
                    "annotations": { "destructiveHint": name == "stop_app", "idempotentHint": name != "restart_app", "openWorldHint": false },
                }));
            }
            tools.push(json!({
                "name": "migrate_app",
                "title": "Migrate and restart",
                "description": "Apply pending database migrations: run the app's saved migrate task (never one that creates, resets or rolls back migrations), then restart the app, or start it if it failed. Returns the task output and the state of the new run. Use it when app_status shows migration_needed, or after adding or pulling a migration.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "app": app,
                        "restart": { "type": "boolean", "default": true, "description": "Restart the app after a successful migration." }
                    }
                },
                "annotations": { "destructiveHint": true, "openWorldHint": false },
            }));
        }
        if self.access.tasks {
            tools.push(json!({
                "name": "add_app",
                "title": "Add app",
                "description": "Add an app to Keeprun from a folder, or clone it from a Git URL first. The run command, tasks and port come from the project's keeprun.json, or else are detected. A clone uses this computer's Git credentials and goes to the user's clone folder unless dir is given. Returns the new app.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "source": { "type": "string", "description": "An app folder, or a Git URL (https or git@) to clone. Defaults to the current folder." },
                        "dir": { "type": "string", "description": "With a Git URL: the folder to clone into. Defaults to <clone folder>\\<repo name>." },
                        "branch": { "type": "string", "description": "With a Git URL: the branch to check out. Defaults to the remote's default branch." },
                        "name": { "type": "string", "description": "App name. Defaults to the detected name." },
                        "mode": { "type": "string", "description": "When the project's keeprun.json names commands per mode (e.g. demo, production): the mode to add the app in. Defaults to the user's mode set with `keeprun mode`. Without either, such a project is refused with the list of its modes: ask the user which one, never guess." },
                        "start": { "type": "boolean", "default": false, "description": "Start the app after adding it. Not done when a copy of the app already runs outside Keeprun, since starting would end that copy." }
                    }
                },
                "annotations": { "destructiveHint": false, "openWorldHint": true },
            }));
            tools.push(json!({
                "name": "update_app",
                "title": "Update app",
                "description": "Bring an app to the newest code: pull its Git branch (fast-forward only, with this computer's Git credentials), then run the install, build and migrate steps the change needs, or the project's own update command, and restart the app. Also runs what an earlier update left undone, and the first install and build of a fresh clone. A stopped app stays stopped. Changes on this computer that stop the pull are reported, never discarded. Use it when app_status shows build_needed or update_owed. Returns what was done, the output and the state.",
                "inputSchema": { "type": "object", "properties": { "app": app } },
                "annotations": { "destructiveHint": true, "openWorldHint": true },
            }));
            tools.push(json!({
                "name": "run_task",
                "title": "Run task",
                "description": "Run a saved task of an app (e.g. build, migrate, test) and return its output once it ends.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "app": app,
                        "task": { "type": "string", "description": "Saved task name. app_status lists them." }
                    },
                    "required": ["task"]
                },
                "annotations": { "destructiveHint": true, "openWorldHint": false },
            }));
        }
        tools
    }

    async fn call(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        match self.run(name, &args).await {
            Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
            Err(e) => {
                json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true })
            }
        }
    }

    async fn run(&self, name: &str, args: &Value) -> Result<String> {
        let control = matches!(
            name,
            "start_app" | "stop_app" | "restart_app" | "migrate_app"
        );
        if control && !self.access.control {
            bail!("This Keeprun MCP server is read-only. Start it without --read-only to allow {name}.");
        }
        if name == "run_task" && !self.access.tasks {
            bail!("Running tasks is off. Start the server with --allow-tasks to allow it.");
        }
        // Pulled code runs, so an update is gated like tasks.
        if name == "update_app" && !self.access.tasks {
            bail!("Updating apps is off. Start the server with --allow-tasks to allow it, or ask the user to run `keeprun update <app>`.");
        }
        // Adding an app runs its project's commands, so it is gated like tasks.
        if name == "add_app" && !self.access.tasks {
            bail!("Adding apps is off. Start the server with --allow-tasks to allow it.");
        }
        match name {
            "free_port" => {
                let prefer = match args.get("prefer") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(
                        v.as_u64()
                            .and_then(|p| u16::try_from(p).ok())
                            .filter(|p| *p != 0)
                            .context("prefer must be a port from 1 to 65535")?,
                    ),
                };
                let label = args
                    .get("for")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| Some(self.cwd.display().to_string()));
                let p: FreePort = self
                    .client
                    .send(
                        Method::POST,
                        "/ports/free",
                        &FreePortRequest { prefer, label },
                    )
                    .await?;
                Ok(to_text(&json!(p)))
            }
            "who_is_on_port" => {
                let path = match args.get("port").and_then(Value::as_u64) {
                    Some(p @ 1..=65535) => format!("/ports?port={p}"),
                    Some(_) => bail!("port must be from 1 to 65535"),
                    None => "/ports".into(),
                };
                let r: PortsReport = self.client.get(&path).await?;
                if r.listening.is_empty() && r.held.is_empty() {
                    return Ok(match r.reserved {
                        Some((lo, hi)) => format!("Nothing listens on that port, and nothing can: Windows reserves ports {lo} to {hi}. Call free_port for one to use."),
                        None if path == "/ports" => "Nothing listens on a TCP port.".into(),
                        None => "Nothing listens on that port, and it is not held. It is free to use.".into(),
                    });
                }
                Ok(to_text(&json!(r)))
            }
            "list_apps" => {
                let apps: Vec<AppView> = self.client.get("/apps").await?;
                if apps.is_empty() {
                    return Ok("No apps yet. Add one in the Keeprun app or with `keeprun add --cwd <folder>`.".into());
                }
                let here = crate::owners(&apps, &self.cwd);
                Ok(to_text(&json!(apps
                    .iter()
                    .map(|a| {
                        let mut v = self.allowed(summary(a), a);
                        if here.iter().any(|h| h.spec.id == a.spec.id) {
                            v["current_folder"] = json!(true);
                        }
                        v
                    })
                    .collect::<Vec<_>>())))
            }
            "app_status" => {
                let a = self.app(args).await?;
                Ok(to_text(&self.detail(&a)))
            }
            "read_logs" => {
                let a = self.app(args).await?;
                let tail = args
                    .get("tail")
                    .and_then(Value::as_u64)
                    .unwrap_or(200)
                    .clamp(1, MAX_LOG_LINES as u64) as usize;
                let errors_only = args
                    .get("errors_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let search = args
                    .get("search")
                    .and_then(Value::as_str)
                    .map(str::to_lowercase)
                    .filter(|s| !s.is_empty());
                // Filters apply to the whole buffer, then the tail is taken.
                let fetch = if errors_only || search.is_some() {
                    MAX_LOG_LINES
                } else {
                    tail
                };
                let run = args.get("run").and_then(Value::as_str).unwrap_or("current");
                let lines: Vec<LogLine> = self
                    .client
                    .get(&format!(
                        "/apps/{}/logs/recent?tail={fetch}&run={}",
                        enc(&a.spec.id),
                        enc(run)
                    ))
                    .await?;
                let picked: Vec<&LogLine> = keeprun_core::model::current_run(&lines)
                    .into_iter()
                    .filter(|l| !errors_only || l.level == Some(LogLevel::Error))
                    .filter(|l| {
                        search
                            .as_ref()
                            .is_none_or(|q| l.text.to_lowercase().contains(q))
                    })
                    .collect();
                let picked = &picked[picked.len().saturating_sub(tail)..];
                if picked.is_empty() {
                    return Ok(format!(
                        "No matching output from {} ({}).",
                        a.spec.id,
                        state(&a)
                    ));
                }
                Ok(picked
                    .iter()
                    .map(|l| log_line(l))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "get_errors" => {
                let a = self.app(args).await?;
                let r: IssueReport = self
                    .client
                    .get(&format!("/apps/{}/issue", enc(&a.spec.id)))
                    .await?;
                let prompts: Vec<String> = r.prompt.into_iter().chain(r.port_prompt).collect();
                if prompts.is_empty() {
                    return Ok(format!(
                        "{} is {} and printed no errors that Keeprun knows in {}. read_logs has the whole output{}.",
                        a.spec.id,
                        state(&a),
                        if a.state.is_active() { "this run" } else { "its last run" },
                        if a.restarts > 0 {
                            ", and the output before the last restart with run set to previous"
                        } else {
                            ""
                        }
                    ));
                }
                Ok(prompts.join(
                    "
---

",
                ))
            }
            "list_events" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(30)
                    .clamp(1, 500);
                let path = match args.get("app").and_then(Value::as_str) {
                    Some(id) => format!("/apps/{}/events?limit={limit}", enc(id)),
                    None => format!("/events?limit={limit}"),
                };
                let events: Vec<Event> = self.client.get(&path).await?;
                if events.is_empty() {
                    return Ok("No events yet.".into());
                }
                Ok(events
                    .iter()
                    .map(|e| {
                        format!(
                            "{}  {:<8}  {:?}  {}",
                            time(e.ts),
                            e.app_id,
                            e.kind,
                            e.message
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            "start_app" | "restart_app" => {
                let a = self.app(args).await?;
                let verb = if name == "start_app" {
                    "start"
                } else {
                    "restart"
                };
                self.start(&a.spec.id, verb).await
            }
            "migrate_app" => {
                let a = self.app(args).await?;
                let restart = args.get("restart").and_then(Value::as_bool).unwrap_or(true);
                let Some(task) = keeprun_core::update::migrate_step(&a.spec) else {
                    bail!(
                        "{} has no migrate task. Ask the user to add one, e.g. `keeprun tasks {} --add migrate -- npx prisma migrate deploy`.",
                        a.spec.id,
                        a.spec.id
                    );
                };
                let (code, output) = self.run_saved(&a.spec.id, &task.name).await?;
                let head = match code {
                    Some(0) => format!("Migrate task \"{}\" succeeded.", task.name),
                    Some(c) => format!(
                        "Migrate task \"{}\" failed with exit code {c}. The app was not restarted.",
                        task.name
                    ),
                    None => format!(
                        "Migrate task \"{}\" did not finish in 10 minutes. Read its output later with read_logs.",
                        task.name
                    ),
                };
                let mut text = format!("{head}\n\n{output}");
                if code == Some(0) && restart {
                    let now: AppView = self
                        .client
                        .get(&format!("/apps/{}", enc(&a.spec.id)))
                        .await?;
                    let verb = match now.state {
                        s if s.is_active() => Some("restart"),
                        AppState::Failed | AppState::Exited => Some("start"),
                        _ => None,
                    };
                    match verb {
                        Some(v) => {
                            text.push_str("\n\n");
                            text.push_str(&self.start(&a.spec.id, v).await?);
                        }
                        None => text.push_str("\n\nThe app is stopped and was left stopped."),
                    }
                }
                Ok(text)
            }
            "add_app" => {
                let text = |k: &str| {
                    args.get(k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                };
                let source = text("source");
                let mut notes = vec![];
                let mut cloned = false;
                let cwd = match source.as_deref() {
                    Some(url) if keeprun_core::git::is_url(url) => {
                        let dest = match text("dir") {
                            Some(d) => std::path::absolute(&d)?,
                            None => keeprun_core::user::clone_dest(url).with_context(|| {
                                format!("Cannot tell a folder name from {url}. Give dir.")
                            })?,
                        };
                        let (u, d, b) = (url.to_string(), dest.clone(), text("branch"));
                        // No credential prompt: nobody may be at the screen to answer it.
                        tokio::task::spawn_blocking(move || {
                            keeprun_core::git::clone(&u, &d, b.as_deref(), false)
                        })
                        .await?
                        .map_err(|e| anyhow!("git clone failed: {e}"))?;
                        notes.push(format!("Cloned {url} into {}.", dest.display()));
                        cloned = true;
                        dest
                    }
                    Some(dir) => {
                        if text("dir").is_some() || text("branch").is_some() {
                            bail!("dir and branch go with a Git URL in source.");
                        }
                        std::path::absolute(dir)?
                    }
                    None => self.cwd.clone(),
                };
                let added = match crate::detected_app(&cwd, text("name"), text("mode")) {
                    Ok((body, warnings)) => {
                        notes.extend(warnings.iter().map(|w| format!("Warning: {w}")));
                        self.client.send(Method::POST, "/apps", &body).await
                    }
                    Err(e) => Err(e),
                };
                let a: AppView = added.map_err(|e| {
                    if cloned {
                        anyhow!(
                            "{e:#}\n\nThe clone stays in {}. Fix the cause, then call add_app with source set to that folder.",
                            cwd.display()
                        )
                    } else {
                        e
                    }
                })?;
                notes.push(format!("Added {} ({}).", a.spec.id, a.spec.command));
                let start = args.get("start").and_then(Value::as_bool).unwrap_or(false);
                let never_built = a.not_set_up();
                if start && never_built {
                    notes.push(format!(
                        "Not started: nothing is installed or built here yet. Call update_app with app \"{}\", which installs and builds, then start_app.",
                        a.spec.id
                    ));
                }
                let start = start && !never_built;
                if let Some(o) = a.outside.first().filter(|_| start) {
                    notes.push(format!(
                        "Not started: a copy of this app already runs outside Keeprun, {} (PID {}), and starting it in Keeprun would end that copy. Ask the user before calling start_app, which ends it.",
                        o.name, o.pid
                    ));
                } else if start {
                    notes.push(self.start(&a.spec.id, "start").await?);
                } else {
                    notes.push(to_text(&self.detail(&a)));
                }
                Ok(notes.join("\n\n"))
            }
            "update_app" => self.update(self.app(args).await?).await,
            "stop_app" => {
                let a = self.app(args).await?;
                let a: AppView = self
                    .client
                    .send(
                        Method::POST,
                        &format!("/apps/{}/stop", enc(&a.spec.id)),
                        &json!({}),
                    )
                    .await?;
                Ok(format!("{} is {}.", a.spec.id, state(&a)))
            }
            "run_task" => {
                let a = self.app(args).await?;
                let task = args
                    .get("task")
                    .and_then(Value::as_str)
                    .context("Give the task name.")?;
                if !a.spec.tasks.iter().any(|t| t.name == task) {
                    let names: Vec<&str> = a.spec.tasks.iter().map(|t| t.name.as_str()).collect();
                    bail!(
                        "{} has no task \"{task}\". Saved tasks: {}.",
                        a.spec.id,
                        if names.is_empty() {
                            "none".into()
                        } else {
                            names.join(", ")
                        }
                    );
                }
                let (code, output) = self.run_saved(&a.spec.id, task).await?;
                let head = match code {
                    Some(0) => format!("Task \"{task}\" succeeded."),
                    Some(c) => format!("Task \"{task}\" failed with exit code {c}."),
                    None => format!("Task \"{task}\" is still running after 10 minutes, or ended without an exit code. Read its output with read_logs."),
                };
                Ok(format!("{head}\n\n{output}"))
            }
            _ => bail!("Unknown tool \"{name}\"."),
        }
    }

    fn detail(&self, a: &AppView) -> Value {
        self.allowed(detail(a), a)
    }

    /// `v`, with no advice to call a tool that is off.
    fn allowed(&self, mut v: Value, a: &AppView) -> Value {
        if !self.access.tasks && v["build_needed"].is_object() {
            v["build_needed"]["fix"] = json!(format!(
                "Ask the user to run `keeprun update {}`, which pulls, installs, builds and restarts.",
                a.spec.id
            ));
        }
        if !self.access.control && v["migration_needed"].is_object() {
            v["migration_needed"]["fix"] = json!(format!(
                "Ask the user to run `keeprun migrate {}`.",
                a.spec.id
            ));
        }
        v
    }

    /// The app named in `args`, or the one whose folder holds the current folder.
    async fn app(&self, args: &Value) -> Result<AppView> {
        if let Some(id) = args
            .get("app")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return self.client.get(&format!("/apps/{}", enc(id))).await;
        }
        let apps: Vec<AppView> = self.client.get("/apps").await?;
        owner(&apps, &self.cwd)?.cloned().ok_or_else(|| {
            let ids: Vec<&str> = apps.iter().map(|a| a.spec.id.as_str()).collect();
            anyhow!(
                "No app runs from {}. Name one with \"app\": {}.",
                self.cwd.display(),
                if ids.is_empty() {
                    "there are no apps yet".into()
                } else {
                    ids.join(", ")
                }
            )
        })
    }

    /// Start or restart, wait for it to settle, and describe the new run.
    async fn start(&self, id: &str, verb: &str) -> Result<String> {
        let since = crate::now_ms();
        let _: AppView = self
            .client
            .send(
                Method::POST,
                &format!("/apps/{}/{verb}", enc(id)),
                &json!({}),
            )
            .await?;
        let a = self.client.settle(id).await?;
        let lines: Vec<LogLine> = self
            .client
            .get(&format!("/apps/{}/logs/recent?tail=60", enc(id)))
            .await?;
        // From the new run's start line on: a restart first logs the old run stopping.
        let recent: Vec<&LogLine> = lines.iter().filter(|l| l.ts >= since).collect();
        let from = recent
            .iter()
            .rposition(|l| l.stream == Stream::System && l.text.starts_with("Started:"))
            .unwrap_or(0);
        let new: Vec<String> = recent[from..].iter().map(|l| log_line(l)).collect();
        let mut text = to_text(&self.detail(&a));
        if !new.is_empty() {
            text.push_str("\n\nOutput of the new run:\n");
            text.push_str(&new.join("\n"));
        }
        Ok(text)
    }

    /// Pull as the user, let the agent run the steps, and wait for them up to 10 minutes. Never
    /// asks for credentials: nobody may be at the screen.
    async fn update(&self, a: AppView) -> Result<String> {
        let id = a.spec.id.clone();
        crate::update_allowed(&a, true, true)?;
        let pulled = crate::pull_app(&a, false).await?;
        let body = crate::update_request(&a, &pulled, true, true)?;
        let begun: Started = self
            .client
            .send(Method::POST, &format!("/apps/{}/update", enc(&id)), &body)
            .await?;
        let Some(since) = begun
            .app
            .update
            .as_ref()
            .filter(|_| begun.started)
            .map(|u| u.started_at)
        else {
            return Ok(format!("{id} is up to date and {}.", state(&begun.app)));
        };
        let mut now = begun.app;
        for _ in 0..1200 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            now = self.client.get(&format!("/apps/{}", enc(&id))).await?;
            if !now.update.as_ref().is_some_and(|u| u.running) {
                break;
            }
        }
        let run = now.update.clone().unwrap_or_default();
        let mut text = match &run.error {
            _ if run.running => format!(
                "The update is still running after 10 minutes, at its {} step. It goes on by itself: app_status says how it ends.",
                run.step.as_deref().unwrap_or("next")
            ),
            Some(e) if now.update_owed => format!(
                "Update failed: {e} {id} is {}. Fix the cause, then call update_app again: it runs the steps that are left.",
                state(&now)
            ),
            Some(e) => format!("Update failed: {e} {id} is {}.", state(&now)),
            None => keeprun_core::update::summary(run.commits, &run.done),
        };
        for n in &run.notes {
            text.push(' ');
            text.push_str(&n.text(&id));
        }
        let output = self.task_output(&id, since).await?;
        if !output.is_empty() {
            text.push_str(&format!("\n\nOutput of the steps:\n{output}"));
        }
        text.push_str(&format!("\n\n{}", to_text(&self.detail(&now))));
        Ok(text)
    }

    /// Run a saved task and wait for it, up to 10 minutes. Returns its exit code (None when
    /// it did not end or gave none) and its output.
    async fn run_saved(&self, id: &str, task: &str) -> Result<(Option<i32>, String)> {
        let since = crate::now_ms();
        let body = RunTask {
            name: Some(task.into()),
            command: None,
            restart: false,
            start: false,
        };
        let _: AppView = self
            .client
            .send(Method::POST, &format!("/apps/{}/tasks/run", enc(id)), &body)
            .await?;
        let mut code = None;
        for _ in 0..1200 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let v: AppView = self.client.get(&format!("/apps/{}", enc(id))).await?;
            if let Some(t) = v.task.filter(|t| t.started_at >= since && !t.running) {
                code = t.exit_code;
                break;
            }
        }
        Ok((code, self.task_output(id, since).await?))
    }

    /// What the tasks of an app printed since `since`.
    async fn task_output(&self, id: &str, since: u64) -> Result<String> {
        let lines: Vec<LogLine> = self
            .client
            .get(&format!(
                "/apps/{}/logs/recent?tail={MAX_LOG_LINES}",
                enc(id)
            ))
            .await?;
        let output: Vec<String> = lines
            .iter()
            .filter(|l| l.task && l.ts >= since)
            .map(log_line)
            .collect();
        Ok(output.join("\n"))
    }
}

fn time(ts: u64) -> String {
    keeprun_core::model::format_utc(ts)
}

fn log_line(l: &LogLine) -> String {
    let tag = match (l.stream, l.level) {
        (Stream::System, _) => "SYS",
        (_, Some(LogLevel::Error)) => "ERR",
        (_, Some(LogLevel::Warn)) => "WRN",
        _ => "   ",
    };
    let task = if l.task { " task" } else { "" };
    format!("{} {tag}{task} {}", time(l.ts), l.text)
}

fn to_text(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// State in lowercase, as in "web is running".
fn state(a: &AppView) -> String {
    if a.spec.disabled {
        "disabled".into()
    } else {
        a.state.to_string().to_lowercase()
    }
}

fn url(a: &AppView) -> Option<String> {
    keeprun_core::ports::main_port(a).map(|p| format!("http://localhost:{p}"))
}

/// One app for list_apps. Environment values are left out: they may be secret.
fn summary(a: &AppView) -> Value {
    let mut v = json!({
        "id": a.spec.id,
        "name": a.spec.name,
        "state": state(a),
        "folder": a.spec.cwd,
        "command": a.spec.command,
    });
    if let Some(p) = a.phase {
        v["phase"] = json!(p.to_string());
    }
    if let Some(u) = url(a) {
        v["url"] = json!(u);
    }
    if let Some(u) = keeprun_core::ports::lan_urls(a).first() {
        v["network_url"] = json!(u);
    }
    if let Some(p) = keeprun_core::ports::problem_text(a) {
        v["port_problem"] = json!(format!("{p}. Call get_errors for a fix prompt."));
    }
    if let Some(i) = &a.issue {
        v["errors"] = json!(i.summary);
    }
    if let Some(h) = a.health.as_ref().filter(|h| !h.ok) {
        v["unhealthy"] = json!(h.detail);
    }
    if !a.outside.is_empty() {
        v["outside_copies"] = json!(a.outside);
    }
    if let Some(m) = &a.migration {
        let mut why = json!({});
        if let Some(e) = &m.error {
            why["error"] = json!(e);
        }
        if !m.new_files.is_empty() {
            why["new_migration_files"] = json!(m.new_files);
        }
        why["fix"] = json!(match &m.task {
            Some(t) => format!("Call migrate_app. It runs the \"{t}\" task and restarts the app."),
            None => format!(
                "The app has no migrate task. Ask the user to add one: keeprun tasks {} --add migrate -- <command>",
                a.spec.id
            ),
        });
        v["migration_needed"] = why;
    }
    if let Some(b) = a.build.as_ref().filter(|b| b.stale) {
        v["build_needed"] = json!({
            "built_commit": keeprun_core::build::short(b.built_commit.as_deref().unwrap_or("")),
            "commit": keeprun_core::build::short(&b.commit),
            "fix": if b.never_built() {
                "The app was never built here. Call update_app, which installs and builds.".into()
            } else if a.spec.update_task.as_ref() == Some(&b.task) {
                format!(
                    "The code changed since the app was last updated. Call update_app, which pulls and runs the project's own \"{}\" task.",
                    b.task
                )
            } else {
                "The code changed since the last build. Call update_app, which pulls, runs the install, build and migrate steps it needs, and restarts the app.".into()
            },
        });
    }
    v
}

fn detail(a: &AppView) -> Value {
    let mut v = summary(a);
    v["pid"] = json!(a.pid);
    v["exit_code"] = json!(a.exit_code);
    v["restarts"] = json!(a.restarts);
    if let Some(t) = a.started_at {
        v["started_at"] = json!(time(t));
    }
    if let Some(s) = &a.stats {
        v["ports"] = json!(s.ports);
        let others = keeprun_core::ports::other_ports_text(a);
        if !others.is_empty() {
            v["other_ports"] = json!(others);
        }
        v["cpu_percent"] = json!((s.cpu_percent as f64 * 10.0).round() / 10.0);
        v["memory_mb"] = json!(s.memory_bytes / 1024 / 1024);
        v["processes"] = json!(s.processes);
        if s.tree.len() > 1 {
            v["process_list"] = json!(s
                .tree
                .iter()
                .map(|p| json!({
                    "pid": p.pid, "name": p.name,
                    "cpu_percent": (p.cpu_percent as f64 * 10.0).round() / 10.0,
                    "memory_mb": p.memory_bytes / 1024 / 1024,
                }))
                .collect::<Vec<_>>());
        }
    }
    if let Some(i) = &a.issue {
        v["errors"] = json!({ "first": i.summary, "count": i.count, "last_at": time(i.last_at), "output": i.excerpt });
    }
    if let Some(check) = &a.spec.health_check {
        v["health_check"] = json!(check);
    }
    if let Some(h) = &a.health {
        v["health"] = json!({ "ok": h.ok, "detail": h.detail, "failures_in_a_row": h.failures, "checked_at": time(h.checked_at) });
    }
    if let Some(a) = &a.spec.run_as {
        v["runs_as"] = json!(a);
    }
    if a.update_owed {
        v["update_owed"] = json!(true);
    }
    if let Some(u) = &a.update {
        let mut last = json!({ "running": u.running, "started_at": time(u.started_at) });
        if let Some(s) = &u.step {
            last["step"] = json!(s);
        }
        if let Some(e) = &u.error {
            last["error"] = json!(e);
        }
        v["last_update"] = last;
    }
    v["env_keys"] = json!(a.spec.env.keys().collect::<Vec<_>>());
    if let Some(f) = &a.spec.env_file {
        v["env_file"] = json!(f);
    }
    if let Some(t) = &a.spec.before_start {
        v["task_before_start"] = json!(t);
    }
    if let Some(t) = &a.spec.update_task {
        v["update_command"] =
            json!({ "task": t, "restarts_app_itself": a.spec.update_self_restart });
    }
    if !a.spec.tasks.is_empty() {
        v["tasks"] = json!(a
            .spec
            .tasks
            .iter()
            .map(|t| {
                let mut v = json!({ "name": t.name, "command": t.command });
                if let Some(about) = &t.about {
                    v["about"] = json!(about);
                }
                v
            })
            .collect::<Vec<_>>());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn app(id: &str, cwd: &str) -> AppView {
        serde_json::from_value(json!({
            "id": id, "name": id, "cwd": cwd, "command": "npm run dev",
            "env": { "API_KEY": "secret-value" }, "secrets": ["API_KEY"],
            "state": "running", "pid": 1, "exit_code": null, "started_at": null,
            "next_restart_at": null, "stats": { "cpu_percent": 1.0, "memory_bytes": 1, "processes": 1, "ports": [3000] }
        }))
        .unwrap()
    }

    #[test]
    fn picks_the_deepest_app_that_holds_the_folder() {
        let apps = [
            app("repo", r"C:\Code\Repo"),
            app("web", r"C:\code\repo\apps\web"),
        ];
        let id = |p: &str| {
            owner(&apps, Path::new(p))
                .unwrap()
                .map(|a| a.spec.id.as_str())
        };
        assert_eq!(id(r"C:\code\repo\apps\web\src"), Some("web"));
        assert_eq!(id(r"c:\CODE\repo"), Some("repo"));
        assert_eq!(id(r"C:\code\repository"), None);
        // Two apps in one folder: none is picked for the user.
        let two = [app("web", r"C:\code"), app("worker", r"C:\code\")];
        let e = owner(&two, Path::new(r"C:\code")).unwrap_err().to_string();
        assert!(e.contains("web, worker"), "{e}");
    }

    #[test]
    fn never_returns_env_values() {
        let text = to_text(&detail(&app("web", r"C:\web")));
        assert!(text.contains("API_KEY"));
        assert!(!text.contains("secret-value"));
        assert!(text.contains("http://localhost:3000"));
    }

    /// Advice names a tool the server has, in the list of apps too.
    #[tokio::test]
    async fn advice_fits_the_tools() {
        let server = |tasks| Server {
            client: Client::new(keeprun_core::Settings::defaults(keeprun_core::Env::Dev)).unwrap(),
            access: Access {
                control: true,
                tasks,
            },
            cwd: PathBuf::new(),
        };
        let mut a = app("web", r"C:\web");
        a.build = Some(
            serde_json::from_value(json!({
                "task": "build", "stale": true, "commit": "b".repeat(40),
                "built_commit": "a".repeat(40), "built_at": null
            }))
            .unwrap(),
        );
        for (tasks, says) in [(true, "update_app"), (false, "keeprun update web")] {
            let s = server(tasks);
            let has = s.tools().iter().any(|t| t["name"] == "update_app");
            assert_eq!(has, tasks);
            for v in [s.allowed(summary(&a), &a), s.detail(&a)] {
                let fix = v["build_needed"]["fix"].as_str().unwrap().to_string();
                assert!(fix.contains(says), "{fix}");
            }
        }
        let refused = server(false).run("update_app", &json!({})).await;
        assert!(refused.unwrap_err().to_string().contains("--allow-tasks"));
    }

    #[test]
    fn encodes_app_ids_for_paths() {
        assert_eq!(enc("hr portal/x"), "hr%20portal%2Fx");
        assert_eq!(enc("web-1.2_a"), "web-1.2_a");
    }
}
