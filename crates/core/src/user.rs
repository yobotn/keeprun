//! Settings of the signed-in user that the desktop app, the CLI and the MCP server share:
//! `%APPDATA%\Keeprun\user.json`. Unlike the agent's `config.toml`, writing it needs no
//! Administrator rights.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserSettings {
    /// Parent folder for apps added from a Git URL. Each clone goes to `<clone_dir>\<repo>`.
    /// None: the default, `%USERPROFILE%\apps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_dir: Option<PathBuf>,
    /// The mode whose commands new apps get when a project's keeprun.json names commands per
    /// mode, e.g. "demo" on a developer's machine and "production" on a server. None: such
    /// a project needs a mode each time it is added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Where the file lives. `KEEPRUN_USER_SETTINGS` names another file, for tests.
pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("KEEPRUN_USER_SETTINGS") {
        return Some(PathBuf::from(p));
    }
    std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Keeprun").join("user.json"))
}

impl UserSettings {
    /// The saved settings, or the defaults when there are none or the file is unreadable.
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = path().ok_or("APPDATA is not set, so user settings cannot be saved.")?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&p, text).map_err(|e| format!("Cannot write {}: {e}", p.display()))
    }

    /// The saved mode, if one is set.
    pub fn mode(&self) -> Option<&str> {
        self.mode
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
    }

    /// The folder new clones go in: the saved one, or `%USERPROFILE%\apps`.
    pub fn clone_dir(&self) -> PathBuf {
        self.clone_dir
            .clone()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(default_clone_dir)
    }
}

/// `apps` in the user's profile, which only that user (and administrators) can change.
/// Never a drive root: a folder there lets every local user change what Keeprun runs.
pub fn default_clone_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("apps")
}

/// The folder a clone of `url` goes to when the user does not choose one.
pub fn clone_dest(url: &str) -> Option<PathBuf> {
    let name = crate::git::repo_name(url)?;
    Some(UserSettings::load().clone_dir().join(name))
}
