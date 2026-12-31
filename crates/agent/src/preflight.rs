//! Things that will make a start or a task fail, found before anyone clicks: the folder is
//! gone, a command's program is not on the PATH of the account the agent runs as, another
//! program holds the port, or Git refuses the repository for that account. Each shows on the
//! app as a notice. Only reads: folders, access lists and Git's config files. Git never runs
//! here.

use crate::{acl, job, runas};
use keeprun_core::build;
use keeprun_core::model::{AppSpec, Notice, NoticeKind};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// At most this many commands are reported as missing their program: one cause, usually.
const MAX_MISSING: usize = 3;

/// Everyone can change what runs with rights they do not have themselves.
pub fn folder_open(group: &str, cwd: &Path, run_as: Option<&str>) -> String {
    let (account, gain) = match run_as {
        None => ("LocalSystem", "with full control of it".to_string()),
        Some(a) => (a, "with the rights of that account".to_string()),
    };
    format!(
        "{group} can change files in {}, and Keeprun runs them as {account}. Any user of this \
         computer could run code {gain}. Move the app under your user folder, or remove that \
         access.",
        cwd.display()
    )
}

/// The account the app is set to run as must be able to use the app folder.
fn folder_access(cwd: &Path, account: &str) -> Option<Notice> {
    let cannot = match runas::access(account, cwd)? {
        runas::Access::Full => return None,
        runas::Access::ReadOnly => {
            "cannot add or change files in it. That is fine for an app that writes nothing \
             there. Data, logs, installs and builds in the folder fail"
        }
        runas::Access::None => "may not open it, so the app and its tasks cannot start",
    };
    Some(Notice {
        kind: NoticeKind::FolderAccess,
        text: format!(
            "The app runs as {account}, which has too few rights on {}: it {cannot}. To give it \
             access, run this in a terminal opened as administrator:",
            cwd.display()
        ),
        fix: Some(keeprun_core::account::grant_command(account, cwd)),
    })
}

/// What stands in the way of `spec`. `listening` is every (pid, port) open on the computer,
/// `own` the processes known to be the app's, in or outside Keeprun.
pub fn check(
    spec: &AppSpec,
    env: &BTreeMap<String, String>,
    active: bool,
    listening: &[(u32, u16)],
    own: &[u32],
) -> Vec<Notice> {
    let system = job::runs_as_local_system();
    let run_as = spec.run_as.as_deref().filter(|_| system);
    let account = match run_as {
        Some(a) => format!("the {a} account, which this app and its tasks run as"),
        None if system => {
            "the LocalSystem account, which the Keeprun service runs apps and tasks as".into()
        }
        None => "the account the Keeprun agent runs as".to_string(),
    };
    let cwd = &spec.cwd;
    if !cwd.is_dir() {
        let mapped = if system {
            " A drive letter mapped for your own account, such as a network drive, does not \
             exist for the service: use the \\\\server\\share path or a folder on a local disk."
        } else {
            ""
        };
        return vec![Notice {
            kind: NoticeKind::FolderMissing,
            text: format!(
                "The folder {} does not exist for {account}. Starting the app or running a \
                 task fails until it does.{mapped}",
                cwd.display()
            ),
            fix: None,
        }];
    }
    let mut out = vec![];
    if system {
        if let Some(group) = acl::writable_by_everyone(cwd) {
            out.push(Notice {
                kind: NoticeKind::FolderOpen,
                text: folder_open(group, cwd, run_as),
                fix: None,
            });
        }
        out.extend(run_as.and_then(|a| folder_access(cwd, a)));
        if uses_git(spec) {
            out.extend(git_owner(cwd, run_as));
        }
    }
    let path = search_path(env);
    let commands = std::iter::once((None, spec.command.as_str())).chain(
        spec.tasks
            .iter()
            .map(|t| (Some(&t.name), t.command.as_str())),
    );
    let fresh = keeprun_core::update::fresh(spec);
    let mut seen: Vec<String> = vec![];
    for (task, command) in commands {
        let Some(program) = missing_program(command, cwd, &path) else {
            continue;
        };
        // `publish\\app.exe` in a fresh clone: the first update builds it, and the app says so.
        if program.contains(['\\', '/']) && !Path::new(&program).is_absolute() && fresh {
            continue;
        }
        if seen.iter().any(|s| s.eq_ignore_ascii_case(&program)) || seen.len() >= MAX_MISSING {
            continue;
        }
        let whose = match task {
            Some(name) => format!("The {name} task"),
            None => "The app's command".into(),
        };
        out.push(Notice {
            kind: NoticeKind::ProgramMissing,
            text: format!(
                "{whose} starts with {program}, which is not found for {account}. It would \
                 fail as \"not recognized\". Write the full path to the program in the \
                 command, or install the program for all users so it is on the machine PATH, \
                 then restart the Keeprun Agent service."
            ),
            fix: None,
        });
        seen.push(program);
    }
    out.extend(project_file(spec));
    if !active {
        if let Some(port) = job::port_of(env).filter(|p| job::reserved_range(*p).is_none()) {
            let holder = listening
                .iter()
                .find(|(pid, p)| *p == port && !own.contains(pid));
            if let Some((pid, _)) = holder {
                let name = job::process_name(*pid).unwrap_or_else(|| "another program".into());
                out.push(Notice {
                    kind: NoticeKind::PortInUse,
                    text: format!(
                        "Port {port} is in use by {name} (PID {pid}), so the app cannot start \
                         on it. Stop that program or choose another port in Settings."
                    ),
                    fix: None,
                });
            }
        }
    }
    out
}

/// Say when the app and the keeprun.json in its folder stand apart: the next update takes what
/// changed, or cannot.
fn project_file(spec: &AppSpec) -> Option<Notice> {
    use keeprun_core::check::{drift, Drift};
    let apply = || Some(format!("keeprun set {} --from-file", spec.id));
    let (text, fix) = match drift(&spec.cwd, spec)? {
        Drift::NotUsed => (
            "The folder has a keeprun.json that this app does not use: it was added without it. \
             To take its commands from the file, now and in every update:"
                .to_string(),
            apply(),
        ),
        Drift::Changed(names) => (
            format!(
                "keeprun.json has something new for: {}. The next update uses it. To use it now:",
                names.join(", ")
            ),
            apply(),
        ),
        Drift::Unusable(why) if spec.project.is_some() => {
            (format!("{why} Until then the app cannot update."), None)
        }
        Drift::Unusable(why) => (why, None),
    };
    Some(Notice {
        kind: NoticeKind::ProjectFile,
        text,
        fix,
    })
}

/// Whether a command of the app is likely to call Git: it has its own update command, which
/// usually pulls or reads the commit, or a command names git.
fn uses_git(spec: &AppSpec) -> bool {
    let names_git = |c: &str| {
        c.to_ascii_lowercase()
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|w| w == "git")
    };
    spec.update_task.is_some()
        || names_git(&spec.command)
        || spec.tasks.iter().any(|t| names_git(&t.command))
}

/// LocalSystem and Administrators: the owners Git accepts for a process that runs as
/// LocalSystem.
fn git_accepts(sid: &str) -> bool {
    sid == "S-1-5-18" || sid == "S-1-5-32-544"
}

/// Git refuses a repository whose folder another account owns ("dubious ownership"), unless
/// `safe.directory` in the system config, or in the config of the account itself, names it.
fn git_owner(cwd: &Path, run_as: Option<&str>) -> Option<Notice> {
    let (top, git) = build::repo(cwd)?;
    let own = match run_as {
        Some(a) => Some(runas::sid(a)?),
        None => None,
    };
    let foreign = [&top, &git].into_iter().find_map(|p| {
        let sid = acl::owner(p).ok()?;
        let accepted = match &own {
            Some(own) => *own == sid,
            None => git_accepts(&sid),
        };
        (!accepted).then(|| acl::owner_name(p).unwrap_or(sid))
    })?;
    if git_trusts(&top, run_as.is_none()) {
        return None;
    }
    let folder = top.display().to_string().replace('\\', "/");
    Some(Notice {
        kind: NoticeKind::GitOwner,
        text: format!(
            "Git will refuse this repository in tasks: {foreign} owns {folder}, and Keeprun \
             runs tasks as {}. A task that calls git, such as the update command, fails with \
             \"dubious ownership\". Run this once in a terminal opened as administrator:",
            run_as.unwrap_or("LocalSystem")
        ),
        fix: Some(format!(
            "git config --system --add safe.directory \"{folder}\""
        )),
    })
}

/// The config files Git reads `safe.directory` from for this account: the system config next
/// to each Git on PATH, the one in ProgramData, and with `own` the agent account's own.
fn git_configs(own: bool) -> Vec<PathBuf> {
    let mut files = vec![];
    for dir in std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
    {
        if !dir.join("git.exe").is_file() {
            continue;
        }
        // Git for Windows: <root>\cmd\git.exe, <root>\bin\git.exe or <root>\mingw64\bin.
        for up in dir.ancestors().skip(1).take(2) {
            files.push(up.join("etc").join("gitconfig"));
        }
    }
    if let Some(data) = std::env::var_os("ProgramData") {
        files.push(Path::new(&data).join("Git").join("config"));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|_| own) {
        let home = Path::new(&home);
        files.push(home.join(".gitconfig"));
        files.push(home.join(".config").join("git").join("config"));
    }
    files
}

fn git_trusts(top: &Path, own: bool) -> bool {
    let texts: Vec<String> = git_configs(own)
        .iter()
        .filter_map(|f| std::fs::read_to_string(f).ok())
        .collect();
    safe_directory(texts.iter().map(String::as_str), top)
}

/// Whether a `safe.directory` entry in these config texts covers `top`: the folder itself,
/// `*`, or a parent ending in `/*`.
fn safe_directory<'a>(texts: impl Iterator<Item = &'a str>, top: &Path) -> bool {
    let norm = |s: &str| {
        s.trim()
            .trim_matches('"')
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    let want = norm(&top.display().to_string());
    for text in texts {
        let mut in_safe = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_safe = line
                    .trim_matches(|c| c == '[' || c == ']')
                    .trim()
                    .eq_ignore_ascii_case("safe");
                continue;
            }
            if !in_safe {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if !key.trim().eq_ignore_ascii_case("directory") {
                continue;
            }
            let value = norm(value);
            if value == "*" || value == want {
                return true;
            }
            if let Some(parent) = value.strip_suffix("/*") {
                if want.starts_with(&format!("{parent}/")) {
                    return true;
                }
            }
        }
    }
    false
}

/// The folders a bare program name is looked up in: the app's own PATH when its environment
/// sets one, else the agent's.
fn search_path(env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let path = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    std::env::split_paths(&path).collect()
}

const EXTENSIONS: &[&str] = &["", ".com", ".exe", ".bat", ".cmd"];

/// The program `command` starts with, when no file for it is found in `cwd` or on `path`.
/// None when it is found, and when the first word is not plainly a program name: a cmd.exe
/// word, a variable, a redirection or a block.
fn missing_program(command: &str, cwd: &Path, path: &[PathBuf]) -> Option<String> {
    let first = command.trim_start();
    let program = match first.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => first.split_whitespace().next()?,
    };
    if program.is_empty()
        || program.contains(['%', '(', ')', '&', '|', '<', '>', '=', '^', '!', '*', '?'])
        || program.starts_with('@')
        || keeprun_core::detect::BUILTINS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(program))
    {
        return None;
    }
    let exists = |base: PathBuf| {
        EXTENSIONS.iter().any(|ext| {
            let mut name = base.clone().into_os_string();
            name.push(ext);
            Path::new(&name).is_file()
        })
    };
    let found = if program.contains(['\\', '/', ':']) {
        let p = Path::new(program);
        exists(if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        })
    } else {
        exists(cwd.join(program)) || path.iter().any(|dir| exists(dir.join(program)))
    };
    (!found).then(|| program.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_safe_directory_entries() {
        let top = Path::new(r"E:\apps\shop");
        let cfg = "[core]\n\tautocrlf = true\n[safe]\n\tdirectory = E:/apps/shop\n";
        assert!(safe_directory([cfg].into_iter(), top));
        assert!(safe_directory(["[safe]\ndirectory = *\n"].into_iter(), top));
        assert!(safe_directory(
            ["[safe]\ndirectory = e:/apps/*\n"].into_iter(),
            top
        ));
        // Another folder, and a `directory` key outside [safe], do not count.
        assert!(!safe_directory(
            ["[safe]\ndirectory = E:/apps/other\n"].into_iter(),
            top
        ));
        assert!(!safe_directory(
            ["[other]\ndirectory = E:/apps/shop\n"].into_iter(),
            top
        ));
    }

    #[test]
    fn reports_only_programs_that_are_not_found() {
        let dir = std::env::temp_dir().join(format!("keeprun-preflight-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        std::fs::write(dir.join("start.cmd"), "").unwrap();
        std::fs::write(dir.join("tools").join("node.exe"), "").unwrap();
        let path = vec![dir.join("tools")];
        // In the folder, on PATH, with a full path, quoted.
        assert_eq!(missing_program("start.cmd update", &dir, &path), None);
        assert_eq!(missing_program("node server.js", &dir, &path), None);
        let full = dir.join("tools").join("node.exe");
        assert_eq!(
            missing_program(&format!("\"{}\" server.js", full.display()), &dir, &path),
            None
        );
        // Words cmd.exe runs itself, and things that are not a program name.
        assert_eq!(missing_program("set A=1 && node x.js", &dir, &path), None);
        assert_eq!(missing_program("%NODE% x.js", &dir, &path), None);
        // Not found anywhere.
        assert_eq!(
            missing_program("pnpm install", &dir, &path),
            Some("pnpm".into())
        );
        assert_eq!(
            missing_program(r"C:\nowhere\tool.exe run", &dir, &path),
            Some(r"C:\nowhere\tool.exe".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expects_git_only_from_commands_that_name_it() {
        let spec = |command: &str, update: Option<&str>| -> AppSpec {
            serde_json::from_value(serde_json::json!({
                "id": "a", "name": "a", "cwd": "C:\\", "command": command,
                "tasks": [{ "name": "update", "command": "start.cmd update" }],
                "update_task": update,
            }))
            .unwrap()
        };
        assert!(!uses_git(&spec("npm start", None)));
        assert!(uses_git(&spec("npm start", Some("update"))));
        assert!(uses_git(&spec("git pull && npm start", None)));
        // A word that only holds the letters is not git.
        assert!(!uses_git(&spec("node digit.js", None)));
    }
}
