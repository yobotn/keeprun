//! Keeprun desktop shell. The UI is a pure client of the agent API. Rust resolves which agent
//! to talk to (from the active environment), carries the webview's requests and log streams
//! over the agent's named pipe, so the webview never holds the agent token, and runs the
//! detector in the user's context so per-user tool installs are found.

use keeprun_core::detect::Detection;
use keeprun_core::{Env, Settings};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{Emitter, Manager};

mod agent;
mod agents;
mod app_update;
mod editor;
mod git;
mod remotes;
mod terminal;
mod tray;
mod update;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    env: Env,
    /// The port scripts use, with the token. Keeprun itself talks over the pipe.
    base_url: String,
    pipe: String,
    data_dir: String,
    version: String,
}

/// Re-read on every call so the UI picks up a changed environment or port.
#[tauri::command(async)]
fn agent_connection() -> Result<Connection, String> {
    let s = Settings::load().map_err(|e| format!("{e:#}"))?;
    Ok(Connection {
        env: s.env,
        base_url: s.base_url(),
        pipe: s.pipe_name(),
        data_dir: s.data_dir.display().to_string(),
        version: env!("CARGO_PKG_VERSION").into(),
    })
}

#[derive(Serialize)]
struct AgentReply {
    status: u16,
    body: String,
}

/// One API call from the webview, over the pipe. `Err` means the agent was not reached:
/// `not-running`, `denied`, `not-agent` or a message. An error answer from the agent comes
/// back as a reply with its status.
#[tauri::command]
async fn agent_request(
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<AgentReply, String> {
    if !path.starts_with('/') {
        return Err("Bad agent path.".into());
    }
    let method = keeprun_core::client::Method::from_bytes(method.as_bytes())
        .map_err(|_| "Bad method.".to_string())?;
    let s = Settings::load().map_err(|e| format!("{e:#}"))?;
    let body = body
        .map(|b| serde_json::to_vec(&b))
        .transpose()
        .map_err(|e| e.to_string())?;
    use keeprun_core::client::AgentError;
    let r = keeprun_core::client::request(&s, method, &path, body)
        .await
        .map_err(|e| match e {
            AgentError::NotRunning => "not-running".to_string(),
            AgentError::Denied => "denied".to_string(),
            AgentError::NotAgent => "not-agent".to_string(),
            e => e.to_string(),
        })?;
    Ok(AgentReply {
        status: r.status.as_u16(),
        body: String::from_utf8_lossy(&r.body).into_owned(),
    })
}

/// What a log stream tells the webview.
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum LogEvent {
    Open,
    Line { data: String },
    Close,
}

/// Open log streams, by the id `agent_logs` returned.
#[derive(Default)]
struct LogStreams {
    next: std::sync::atomic::AtomicU32,
    tasks: Mutex<std::collections::HashMap<u32, tauri::async_runtime::JoinHandle<()>>>,
}

/// Stream an app's log lines to `channel` over the pipe until `agent_logs_close`. Ends with
/// `close` when the stream cannot open or the agent goes away, as a WebSocket would.
#[tauri::command]
fn agent_logs(
    app: String,
    channel: tauri::ipc::Channel<LogEvent>,
    streams: tauri::State<LogStreams>,
    handle: tauri::AppHandle,
) -> u32 {
    let id = streams
        .next
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Held until the task is recorded, so a stream that ends at once is removed after it.
    let mut tasks = streams.tasks.lock().unwrap();
    let task = tauri::async_runtime::spawn(async move {
        use futures_util::StreamExt;
        use keeprun_core::client::Message;
        let path = format!("/apps/{}/logs", enc(&app));
        if let Ok(s) = Settings::load() {
            if let Ok(mut ws) = keeprun_core::client::websocket(&s, &path).await {
                if channel.send(LogEvent::Open).is_ok() {
                    while let Some(Ok(m)) = ws.next().await {
                        if let Message::Text(t) = m {
                            if channel
                                .send(LogEvent::Line {
                                    data: t.to_string(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            }
        }
        let _ = channel.send(LogEvent::Close);
        handle
            .state::<LogStreams>()
            .tasks
            .lock()
            .unwrap()
            .remove(&id);
    });
    tasks.insert(id, task);
    id
}

#[tauri::command]
fn agent_logs_close(id: u32, streams: tauri::State<LogStreams>) {
    if let Some(t) = streams.tasks.lock().unwrap().remove(&id) {
        t.abort();
    }
}

/// Percent-encode an app id for a URL path.
fn enc(id: &str) -> String {
    id.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[tauri::command(async)]
fn detect(path: PathBuf, mode: Option<String>) -> Result<Detection, String> {
    // keeprun.json may name commands per mode: those of the mode set with `keeprun mode`.
    let user = keeprun_core::user::UserSettings::load();
    keeprun_core::detect::detect_in_mode(&path, mode.as_deref().or(user.mode()))
}

/// Whether the Add dialog's folder field holds a Git URL.
#[tauri::command]
fn is_git_url(text: String) -> bool {
    keeprun_core::git::is_url(&text)
}

/// The folder new clones go in, from the user settings shared with the CLI.
#[tauri::command]
fn clone_dir() -> String {
    keeprun_core::user::UserSettings::load()
        .clone_dir()
        .display()
        .to_string()
}

/// Save the clone folder. Empty goes back to the default.
#[tauri::command]
fn set_clone_dir(dir: String) -> Result<String, String> {
    let mut user = keeprun_core::user::UserSettings::load();
    let dir = dir.trim();
    user.clone_dir = if dir.is_empty() {
        None
    } else {
        let p = PathBuf::from(dir);
        if !p.is_absolute() {
            return Err(format!(
                "{dir} is not a full path. Use one such as {}.",
                keeprun_core::user::default_clone_dir().display()
            ));
        }
        Some(p)
    };
    user.save()?;
    Ok(user.clone_dir().display().to_string())
}

/// Where a clone of `url` goes by default: `<clone folder>\<repo name>`.
#[tauri::command]
fn clone_dest(url: String) -> Option<String> {
    keeprun_core::user::clone_dest(&url).map(|p| p.display().to_string())
}

/// Clone for the Add dialog. The user clicked, so Git may ask for credentials.
#[tauri::command(async)]
fn clone_repo(url: String, dest: PathBuf, branch: Option<String>) -> Result<String, String> {
    keeprun_core::git::clone(&url, &dest, branch.as_deref(), true)?;
    Ok(dest.display().to_string())
}

#[tauri::command(async)]
fn read_env_file(path: PathBuf) -> Result<BTreeMap<String, String>, String> {
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    keeprun_core::model::parse_dotenv(&text)
}

/// Change the agent port by running `keeprun-agent set-port`. The installed agent needs
/// Administrator rights to save the config and restart the service, so in prod Windows shows
/// a UAC prompt. The elevated process writes its outcome to a report file.
#[tauri::command]
async fn set_agent_port(port: u16) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || set_port_blocking(port))
        .await
        .map_err(|e| e.to_string())?
}

fn set_port_blocking(port: u16) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let s = Settings::load().map_err(|e| format!("{e:#}"))?;
    let agent = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("keeprun-agent.exe")))
        .filter(|p| p.is_file())
        .ok_or("keeprun-agent.exe was not found next to the desktop app.")?;

    if s.env == Env::Dev {
        let out = std::process::Command::new(&agent)
            .args(["set-port", &port.to_string(), "--env", "dev"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return if out.status.success() {
            Ok(text)
        } else {
            Err(err.trim_start_matches("Error: ").to_string())
        };
    }

    let report = std::env::temp_dir().join(format!("keeprun-set-port-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&report);
    let q = |p: &std::path::Path| p.display().to_string().replace('\'', "''");
    let script = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList 'set-port','{port}','--env','prod','--report','\"{}\"' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode",
        q(&agent),
        q(&report)
    );
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    let result = std::fs::read_to_string(&report).ok();
    let _ = std::fs::remove_file(&report);
    match result.as_deref().map(str::trim) {
        Some("ok") => Ok(format!(
            "The agent now listens on http://{}:{port}.",
            s.host
        )),
        Some(msg) => Err(msg.to_string()),
        None if !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("canceled") =>
        {
            Err("Administrator approval was cancelled. The port was not changed.".into())
        }
        None => Err(format!(
            "The port was not changed. Run in an Administrator terminal: keeprun-agent set-port {port}"
        )),
    }
}

#[tauri::command]
fn looks_secret(key: String) -> bool {
    keeprun_core::model::looks_secret(&key)
}

/// Folder passed on the command line by the Explorer "Open with Keeprun" menu.
#[derive(Default)]
struct LaunchFolder(Mutex<Option<String>>);

/// The first argument, when it is an existing folder.
fn folder_arg(args: &[String]) -> Option<String> {
    let arg = args.get(1)?.trim().trim_matches('"');
    std::path::Path::new(arg).is_dir().then(|| arg.to_string())
}

/// The folder this process was started with, once. The UI asks when it is ready.
#[tauri::command]
fn take_launch_folder(state: tauri::State<LaunchFolder>) -> Option<String> {
    state.0.lock().unwrap().take()
}

pub fn run() {
    tauri::Builder::default()
        // A second launch (Start menu, shortcut, Explorer menu) brings back the running window,
        // which may be hidden in the notification area, and hands it the folder if there is one.
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            tray::show_window(app);
            if let Some(folder) = folder_arg(&args) {
                let _ = app.emit("open-folder", folder);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(update::Pending::default())
        .manage(LogStreams::default())
        .manage(tray::Tray::default())
        .manage(remotes::Remotes::default())
        .manage(app_update::Updates::default())
        .manage(LaunchFolder(Mutex::new(folder_arg(
            &std::env::args().collect::<Vec<_>>(),
        ))))
        .setup(|app| {
            tray::setup(app.handle())?;
            remotes::setup(app.handle());
            // Installed skills and app notes follow what this Keeprun tells agents.
            tauri::async_runtime::spawn(async {
                if let Ok(s) = Settings::load() {
                    keeprun_core::agent_rules::refresh(&s).await;
                }
            });
            if let (Ok(env), Some(w)) = (Env::detect(), app.get_webview_window("main")) {
                if env == Env::Dev {
                    let _ = w.set_title("Keeprun (dev)");
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // With the notification area icon on, closing the window hides it instead.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != "main" {
                    return;
                }
                if window.state::<tray::Tray>().enabled() {
                    api.prevent_close();
                    let _ = window.hide();
                } else if window.state::<app_update::Updates>().any_pulling() {
                    // Closing quits, and a pull runs here: quit once the agent has the update,
                    // or at a second Quit, from the notification area menu.
                    api.prevent_close();
                    let _ = window.hide();
                    app_update::quit(window.app_handle());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            agent_connection,
            agent_request,
            agent_logs,
            agent_logs_close,
            detect,
            is_git_url,
            clone_dir,
            set_clone_dir,
            clone_dest,
            clone_repo,
            read_env_file,
            looks_secret,
            take_launch_folder,
            set_agent_port,
            editor::open_in_editor,
            agents::agent_note_file,
            agents::add_agent_note,
            git::git_status,
            remotes::git_fetch,
            remotes::git_checked,
            remotes::git_behind,
            remotes::set_git_watch,
            git::git_pull,
            app_update::update_app,
            app_update::app_update,
            app_update::discard_and_update,
            terminal::open_terminal,
            tray::set_tray_enabled,
            tray::agent_waiting,
            tray::set_tray_text,
            update::update_policy,
            update::check_update,
            update::install_update
        ])
        .run(tauri::generate_context!())
        .expect("error while running Keeprun");
}
