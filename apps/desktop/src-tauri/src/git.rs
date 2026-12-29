//! Git commands for the UI. The work is in `keeprun_core::git` and runs as the signed-in user.

use keeprun_core::git::{GitStatus, Pulled};
use keeprun_core::model::TaskSpec;
use std::path::Path;

/// None when the folder is not in a Git repository. An error when it is one and Git cannot
/// read it: Git is not installed, refuses the folder, or did not answer. The folder without
/// a Git row would look like a folder that never had one.
#[tauri::command(async)]
pub fn git_status<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cwd: String,
) -> Result<Option<GitStatus>, String> {
    use tauri::Manager;
    let path = Path::new(&cwd);
    match keeprun_core::git::status(path) {
        Ok(s) => {
            // A pull from a terminal or by a task shows in the sidebar too.
            app.state::<crate::remotes::Remotes>().seen(&cwd, &s);
            Ok(Some(s))
        }
        Err(_) if keeprun_core::build::repo(path).is_none() => Ok(None),
        Err(e) if e == "no-git" => Err("Git is not installed or not on PATH.".into()),
        Err(e) => Err(e),
    }
}

/// Fast-forward only. The user clicked, so Git may ask for credentials.
#[tauri::command(async)]
pub fn git_pull<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cwd: String,
) -> Result<Pulled, String> {
    use tauri::Manager;
    let pulled = keeprun_core::git::pull(Path::new(&cwd), true)?;
    app.state::<crate::remotes::Remotes>()
        .pulled(&cwd, &pulled.status);
    Ok(pulled)
}

/// The saved task that applies database migrations, as `keeprun migrate` picks it. Pull runs
/// it when migrations changed.
#[tauri::command]
pub fn migrate_task(tasks: Vec<TaskSpec>) -> Option<String> {
    keeprun_core::migrate::task(&tasks).map(|t| t.name.clone())
}
