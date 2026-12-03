//! Opens a terminal in an app's folder, as the signed-in user. On Windows: Windows Terminal
//! when it is installed, else Command Prompt. On macOS: Terminal. On Linux: the default
//! terminal of the desktop, else the first common one found.

use std::path::Path;
use std::process::Command;

/// Errors the UI translates: `not-found` when the folder is gone. Anything else is shown as is.
#[tauri::command(async)]
pub fn open_terminal(cwd: String) -> Result<(), String> {
    let dir = Path::new(&cwd);
    if !dir.is_dir() {
        return Err("not-found".into());
    }
    open(dir)
}

#[cfg(windows)]
fn open(dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    // `wt.exe` is an app execution alias: a file check can miss it, so try to start it.
    // Windows Terminal reads `;` as a command separator, and a trailing backslash would
    // escape the closing quote.
    let folder = dir.to_string_lossy();
    let trimmed = folder.trim_end_matches('\\');
    let folder = if trimmed.ends_with(':') {
        format!("{trimmed}\\.")
    } else {
        trimmed.replace(';', "\\;")
    };
    match Command::new("wt").arg("-d").arg(&folder).spawn() {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Cannot start Windows Terminal: {e}")),
    }
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    Command::new("cmd")
        .arg("/K")
        .current_dir(dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot start Command Prompt: {e}"))
}

#[cfg(target_os = "macos")]
fn open(dir: &Path) -> Result<(), String> {
    Command::new("open")
        .args(["-a", "Terminal"])
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot start Terminal: {e}"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open(dir: &Path) -> Result<(), String> {
    // Each starts in its working directory; the named ones also take it as an option.
    let candidates: &[(&str, &[&str])] = &[
        ("x-terminal-emulator", &[]),
        ("gnome-terminal", &["--working-directory"]),
        ("konsole", &["--workdir"]),
        ("xfce4-terminal", &["--working-directory"]),
        ("xterm", &[]),
    ];
    for (program, option) in candidates {
        let mut cmd = Command::new(program);
        cmd.current_dir(dir);
        if let Some(flag) = option.first() {
            cmd.arg(flag).arg(dir);
        }
        match cmd.spawn() {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Cannot start {program}: {e}")),
        }
    }
    Err("No terminal found. Install one, or open the folder from your file manager.".into())
}
