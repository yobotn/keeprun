//! Detect what kind of app a folder holds and suggest commands to run it.
//!
//! Runs in the user's context (desktop UI, CLI), not in the agent: the agent runs as
//! LocalSystem and cannot see per-user tool installs on its PATH. Commands use absolute
//! executable paths so they work under any account.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Node,
    Dotnet,
    Python,
    Custom,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Suggestion {
    /// Short label for a picker, e.g. "npm run start".
    pub label: String,
    /// Full command line with absolute paths where they were found.
    pub command: String,
    /// Extra detail, e.g. the script body.
    pub detail: Option<String>,
    /// Short name for a task, e.g. "db:migrate". Used as the saved task name.
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Detection {
    pub kind: Kind,
    /// Suggested app name.
    pub name: String,
    /// Commands that run the app, best first. May be empty for Custom.
    pub suggestions: Vec<Suggestion>,
    /// One-off commands such as installs, builds and migrations. Saved as app tasks,
    /// never offered as the run command.
    #[serde(default)]
    pub tasks: Vec<Suggestion>,
    /// Port the app probably listens on, when it can be read from config.
    pub port: Option<u16>,
    /// `.env` and `.env.*` files in the folder, offered for import. The user picks one.
    #[serde(default)]
    pub env_files: Vec<EnvFile>,
    /// Problems the user should know about, e.g. a tool that is not installed.
    pub warnings: Vec<String>,
    /// The project file whose settings were used: "keeprun.json" or "package.json". None
    /// when the project has none and everything was detected.
    #[serde(default)]
    pub source: Option<String>,
    /// Modes the project file names commands for, e.g. "demo" and "production", in the
    /// order of the file. Empty when every command is a plain string.
    #[serde(default)]
    pub modes: Vec<String>,
    /// The mode whose commands were used. None when the project file names no modes, or
    /// names several and none was chosen: then nothing may pick a run command for the user.
    #[serde(default)]
    pub mode: Option<String>,
    /// The task in `tasks` that is the project's own update command, from `update` in the
    /// project file. None: an update runs the install, build and migrate tasks.
    #[serde(default)]
    pub update_task: Option<String>,
    /// The update command puts the new code live itself, so Keeprun does not restart the app.
    #[serde(default)]
    pub update_self_restart: bool,
    /// How many of the first `suggestions` come from the project file. The rest were detected.
    #[serde(default)]
    pub own_commands: usize,
    /// Set when the dependencies are not installed yet (no `node_modules`): the task in
    /// `tasks` that installs them. The app cannot start before it ran.
    #[serde(default)]
    pub install_task: Option<String>,
    /// Detected one-off commands that the project file's tasks replaced, e.g. the scripts
    /// of package.json next to a keeprun.json. Shown as a list of their own. Never saved
    /// with the app and never run by an update.
    #[serde(default)]
    pub found_tasks: Vec<Suggestion>,
}

impl Detection {
    /// What to tell the user when the dependencies are not installed yet.
    pub fn install_note(&self) -> Option<String> {
        let name = self.install_task.as_ref()?;
        let task = self.tasks.iter().find(|t| &t.name == name)?;
        Some(format!(
            "Dependencies are not installed. Run the task \"{name}\" ({}) before starting.",
            task.label
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnvFile {
    /// File name, e.g. ".env.local".
    pub name: String,
    pub vars: BTreeMap<String, String>,
    /// A placeholder file such as `.env.example`. Never selected by default.
    pub template: bool,
}

impl Detection {
    /// The env file selected when the user has not chosen: the first real (non-template) one.
    pub fn default_env_file(&self) -> Option<&EnvFile> {
        self.env_files.iter().find(|f| !f.template)
    }
}

/// Find an executable on PATH, trying PATHEXT extensions. Returns the absolute path.
pub fn which(name: &str) -> Option<PathBuf> {
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let p = dir.join(format!("{name}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Quote a path for cmd.exe when it contains spaces.
pub fn quote(p: &Path) -> String {
    let s = p.display().to_string();
    if s.contains(' ') {
        format!("\"{s}\"")
    } else {
        s
    }
}

/// Read a text file, dropping a UTF-8 byte order mark. Windows tools (PowerShell 5.1, older
/// Notepad, Visual Studio) often write one, and the JSON parser rejects it. Node accepts it.
fn read_text(path: impl AsRef<Path>) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

/// The project's package.json, when it has one that parses.
pub fn package_json(dir: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&read_text(dir.join("package.json")).ok()?).ok()
}

fn tool(name: &str, warnings: &mut Vec<String>) -> String {
    match which(name) {
        Some(p) => quote(&p),
        None => {
            warnings.push(format!(
                "{name} was not found on PATH. Install it or edit the command to use a full path."
            ));
            name.to_string()
        }
    }
}

fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "app".into())
}

/// Suffixes of env files that hold placeholders rather than real values.
const ENV_TEMPLATES: [&str; 5] = ["example", "sample", "template", "dist", "defaults"];

/// Whether an env file is a placeholder by its name, such as `.env.example`.
pub fn env_template(name: &str) -> bool {
    name.to_ascii_lowercase()
        .rsplit('.')
        .next()
        .is_some_and(|s| ENV_TEMPLATES.contains(&s))
}

/// Every `.env` or `.env.*` file in the folder that parses. `.env` comes first, templates
/// such as `.env.example` last, the rest by name.
fn read_env_files(dir: &Path) -> Vec<EnvFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut files: Vec<EnvFile> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if lower != ".env" && !lower.starts_with(".env.") {
                return None;
            }
            let vars = crate::model::parse_dotenv(&read_text(e.path()).ok()?).ok()?;
            let template = env_template(&lower);
            Some(EnvFile {
                name,
                vars,
                template,
            })
        })
        .collect();
    files.sort_by_key(|f| {
        (
            f.template,
            !f.name.eq_ignore_ascii_case(".env"),
            f.name.to_ascii_lowercase(),
        )
    });
    files
}

/// Find `--port N`, `-p N`, `PORT=N` or `:N` style port hints in a string.
pub fn port_in(text: &str) -> Option<u16> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == '=')
        .collect();
    for w in words.windows(2) {
        if matches!(w[0], "--port" | "-p" | "PORT" | "--urls") {
            if let Some(p) = w[1]
                .rsplit(':')
                .next()
                .and_then(|s| s.trim_matches('"').parse().ok())
            {
                return Some(p);
            }
        }
    }
    None
}

/// What the folder holds, with the project file's commands for no mode in particular. A
/// project file that names several modes then sets no run command: see [`detect_in_mode`].
pub fn detect(dir: &Path) -> Result<Detection, String> {
    detect_in_mode(dir, None)
}

/// What the folder holds, with the project file's commands for `mode` (e.g. "demo"), when
/// it names commands per mode.
pub fn detect_in_mode(dir: &Path, mode: Option<&str>) -> Result<Detection, String> {
    if !dir.is_dir() {
        return Err(format!(
            "Folder {} does not exist. Pick an existing folder.",
            dir.display()
        ));
    }
    let env_files = read_env_files(dir);
    let env_port = env_files
        .iter()
        .find(|f| !f.template)
        .and_then(|f| f.vars.get("PORT"))
        .and_then(|p| p.parse().ok());
    let mut d = if dir.join("package.json").is_file() {
        detect_node(dir)
    } else if let Some(proj) = find_ext(dir, "csproj").or_else(|| find_ext(dir, "fsproj")) {
        detect_dotnet(dir, &proj)
    } else if is_python(dir) {
        detect_python(dir)
    } else {
        detect_custom(dir)
    };
    // Python commands read %PORT%, so a PORT in .env decides. Elsewhere the scripts are
    // more specific than .env.
    d.port = match d.kind {
        Kind::Python => env_port.or(d.port),
        _ => d.port.or(env_port),
    };
    d.env_files = env_files;
    apply_project_file(dir, &mut d, mode.map(str::trim).filter(|m| !m.is_empty()));
    // The project file's tasks replace the detected ones. Without the install task, the
    // user installs with the project's own means.
    if let Some(t) = &d.install_task {
        if !d.tasks.iter().any(|x| &x.name == t) {
            d.install_task = None;
            d.warnings.push(
                "Dependencies are not installed. Install them in the folder before starting."
                    .into(),
            );
        }
    }
    Ok(d)
}

/// The settings file name in a project root. Not hidden, so it shows in Explorer.
pub const PROJECT_FILE: &str = "keeprun.json";

/// How a project tells Keeprun to run it: `keeprun.json` in its root, or a `"keeprun"` key
/// in its `package.json`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    /// The command that starts the app, one for every mode or one per mode.
    pub run: Option<Commands>,
    /// Task name to command. Shown as buttons and run on demand only.
    #[serde(default)]
    pub tasks: Option<BTreeMap<String, Commands>>,
    /// How the project updates itself, in place of Keeprun's install, build and migrate.
    pub update: Option<UpdateCommand>,
    pub port: Option<u16>,
}

/// `update` in the project file: a command, or an object that also says who restarts the app,
/// such as `{ "command": "start.cmd update", "restart": "self" }`.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateCommand {
    pub command: Commands,
    pub restart: UpdateRestart,
}

/// Who restarts the app after its update command succeeded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateRestart {
    #[default]
    Keeprun,
    /// The command itself, e.g. by swapping builds under the running app.
    #[serde(rename = "self")]
    Itself,
}

impl<'de> Deserialize<'de> for UpdateCommand {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            command: Commands,
            #[serde(default)]
            restart: UpdateRestart,
        }
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = UpdateCommand;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(r#"a command, or an object such as {"command": "start.cmd update", "restart": "self"}"#)
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<UpdateCommand, E> {
                Ok(UpdateCommand {
                    command: Commands::One(v.to_string()),
                    restart: UpdateRestart::default(),
                })
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<UpdateCommand, A::Error> {
                let f = Fields::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(UpdateCommand {
                    command: f.command,
                    restart: f.restart,
                })
            }
        }
        d.deserialize_any(V)
    }
}

/// A command in the project file: one string for every mode, or one per mode, such as
/// `{ "demo": "npm run dev", "production": "start.cmd" }`.
#[derive(Debug, Clone, PartialEq)]
pub enum Commands {
    One(String),
    /// Mode name to command, in the order of the file.
    PerMode(Vec<(String, String)>),
}

impl Commands {
    /// The command for `mode`, matched without regard to case. A plain string is every
    /// mode's.
    fn for_mode(&self, mode: Option<&str>) -> Option<(&str, Option<&str>)> {
        match self {
            Commands::One(c) => Some((c, None)),
            Commands::PerMode(v) => {
                let mode = mode?;
                v.iter()
                    .find(|(m, _)| m.trim().eq_ignore_ascii_case(mode.trim()))
                    .map(|(m, c)| (c.as_str(), Some(m.as_str())))
            }
        }
    }

    /// The commands of every mode.
    pub fn all(&self) -> impl Iterator<Item = &str> {
        let (one, many): (Option<&String>, &[(String, String)]) = match self {
            Commands::One(c) => (Some(c), &[]),
            Commands::PerMode(v) => (None, v),
        };
        one.into_iter()
            .chain(many.iter().map(|(_, c)| c))
            .map(String::as_str)
    }

    fn modes(&self) -> impl Iterator<Item = &str> {
        let v: &[(String, String)] = match self {
            Commands::One(_) => &[],
            Commands::PerMode(v) => v,
        };
        v.iter().map(|(m, _)| m.trim())
    }
}

impl<'de> Deserialize<'de> for Commands {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Commands;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(r#"a command, or an object of mode to command such as {"demo": "npm run dev", "production": "start.cmd"}"#)
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Commands, E> {
                Ok(Commands::One(v.to_string()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Commands, A::Error> {
                let mut v: Vec<(String, String)> = vec![];
                while let Some((mode, command)) = map.next_entry::<String, String>()? {
                    if mode.trim().is_empty() {
                        return Err(serde::de::Error::custom("a mode name is empty"));
                    }
                    if v.iter()
                        .any(|(m, _)| m.trim().eq_ignore_ascii_case(mode.trim()))
                    {
                        return Err(serde::de::Error::custom(format!(
                            "mode \"{}\" is given twice",
                            mode.trim()
                        )));
                    }
                    v.push((mode, command));
                }
                if v.is_empty() {
                    return Err(serde::de::Error::custom("no command in the object"));
                }
                Ok(Commands::PerMode(v))
            }
        }
        d.deserialize_any(V)
    }
}

/// Read the project's settings: `keeprun.json` first, then the `"keeprun"` key of
/// `package.json`. Returns the settings, the file they came from, and notes for the user:
/// a file that does not parse, or both files present.
pub fn read_project_file(dir: &Path) -> (Option<(ProjectFile, &'static str)>, Vec<String>) {
    let mut notes = vec![];
    let from_package = read_text(dir.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("keeprun").cloned())
        .and_then(
            |v| match serde_json::from_value::<ProjectFile>(v) {
                Ok(p) => Some(p),
                Err(e) => {
                    notes.push(format!(
                        "The \"keeprun\" key in package.json was ignored: {e}. Use run, tasks, update and port."
                    ));
                    None
                }
            },
        );
    let path = dir.join(PROJECT_FILE);
    if path.is_file() {
        let parsed = read_text(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<ProjectFile>(&t).map_err(|e| e.to_string()));
        match parsed {
            Ok(p) => {
                if from_package.is_some() {
                    notes.push(
                        "keeprun.json and a \"keeprun\" key in package.json both exist. keeprun.json is used."
                            .into(),
                    );
                }
                return (Some((p, PROJECT_FILE)), notes);
            }
            Err(e) => notes.push(format!(
                "keeprun.json was ignored because it is not valid: {e}. Fix it and pick the folder again."
            )),
        }
    }
    (from_package.map(|p| (p, "package.json")), notes)
}

/// Make a project file command run under any account: a first word that is a file in the
/// project folder stays as written, any other is looked up on PATH as the detector does.
fn resolve_command(dir: &Path, command: &str, warnings: &mut Vec<String>) -> String {
    let command = command.trim();
    let (first, rest) = match command.strip_prefix('"') {
        Some(r) => match r.split_once('"') {
            Some((f, rest)) => (f, rest),
            None => return command.to_string(),
        },
        None => command.split_at(command.find(char::is_whitespace).unwrap_or(command.len())),
    };
    let p = Path::new(first);
    // Absolute paths, paths into the project, cmd.exe builtins with options: as written.
    if p.is_absolute() || first.contains(['\\', '/']) || dir.join(first).is_file() {
        return command.to_string();
    }
    let has_ext = p.extension().is_some();
    if !has_ext
        && std::fs::read_dir(dir).is_ok_and(|rd| {
            rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().to_ascii_lowercase();
                [".cmd", ".bat", ".exe", ".com"]
                    .iter()
                    .any(|x| n == format!("{}{x}", first.to_ascii_lowercase()))
            })
        })
    {
        return command.to_string();
    }
    match which(first) {
        Some(exe) => format!("{}{rest}", quote(&exe)),
        None => {
            warnings.push(format!(
                "{first} was not found on PATH or in the project folder. Install it or use a full path in {PROJECT_FILE}."
            ));
            command.to_string()
        }
    }
}

/// Put the project file's settings over what was detected: its run command first (the
/// detected ones stay as alternatives), its tasks in place of the detected ones, its port.
/// Commands given per mode are taken for `mode`. A file that names one mode needs none.
fn apply_project_file(dir: &Path, d: &mut Detection, mode: Option<&str>) {
    let (file, notes) = read_project_file(dir);
    d.warnings.extend(notes);
    let Some((p, source)) = file else {
        return;
    };
    d.source = Some(source.to_string());
    let mut modes: Vec<String> = vec![];
    for m in p
        .run
        .iter()
        .chain(p.tasks.iter().flat_map(|t| t.values()))
        .chain(p.update.iter().map(|u| &u.command))
        .flat_map(Commands::modes)
    {
        if !modes.iter().any(|k| k.eq_ignore_ascii_case(m)) {
            modes.push(m.to_string());
        }
    }
    let chosen = match mode {
        Some(m) => modes.iter().find(|k| k.eq_ignore_ascii_case(m)).cloned(),
        None if modes.len() == 1 => Some(modes[0].clone()),
        None => None,
    };
    if !modes.is_empty() {
        match (mode, &chosen) {
            (Some(m), None) => d.warnings.push(format!(
                "{source} names no mode \"{m}\". Its modes: {}.",
                modes.join(", ")
            )),
            (None, None) => d.warnings.push(format!(
                "{source} names commands for {}. Choose one: keeprun add --mode {}, or keeprun mode <name> to set a default.",
                modes.join(", "),
                modes[0]
            )),
            _ => {}
        }
    }
    if let Some(run) = &p.run {
        let mut picked = vec![];
        match (run, &chosen) {
            (Commands::One(c), _) => picked.push((c.as_str(), None)),
            (Commands::PerMode(_), Some(m)) => picked.extend(run.for_mode(Some(m))),
            (Commands::PerMode(_), None) => {}
        }
        // The other modes' commands are offered too, after the one in use.
        if let Commands::PerMode(v) = run {
            for (m, c) in v {
                if !chosen
                    .as_deref()
                    .is_some_and(|k| k.eq_ignore_ascii_case(m.trim()))
                {
                    picked.push((c.as_str(), Some(m.trim())));
                }
            }
        }
        // Inserted last first, so the one in use ends up at the top.
        let mut own = 0;
        for (run, m) in picked.into_iter().rev() {
            let run = run.trim();
            if run.is_empty() {
                continue;
            }
            let command = resolve_command(dir, run, &mut d.warnings);
            // Two modes with the same command make one row.
            if !d.suggestions.iter().take(own).any(|s| s.command == command) {
                own += 1;
            }
            d.suggestions.retain(|s| s.command != command);
            d.suggestions.insert(
                0,
                Suggestion {
                    label: run.to_string(),
                    command,
                    detail: Some(match m {
                        Some(m) => format!("From {source}, mode {m}"),
                        None => format!("From {source}"),
                    }),
                    name: String::new(),
                },
            );
        }
        d.own_commands = own;
    }
    if let Some(tasks) = p.tasks {
        let mut skipped = vec![];
        d.found_tasks = std::mem::take(&mut d.tasks);
        d.tasks = tasks
            .into_iter()
            .filter_map(|(name, cmds)| match cmds.for_mode(chosen.as_deref()) {
                Some((cmd, _)) => Some((name, cmd.to_string())),
                None => {
                    skipped.push(name);
                    None
                }
            })
            .filter(|(name, cmd)| !name.trim().is_empty() && !cmd.trim().is_empty())
            .map(|(name, cmd)| Suggestion {
                label: cmd.trim().to_string(),
                command: resolve_command(dir, &cmd, &mut d.warnings),
                detail: Some(format!("From {source}")),
                name: name.trim().to_string(),
            })
            .collect();
        if !skipped.is_empty() && chosen.is_some() {
            d.warnings.push(format!(
                "Left out tasks with no command for mode {}: {}.",
                chosen.as_deref().unwrap_or_default(),
                skipped.join(", ")
            ));
        }
    }
    if let Some(u) = &p.update {
        match u.command.for_mode(chosen.as_deref()) {
            Some((cmd, _)) if !cmd.trim().is_empty() => {
                let command = resolve_command(dir, cmd, &mut d.warnings);
                let name = match d.tasks.iter().find(|t| t.command == command) {
                    // Saved as a task already, under the project's own name for it.
                    Some(t) => t.name.clone(),
                    None => {
                        let name = "update".to_string();
                        if d.tasks.iter().any(|t| t.name == name) {
                            d.warnings.push(format!(
                                "{source} names two update commands. The task is left out, and \"update\" is used: {}.",
                                cmd.trim()
                            ));
                            d.tasks.retain(|t| t.name != name);
                        }
                        d.tasks.push(Suggestion {
                            label: cmd.trim().to_string(),
                            command,
                            detail: Some(format!("From {source}")),
                            name: name.clone(),
                        });
                        name
                    }
                };
                d.update_task = Some(name);
                d.update_self_restart = u.restart == UpdateRestart::Itself;
            }
            Some(_) => {}
            None => {
                if let Some(m) = &chosen {
                    d.warnings.push(format!(
                        "{source} has no update command for mode {m}. Updates run the install, build and migrate tasks."
                    ));
                }
            }
        }
    }
    if p.port.is_some() {
        d.port = p.port;
    }
    let own: Vec<&str> = d.tasks.iter().map(|t| t.command.as_str()).collect();
    d.found_tasks.retain(|f| !own.contains(&f.command.as_str()));
    d.modes = modes;
    d.mode = chosen;
    d.warnings.dedup();
}

fn find_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
        .collect();
    found.sort();
    found.into_iter().next()
}

fn detect_node(dir: &Path) -> Detection {
    let mut warnings = vec![];
    let pkg: serde_json::Value = read_text(dir.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let name = pkg["name"]
        .as_str()
        .map(|n| n.rsplit('/').next().unwrap_or(n).to_string())
        .unwrap_or_else(|| folder_name(dir));

    let pm = if dir.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else if dir.join("yarn.lock").is_file() {
        "yarn"
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        "bun"
    } else {
        "npm"
    };
    let pm_path = tool(pm, &mut warnings);
    let has_deps = ["dependencies", "devDependencies"]
        .iter()
        .any(|k| pkg[k].as_object().is_some_and(|m| !m.is_empty()));
    let install_task =
        (has_deps && !dir.join("node_modules").is_dir()).then(|| "install".to_string());

    // Production style scripts first: an internal app host should prefer "start".
    let order = ["start", "serve", "preview", "prod", "dev"];
    let mut scripts: Vec<(String, String)> = pkg["scripts"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default();
    // npm runs lifecycle hooks (prestart, postbuild, prepare) by itself.
    let names: Vec<String> = scripts.iter().map(|(k, _)| k.clone()).collect();
    scripts.retain(|(k, _)| !is_lifecycle_hook(k, &names));
    // "start:prod" is a start script, and one for production. "start:dev" comes after every
    // other script but "dev".
    scripts.sort_by_key(|(k, _)| {
        let words: Vec<String> = words(k);
        let is = |w: &[&str]| words.iter().any(|x| w.contains(&x.as_str()));
        let place = words
            .iter()
            .find_map(|w| order.iter().position(|o| o == w))
            .unwrap_or(order.len());
        let dev = is(&["dev", "development", "watch", "debug", "local"]);
        (
            dev,
            place,
            words.len() > 1 && !is(&["prod", "production"]),
            words.len(),
        )
    });

    let script = |k: &str, body: &str| {
        let (label, command) = if pm == "npm" || pm == "bun" {
            (format!("{pm} run {k}"), format!("{pm_path} run {k}"))
        } else {
            (format!("{pm} {k}"), format!("{pm_path} {k}"))
        };
        Suggestion {
            label,
            command,
            detail: Some(body.to_string()),
            name: k.to_string(),
        }
    };
    let mut port = None;
    let mut suggestions = vec![];
    let mut tasks = vec![];
    if has_deps {
        tasks.push(Suggestion {
            label: format!("{pm} install"),
            command: format!("{pm_path} install"),
            detail: None,
            name: "install".into(),
        });
    }
    for (k, body) in &scripts {
        if is_task_script(k) {
            tasks.push(script(k, body));
        } else {
            if port.is_none() {
                port = port_in(body);
            }
            suggestions.push(script(k, body));
        }
    }

    let main = pkg["main"].as_str().map(str::to_string).or_else(|| {
        ["server.js", "index.js", "app.js", "main.js"]
            .iter()
            .find(|f| dir.join(f).is_file())
            .map(|s| s.to_string())
    });
    if let Some(main) = main.filter(|m| dir.join(m).is_file()) {
        let node = tool("node", &mut warnings);
        suggestions.push(Suggestion {
            label: format!("node {main}"),
            command: format!("{node} {main}"),
            detail: None,
            name: String::new(),
        });
    }
    warnings.dedup();
    Detection {
        kind: Kind::Node,
        name,
        suggestions,
        tasks,
        port,
        env_files: vec![],
        warnings,
        source: None,
        modes: vec![],
        mode: None,
        update_task: None,
        update_self_restart: false,
        own_commands: 0,
        install_task,
        found_tasks: vec![],
    }
}

/// Words in a script name that mark a one-off job rather than a server.
const TASK_WORDS: &[&str] = &[
    "test",
    "tests",
    "e2e",
    "coverage",
    "lint",
    "format",
    "fmt",
    "fix",
    "typecheck",
    "check",
    "build",
    "compile",
    "bundle",
    "clean",
    "cleanup",
    "install",
    "uninstall",
    "remove",
    "teardown",
    "stop",
    "kill",
    "down",
    "backup",
    "restore",
    "import",
    "export",
    "sync",
    "update",
    "package",
    "pack",
    "docs",
    "bench",
    "benchmark",
    "audit",
    "setup",
    "bootstrap",
    "generate",
    "codegen",
    "migrate",
    "migration",
    "migrations",
    "upgrade",
    "seed",
    "db",
    "prisma",
    "reset",
    "deploy",
    "release",
    "publish",
];

/// The words of a script or file name: "db:migrate" is "db" and "migrate".
fn words(name: &str) -> Vec<String> {
    name.to_ascii_lowercase()
        .split([':', '-', '_', '.', ' '])
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// "db:migrate", "build-prod", "test_unit" are tasks. "start", "start:prod", "dev" are not.
fn is_task_script(name: &str) -> bool {
    words(name)
        .iter()
        .any(|w| TASK_WORDS.contains(&w.as_str()) || w.starts_with("migrat"))
}

/// npm runs `preX` and `postX` around script X, and lifecycle scripts on install and publish.
fn is_lifecycle_hook(name: &str, all: &[String]) -> bool {
    const LIFECYCLE: &[&str] = &[
        "prepare",
        "prepublish",
        "prepublishOnly",
        "prepack",
        "postpack",
        "preinstall",
        "install",
        "postinstall",
        "dependencies",
    ];
    if LIFECYCLE.contains(&name) {
        return true;
    }
    ["pre", "post"].iter().any(|p| {
        name.strip_prefix(p)
            .is_some_and(|rest| !rest.is_empty() && all.iter().any(|n| n == rest))
    })
}

fn detect_dotnet(dir: &Path, proj: &Path) -> Detection {
    let mut warnings = vec![];
    let stem = proj
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let dotnet = tool("dotnet", &mut warnings);
    let mut suggestions = vec![];

    // A published build is faster to start and does not need the SDK.
    for rel in ["publish", "bin/Release/publish"] {
        let base = dir.join(rel);
        let exe = base.join(format!("{stem}.exe"));
        let dll = base.join(format!("{stem}.dll"));
        if exe.is_file() {
            suggestions.push(Suggestion {
                label: format!("{rel}/{stem}.exe"),
                command: quote(&exe),
                detail: None,
                name: String::new(),
            });
        } else if dll.is_file() {
            suggestions.push(Suggestion {
                label: format!("dotnet {rel}/{stem}.dll"),
                command: format!("{dotnet} {}", quote(&dll)),
                detail: None,
                name: String::new(),
            });
        }
    }
    let file = proj.file_name().unwrap().to_string_lossy().to_string();
    let file = if file.contains(' ') {
        format!("\"{file}\"")
    } else {
        file
    };
    suggestions.push(Suggestion {
        label: "dotnet run -c Release".into(),
        command: format!("{dotnet} run -c Release --no-launch-profile --project {file}"),
        detail: None,
        name: String::new(),
    });
    let mut tasks = vec![Suggestion {
        label: "dotnet publish -c Release -o publish".into(),
        command: format!("{dotnet} publish {file} -c Release -o publish"),
        detail: None,
        name: "build".into(),
    }];
    let proj_text = read_text(proj).unwrap_or_default();
    if proj_text.contains("Microsoft.EntityFrameworkCore") {
        tasks.push(Suggestion {
            label: "dotnet ef database update".into(),
            command: format!("{dotnet} ef database update --project {file}"),
            detail: Some("Needs the dotnet-ef tool".into()),
            name: "migrate".into(),
        });
    }

    let port = read_text(dir.join("Properties").join("launchSettings.json"))
        .ok()
        .and_then(|t| {
            let i = t.find("applicationUrl")?;
            let rest = &t[i..];
            let url = rest.split('"').nth(2)?;
            url.split(';')
                .find(|u| u.starts_with("http://"))
                .or(url.split(';').next())?
                .rsplit(':')
                .next()?
                .trim_end_matches('/')
                .parse()
                .ok()
        });
    Detection {
        kind: Kind::Dotnet,
        name: stem,
        suggestions,
        tasks,
        port,
        env_files: vec![],
        warnings,
        source: None,
        modes: vec![],
        mode: None,
        update_task: None,
        update_self_restart: false,
        own_commands: 0,
        install_task: None,
        found_tasks: vec![],
    }
}

fn is_python(dir: &Path) -> bool {
    [
        "requirements.txt",
        "pyproject.toml",
        "manage.py",
        "main.py",
        "app.py",
        "Pipfile",
    ]
    .iter()
    .any(|f| dir.join(f).is_file())
}

fn detect_python(dir: &Path) -> Detection {
    let mut warnings = vec![];
    let venv_python = [".venv", "venv", "env"]
        .iter()
        .map(|v| dir.join(v).join("Scripts").join("python.exe"))
        .find(|p| p.is_file());
    // Without a virtual environment, the install task makes one: packages installed into the
    // system Python land in the profile of whoever runs the install, where the service
    // cannot find them.
    let requirements = dir.join("requirements.txt").is_file();
    let python = match &venv_python {
        Some(p) => quote(p),
        None if requirements => {
            warnings.push(
                "No virtual environment yet (.venv). The install task creates it: run it before the first start.".into(),
            );
            quote(&dir.join(r".venv\Scripts\python.exe"))
        }
        None => {
            warnings.push(
                "No virtual environment found (.venv, venv). Using the system Python.".into(),
            );
            tool("python", &mut warnings)
        }
    };
    let deps = ["requirements.txt", "pyproject.toml", "Pipfile"]
        .iter()
        .filter_map(|f| read_text(dir.join(f)).ok())
        .collect::<String>()
        .to_ascii_lowercase();

    let mut suggestions = vec![];
    let mut port = None;
    if dir.join("manage.py").is_file() {
        suggestions.push(Suggestion {
            label: "Django (manage.py runserver)".into(),
            command: format!("{python} manage.py runserver 127.0.0.1:%PORT% --noreload"),
            detail: None,
            name: String::new(),
        });
        port = Some(8000);
    }
    for entry in ["main.py", "app.py", "server.py"] {
        if !dir.join(entry).is_file() {
            continue;
        }
        let module = entry.trim_end_matches(".py");
        if deps.contains("uvicorn") || deps.contains("fastapi") {
            suggestions.push(Suggestion {
                label: format!("uvicorn {module}:app"),
                command: format!("{python} -m uvicorn {module}:app --host 127.0.0.1 --port %PORT%"),
                detail: None,
                name: String::new(),
            });
            port = port.or(Some(8000));
        }
        if deps.contains("flask") {
            suggestions.push(Suggestion {
                label: format!("flask --app {module} run"),
                command: format!("{python} -m flask --app {module} run --port %PORT%"),
                detail: None,
                name: String::new(),
            });
            port = port.or(Some(5000));
        }
        suggestions.push(Suggestion {
            label: format!("python {entry}"),
            command: format!("{python} {entry}"),
            detail: None,
            name: String::new(),
        });
    }
    let mut tasks = vec![];
    if requirements {
        // The folder of the environment: also when it is there, for the next fresh clone.
        let venv = venv_python
            .as_ref()
            .and_then(|p| p.parent()?.parent()?.file_name())
            .map_or(".venv".into(), |n| n.to_string_lossy().to_string());
        let system = tool("python", &mut warnings);
        tasks.push(Suggestion {
            label: "pip install -r requirements.txt".into(),
            command: format!(
                r"(if not exist {venv}\Scripts\python.exe {system} -m venv {venv}) && {python} -m pip install -r requirements.txt"
            ),
            detail: None,
            name: "install".into(),
        });
    }
    if dir.join("manage.py").is_file() {
        tasks.push(Suggestion {
            label: "manage.py migrate".into(),
            command: format!("{python} manage.py migrate --noinput"),
            detail: None,
            name: "migrate".into(),
        });
        tasks.push(Suggestion {
            label: "manage.py collectstatic".into(),
            command: format!("{python} manage.py collectstatic --noinput"),
            detail: None,
            name: "collectstatic".into(),
        });
    }
    if dir.join("alembic.ini").is_file() {
        tasks.push(Suggestion {
            label: "alembic upgrade head".into(),
            command: format!("{python} -m alembic upgrade head"),
            detail: None,
            name: "upgrade".into(),
        });
    }
    Detection {
        kind: Kind::Python,
        name: folder_name(dir),
        suggestions,
        tasks,
        port,
        env_files: vec![],
        warnings,
        source: None,
        modes: vec![],
        mode: None,
        update_task: None,
        update_self_restart: false,
        own_commands: 0,
        install_task: None,
        found_tasks: vec![],
    }
}

fn detect_custom(dir: &Path) -> Detection {
    let mut suggestions = vec![];
    let mut tasks = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| {
                    ["exe", "bat", "cmd", "ps1"]
                        .iter()
                        .any(|x| e.eq_ignore_ascii_case(x))
                })
            })
            .collect();
        let stem = |f: &Path| {
            f.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        };
        // A file named after starting something is the likely one: "start.cmd" before "app.exe".
        files.sort_by_key(|f| {
            let starts = words(&stem(f))
                .iter()
                .any(|w| ["start", "run", "serve", "server"].contains(&w.as_str()));
            (!starts, f.clone())
        });
        for f in files {
            let name = f.file_name().unwrap().to_string_lossy().to_string();
            // Inno Setup's uninstaller, next to the program it removes.
            if name.to_ascii_lowercase().starts_with("unins0") {
                continue;
            }
            let command = if name.to_ascii_lowercase().ends_with(".ps1") {
                format!(
                    "powershell -NoProfile -ExecutionPolicy Bypass -File {}",
                    quote(&f)
                )
            } else {
                quote(&f)
            };
            let task = is_task_script(&stem(&f));
            let s = Suggestion {
                label: name,
                command,
                detail: None,
                name: if task { stem(&f) } else { String::new() },
            };
            if task {
                tasks.push(s);
            } else {
                suggestions.push(s);
            }
        }
    }
    Detection {
        kind: Kind::Custom,
        name: folder_name(dir),
        suggestions,
        tasks,
        port: None,
        env_files: vec![],
        warnings: vec![],
        source: None,
        modes: vec![],
        mode: None,
        update_task: None,
        update_self_restart: false,
        own_commands: 0,
        install_task: None,
        found_tasks: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("keeprun-detect-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn node_prefers_start_and_finds_port() {
        let d = tmp("node");
        std::fs::write(
            d.join("package.json"),
            r#"{"name":"@acme/hr-portal","scripts":{"dev":"vite --port 5173","start":"node server.js --port 3001","test":"x"}}"#,
        )
        .unwrap();
        std::fs::write(d.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(d.join(".env"), "PORT=4000\nDB_PASSWORD=x\n").unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.kind, Kind::Node);
        assert_eq!(r.name, "hr-portal");
        assert_eq!(r.suggestions[0].label, "pnpm start");
        assert_eq!(r.suggestions[1].label, "pnpm dev");
        assert!(!r.suggestions.iter().any(|s| s.label.contains("test")));
        assert_eq!(r.port, Some(3001));
        assert_eq!(r.default_env_file().unwrap().vars["DB_PASSWORD"], "x");
        assert!(r.tasks.iter().any(|s| s.label == "pnpm test"));
    }

    #[test]
    fn env_files_are_listed_for_choice() {
        let d = tmp("env-files");
        std::fs::write(d.join(".env.production"), "A=prod\n").unwrap();
        std::fs::write(d.join(".env.example"), "A=changeme\n").unwrap();
        std::fs::write(d.join(".env.local"), "PORT=4100\nB=2\n").unwrap();
        std::fs::write(d.join(".env"), "PORT=4000\nA=1\n").unwrap();
        std::fs::write(d.join(".envrc"), "export X=1\n").unwrap();
        let r = detect(&d).unwrap();
        let names: Vec<&str> = r.env_files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            [".env", ".env.local", ".env.production", ".env.example"]
        );
        assert!(r.env_files[3].template);
        assert_eq!(r.default_env_file().unwrap().name, ".env");
        assert_eq!(r.port, Some(4000));

        // Only a .env.local: it is the default. A lone template is never the default.
        let only_local = tmp("env-only-local");
        std::fs::write(only_local.join(".env.local"), "SECRET=x\n").unwrap();
        assert_eq!(
            detect(&only_local)
                .unwrap()
                .default_env_file()
                .unwrap()
                .name,
            ".env.local"
        );
        let only_example = tmp("env-only-example");
        std::fs::write(only_example.join(".env.example"), "SECRET=x\n").unwrap();
        assert!(detect(&only_example).unwrap().default_env_file().is_none());
    }

    #[test]
    fn node_scripts_split_into_run_and_tasks() {
        let d = tmp("node-tasks");
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"start":"node s.js","start:prod":"node s.js","preview":"vite preview","prestart":"x","db:migrate":"knex migrate:latest","seed":"node seed.js","build-prod":"tsc","postinstall":"x"},"dependencies":{"a":"1"}}"#,
        )
        .unwrap();
        let r = detect(&d).unwrap();
        let run: Vec<&str> = r.suggestions.iter().map(|s| s.label.as_str()).collect();
        let tasks: Vec<&str> = r.tasks.iter().map(|s| s.label.as_str()).collect();
        assert!(run.contains(&"npm run start"));
        assert!(run.contains(&"npm run start:prod"));
        assert!(run.contains(&"npm run preview"));
        assert!(!run
            .iter()
            .any(|l| l.contains("migrate") || l.contains("seed")));
        assert!(!run.contains(&"npm run prestart"));
        assert_eq!(tasks[0], "npm install");
        assert!(tasks.contains(&"npm run db:migrate"));
        assert!(tasks.contains(&"npm run seed"));
        assert!(tasks.contains(&"npm run build-prod"));
        assert!(!tasks.iter().any(|l| l.contains("postinstall")));
    }

    #[test]
    fn production_scripts_come_before_development_ones() {
        let d = tmp("node-order");
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"cleanup":"node c.js","dev":"vite","start:dev":"nodemon s.js","start:prod":"node s.js","worker":"node w.js"}}"#,
        )
        .unwrap();
        let r = detect(&d).unwrap();
        let run: Vec<&str> = r.suggestions.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(
            run,
            [
                "npm run start:prod",
                "npm run worker",
                "npm run start:dev",
                "npm run dev"
            ]
        );
    }

    #[test]
    fn a_folder_of_scripts_starts_with_the_start_script() {
        let d = tmp("custom-order");
        for f in [
            "build.cmd",
            "app.exe",
            "start.cmd",
            "unins000.exe",
            "uninstall.cmd",
        ] {
            std::fs::write(d.join(f), "").unwrap();
        }
        let r = detect(&d).unwrap();
        let run: Vec<&str> = r.suggestions.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(run, ["start.cmd", "app.exe"]);
        let tasks: Vec<&str> = r.tasks.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(tasks, ["build", "uninstall"]);
    }

    #[test]
    fn package_json_with_bom() {
        let d = tmp("node-bom");
        std::fs::write(
            d.join("package.json"),
            "\u{feff}{\"scripts\":{\"start\":\"node s.js\"}}",
        )
        .unwrap();
        assert_eq!(detect(&d).unwrap().suggestions[0].label, "npm run start");
    }

    #[test]
    fn python_with_fastapi() {
        let d = tmp("py");
        std::fs::write(d.join("requirements.txt"), "fastapi\nuvicorn\n").unwrap();
        std::fs::write(d.join("main.py"), "").unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.kind, Kind::Python);
        assert!(r.suggestions[0].command.contains("-m uvicorn main:app"));
        assert_eq!(r.port, Some(8000));
    }

    #[test]
    fn dotnet_project() {
        let d = tmp("dotnet");
        std::fs::write(d.join("Api.csproj"), "<Project/>").unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.kind, Kind::Dotnet);
        assert_eq!(r.name, "Api");
        assert!(r
            .suggestions
            .last()
            .unwrap()
            .command
            .contains("run -c Release --no-launch-profile --project Api.csproj"));
        // An update builds it, whatever words its name has.
        std::fs::rename(d.join("Api.csproj"), d.join("My Docs.csproj")).unwrap();
        let r = detect(&d).unwrap();
        assert!(r.tasks[0].command.contains("publish \"My Docs.csproj\" -c"));
        let tasks = [crate::model::TaskSpec {
            name: r.tasks[0].name.clone(),
            command: r.tasks[0].command.clone(),
        }];
        assert_eq!(crate::build::task(&tasks).unwrap().name, "build");
    }

    #[test]
    fn missing_dependencies_name_the_install_task() {
        let d = tmp("missing-deps");
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"start":"node s.js"},"dependencies":{"a":"1"}}"#,
        )
        .unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.install_task.as_deref(), Some("install"));
        assert!(r.install_note().unwrap().contains("npm install"));
        assert_eq!(r.own_commands, 0);
        // Installed: nothing to do.
        std::fs::create_dir(d.join("node_modules")).unwrap();
        assert_eq!(detect(&d).unwrap().install_task, None);
        std::fs::remove_dir(d.join("node_modules")).unwrap();
        // The project file's tasks replace the install task: a plain warning is left.
        std::fs::write(
            d.join(PROJECT_FILE),
            r#"{ "run": "node s.js", "tasks": { "setup": "node setup.js" } }"#,
        )
        .unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.install_task, None);
        assert!(r.warnings.iter().any(|w| w.contains("not installed")));
        // Its run command comes first and is counted as the project's own.
        assert_eq!(r.own_commands, 1);
        assert!(r.suggestions.len() > 1);
    }

    #[test]
    fn project_file_sets_run_tasks_and_port() {
        let d = tmp("project-file");
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"start":"node s.js","db:migrate":"knex migrate"},"dependencies":{"a":"1"}}"#,
        )
        .unwrap();
        std::fs::write(d.join("start.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(
            d.join(PROJECT_FILE),
            "\u{feff}{ \"run\": \"start.cmd\", \"tasks\": { \"update\": \"start.cmd update\", \"setup\": \"start.cmd setup\" }, \"port\": 3100 }",
        )
        .unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.source.as_deref(), Some("keeprun.json"));
        assert_eq!(r.suggestions[0].command, "start.cmd");
        // The detected commands stay as alternatives.
        assert!(r.suggestions.iter().any(|s| s.label == "npm run start"));
        // The file's tasks replace the detected ones: no npm install, no db:migrate.
        let tasks: Vec<(&str, &str)> = r
            .tasks
            .iter()
            .map(|t| (t.name.as_str(), t.command.as_str()))
            .collect();
        assert_eq!(
            tasks,
            [("setup", "start.cmd setup"), ("update", "start.cmd update")]
        );
        // The detected ones are still listed, as a list of their own.
        let found: Vec<&str> = r.found_tasks.iter().map(|t| t.label.as_str()).collect();
        assert!(found.contains(&"npm run db:migrate"), "{found:?}");
        assert!(!found.iter().any(|l| l.contains("start.cmd")), "{found:?}");
        assert_eq!(r.port, Some(3100));
        assert!(!r.warnings.iter().any(|w| w.contains("keeprun")));
    }

    #[test]
    fn project_file_names_its_own_update_command() {
        let d = tmp("project-update");
        std::fs::write(d.join("start.cmd"), "").unwrap();
        let with = |json: &str, mode: Option<&str>| {
            std::fs::write(d.join(PROJECT_FILE), json).unwrap();
            detect_in_mode(&d, mode).unwrap()
        };
        let update = |r: &Detection| {
            let name = r.update_task.clone()?;
            let t = r.tasks.iter().find(|t| t.name == name)?;
            Some((name, t.command.clone(), r.update_self_restart))
        };

        // A string: Keeprun restarts the app after it.
        let r = with(r#"{"run":"start.cmd","update":"start.cmd update"}"#, None);
        assert_eq!(
            update(&r),
            Some(("update".into(), "start.cmd update".into(), false))
        );
        // "command" and "restart" are fields, not modes.
        let r = with(
            r#"{"update":{"command":"start.cmd update","restart":"self"}}"#,
            None,
        );
        assert_eq!(
            update(&r),
            Some(("update".into(), "start.cmd update".into(), true))
        );
        assert!(
            r.modes.is_empty() && r.warnings.is_empty(),
            "{:?}",
            r.warnings
        );

        // A task named update alone stays a task: run on demand only.
        let r = with(r#"{"tasks":{"update":"start.cmd update"}}"#, None);
        assert_eq!(r.update_task, None);
        // The same command saved as a task is used under its name. A different one gives way.
        let r = with(
            r#"{"tasks":{"deploy":"start.cmd go"},"update":"start.cmd go"}"#,
            None,
        );
        assert_eq!(r.update_task.as_deref(), Some("deploy"));
        assert_eq!(r.tasks.len(), 1);
        let r = with(
            r#"{"tasks":{"update":"start.cmd a"},"update":"start.cmd b"}"#,
            None,
        );
        assert_eq!(update(&r).unwrap().1, "start.cmd b");
        assert_eq!(r.tasks.len(), 1);
        assert!(r.warnings.iter().any(|w| w.contains("two update commands")));

        // Per mode, inside command. A mode without one says what happens instead.
        let json = r#"{"run":{"demo":"start.cmd dev","production":"start.cmd"},"update":{"command":{"production":"start.cmd update"}}}"#;
        assert_eq!(
            update(&with(json, Some("production"))).unwrap().1,
            "start.cmd update"
        );
        let r = with(json, Some("demo"));
        assert_eq!(r.update_task, None);
        assert!(r.warnings.iter().any(|w| w.contains("no update command")));

        // Mistakes are reported by name, not guessed at.
        for (json, says) in [
            (r#"{"update":{"command":"x","restart":"never"}}"#, "never"),
            (r#"{"update":{"production":"x"}}"#, "production"),
            (r#"{"update":{"restart":"self"}}"#, "command"),
        ] {
            let r = with(json, None);
            assert_eq!(r.source, None);
            assert!(
                r.warnings.iter().any(|w| w.contains(says)),
                "{json}: {:?}",
                r.warnings
            );
        }
    }

    #[test]
    fn project_file_in_package_json_and_precedence() {
        let d = tmp("project-pkg");
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"start":"node s.js","build":"tsc"},"keeprun":{"run":"serve.bat","port":4200}}"#,
        )
        .unwrap();
        std::fs::write(d.join("serve.bat"), "").unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.source.as_deref(), Some("package.json"));
        assert_eq!(r.suggestions[0].command, "serve.bat");
        assert_eq!(r.port, Some(4200));
        // No tasks key: the detected tasks stay.
        assert!(r.tasks.iter().any(|t| t.name == "build"));

        // keeprun.json wins over the package.json key, and the dialog says so.
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":"serve.bat --prod"}"#).unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.source.as_deref(), Some("keeprun.json"));
        assert_eq!(r.suggestions[0].command, "serve.bat --prod");
        assert!(r.warnings.iter().any(|w| w.contains("both exist")));
    }

    #[test]
    fn project_file_works_for_any_folder_and_reports_errors() {
        let d = tmp("project-custom");
        std::fs::write(d.join("run.ps1"), "").unwrap();
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":"run"}"#).unwrap();
        std::fs::write(d.join("run.cmd"), "").unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.kind, Kind::Custom);
        assert_eq!(r.suggestions[0].command, "run");

        // A broken file is reported, and detection carries on without it.
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":"x", "comand":"y"}"#).unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.source, None);
        assert!(r.warnings.iter().any(|w| w.contains("not valid")));

        // A command not in the folder is looked up on PATH, or reported.
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":"no-such-tool-xyz serve"}"#).unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.suggestions[0].command, "no-such-tool-xyz serve");
        assert!(r.warnings.iter().any(|w| w.contains("no-such-tool-xyz")));
        if let Some(cmd) = which("cmd") {
            std::fs::write(d.join(PROJECT_FILE), r#"{"run":"cmd /c echo hi"}"#).unwrap();
            let r = detect(&d).unwrap();
            assert_eq!(
                r.suggestions[0].command,
                format!("{} /c echo hi", quote(&cmd))
            );
        }
    }

    #[test]
    fn project_file_commands_per_mode() {
        let d = tmp("project-modes");
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"dev":"next dev","start":"next start"},"dependencies":{"next":"1"}}"#,
        )
        .unwrap();
        std::fs::write(d.join("start.cmd"), "").unwrap();
        std::fs::write(
            d.join(PROJECT_FILE),
            r#"{
                "run": { "production": "start.cmd", "demo": "start.cmd dev" },
                "tasks": {
                    "setup": "start.cmd setup",
                    "seed": { "demo": "start.cmd seed" }
                }
            }"#,
        )
        .unwrap();

        // No mode: nothing chosen, both offered, and a warning says how to choose.
        let r = detect(&d).unwrap();
        assert_eq!(r.modes, ["production", "demo"]);
        assert_eq!(r.mode, None);
        assert!(r.warnings.iter().any(|w| w.contains("--mode production")));
        let tasks: Vec<&str> = r.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(tasks, ["setup"]);

        // Demo, in any case: its command first, production's still offered after it.
        let r = detect_in_mode(&d, Some("Demo")).unwrap();
        assert_eq!(r.mode.as_deref(), Some("demo"));
        assert_eq!(r.suggestions[0].command, "start.cmd dev");
        assert_eq!(
            r.suggestions[0].detail.as_deref(),
            Some("From keeprun.json, mode demo")
        );
        assert_eq!(r.suggestions[1].command, "start.cmd");
        let tasks: Vec<(&str, &str)> = r
            .tasks
            .iter()
            .map(|t| (t.name.as_str(), t.command.as_str()))
            .collect();
        assert_eq!(
            tasks,
            [("seed", "start.cmd seed"), ("setup", "start.cmd setup")]
        );
        assert!(!r.warnings.iter().any(|w| w.contains("mode")));

        // Production has no seed task: left out, and said so.
        let r = detect_in_mode(&d, Some("production")).unwrap();
        assert_eq!(r.suggestions[0].command, "start.cmd");
        assert!(r.warnings.iter().any(|w| w.contains("seed")));

        // A mode the file does not name.
        let r = detect_in_mode(&d, Some("staging")).unwrap();
        assert_eq!(r.mode, None);
        assert!(r.warnings.iter().any(|w| w.contains("no mode \"staging\"")));

        // One mode only: used without asking. A plain string still works for every mode.
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":{"demo":"start.cmd dev"}}"#).unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.mode.as_deref(), Some("demo"));
        assert_eq!(r.suggestions[0].command, "start.cmd dev");
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":"start.cmd"}"#).unwrap();
        let r = detect_in_mode(&d, Some("demo")).unwrap();
        assert!(r.modes.is_empty());
        assert_eq!(r.suggestions[0].command, "start.cmd");

        // A mode named twice is an error in the file.
        std::fs::write(d.join(PROJECT_FILE), r#"{"run":{"demo":"a","Demo":"b"}}"#).unwrap();
        let r = detect(&d).unwrap();
        assert_eq!(r.source, None);
        assert!(r.warnings.iter().any(|w| w.contains("given twice")));
    }

    #[test]
    fn ports() {
        assert_eq!(port_in("vite --port 5173"), Some(5173));
        assert_eq!(port_in("next start -p 3000"), Some(3000));
        assert_eq!(port_in("node x.js"), None);
    }
}
