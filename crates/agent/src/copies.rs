//! Copies of an app started outside Keeprun, e.g. `npm run dev` in a terminal or by a coding
//! agent. Two copies fight over the port and files, and the output of the outside copy never
//! reaches Keeprun. Keeprun ends outside copies when it starts the app and while it runs.
//!
//! A copy is a process outside every Keeprun job that listens on a TCP port and runs from the
//! app folder: its command line names a file there, like
//! `node C:\app\node_modules\next\...\start-server.js`, or it is a runtime such as node.exe or
//! python.exe started in the folder (`node server.js`). Editors and language servers do not
//! listen, and a shell or coding agent working in the folder is not a runtime. The copy ends
//! from its topmost parent that also runs from the folder, with every process under it.
//!
//! Dev tools run from the folder too, such as Prisma Studio or Storybook. So Keeprun learns a
//! [`Fingerprint`] of its own copy while it runs: the command lines and ports of its processes
//! that listen. Once it knows one, only matching copies count. Until then, a match shows on the
//! app when a runtime listens in it, and only one that holds the app's own port is ended by a
//! start: a database running from the folder also matches, and is not the app.

pub use crate::job::ProcInfo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

/// What Keeprun's own copy of an app looks like, learned while it runs.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// [`signature`]s of its processes that listen.
    pub commands: BTreeSet<String>,
    pub ports: BTreeSet<u16>,
}

impl Fingerprint {
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.ports.is_empty()
    }

    /// Is this copy the same app? It holds one of its ports, or runs one of its commands.
    pub fn matches(&self, copy: &Copy, ports: &[u16], probe: Probe) -> bool {
        ports.iter().any(|p| self.ports.contains(p))
            || copy.pids.iter().any(|&pid| {
                probe(pid)
                    .is_some_and(|i| signature(&i.cmd).is_some_and(|s| self.commands.contains(&s)))
            })
    }
}

/// A command line without its program, quotes, case and number arguments, so the same app
/// matches however it was started: `"C:\Program Files\nodejs\node.exe" C:\app\server.js`
/// and `node c:/app/server.js 51234` both give `c:\app\server.js`. None when only the program
/// is left, which says nothing about the app.
pub fn signature(cmd: &str) -> Option<String> {
    let cmd = normalize(cmd);
    let cmd = cmd.trim_start();
    // The program may be quoted, with spaces inside: "c:\program files\nodejs\node.exe".
    let args = match cmd.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?.1,
        None => cmd.split_once(char::is_whitespace)?.1,
    };
    let args = args.replace('"', " ");
    let rest: Vec<&str> = args
        .split_whitespace()
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .collect();
    (!rest.is_empty()).then(|| rest.join(" "))
}

/// A process from a system snapshot.
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
}

/// Command line, start time and current folder of a process, None when unreadable.
pub type Probe<'a> = &'a dyn Fn(u32) -> Option<ProcInfo>;

/// Programs that run an app's code. One of these started in the app folder runs the app,
/// while a shell or coding agent there only works on it.
const RUNTIMES: [&str; 11] = [
    "node.exe",
    "bun.exe",
    "deno.exe",
    "python.exe",
    "pythonw.exe",
    "dotnet.exe",
    "java.exe",
    "javaw.exe",
    "ruby.exe",
    "php.exe",
    "php-cgi.exe",
];

/// One outside copy: the process it ends from and every process in it, children first.
#[derive(Debug, PartialEq)]
pub struct Copy {
    pub root: u32,
    pub name: String,
    pub pids: Vec<u32>,
}

/// What a process running from an app's folder is to the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// The app itself: a start ends it.
    App,
    /// It may be the app, which Keeprun has not seen running yet: shown, and ended only when
    /// the user asks for it.
    Maybe,
    /// Something else, such as a dev tool.
    No,
}

impl Copy {
    /// Judge the copy, which listens on `ports`. `own_port` is the port the app is set to.
    pub fn known(
        &self,
        fp: &Fingerprint,
        ports: &[u16],
        own_port: Option<u16>,
        runtime_listens: bool,
        probe: Probe,
    ) -> Known {
        if own_port.is_some_and(|p| ports.contains(&p)) || fp.matches(self, ports, probe) {
            Known::App
        } else if fp.is_empty() && runtime_listens {
            Known::Maybe
        } else {
            Known::No
        }
    }
}

/// Is `name` a program that runs an app's code, such as node.exe?
pub fn is_runtime(name: &str) -> bool {
    RUNTIMES.iter().any(|r| r.eq_ignore_ascii_case(name))
}

/// Whether a folder is no place for an app: a drive root, or Windows' own folder. Programs
/// that have nothing to do with the app run from there, Windows services among them.
pub fn not_an_app_folder(folder: &Path) -> bool {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    // The real folder too: `C:\app\..` and a link to `C:\` name the root as well.
    let real = std::fs::canonicalize(folder).ok();
    [Some(folder.to_path_buf()), real]
        .into_iter()
        .flatten()
        .any(|f| {
            let key = folder_key(&f);
            let windows = folder_key(Path::new(&windows));
            let own_temp = format!("{windows}temp\\");
            (key.len() == 3 && key.ends_with(":\\"))
                || (key.starts_with(&windows) && !(key.starts_with(&own_temp) && key != own_temp))
        })
}

/// Lowercase, forward slashes as backslashes, repeated backslashes collapsed.
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        let c = if c == '/' { '\\' } else { c };
        if !(c == '\\' && out.ends_with('\\')) {
            out.push(c);
        }
    }
    out
}

/// `C:\app` as `c:\app\`, the prefix every file inside it starts with.
pub fn folder_key(folder: &Path) -> String {
    let raw = folder.to_string_lossy();
    let mut k = normalize(raw.strip_prefix(r"\\?\").unwrap_or(&raw));
    if !k.ends_with('\\') {
        k.push('\\');
    }
    k
}

/// Does the command line name a file in `folder`, and not in a managed app folder inside it?
fn names_folder(cmd: &str, folder: &str, others: &[String]) -> bool {
    let cmd = normalize(cmd);
    cmd.contains(folder)
        && !others
            .iter()
            .any(|o| o.len() > folder.len() && o.starts_with(folder) && cmd.contains(o.as_str()))
}

/// Is `dir` the app folder or inside it, and not in a managed app folder inside it?
fn in_folder(dir: &str, folder: &str, others: &[String]) -> bool {
    let dir = folder_key(Path::new(dir));
    dir.starts_with(folder)
        && !others
            .iter()
            .any(|o| o.len() > folder.len() && o.starts_with(folder) && dir.starts_with(o.as_str()))
}

/// Does this process run from the app folder?
fn runs_from(name: &str, info: &ProcInfo, folder: &str, others: &[String]) -> bool {
    // A script from a managed app folder inside this one belongs to that app.
    let cmd = normalize(&info.cmd);
    if others
        .iter()
        .any(|o| o.len() > folder.len() && o.starts_with(folder) && cmd.contains(o.as_str()))
    {
        return false;
    }
    names_folder(&info.cmd, folder, others)
        || (is_runtime(name)
            && info
                .cwd
                .as_deref()
                .is_some_and(|d| in_folder(d, folder, others)))
}

/// Outside copies of the app in `folder` (a [`folder_key`]). `others` are the other managed
/// app folders, `own` the processes in Keeprun jobs, `listening` the pids with a TCP listener.
pub fn find(
    procs: &[Proc],
    folder: &str,
    others: &[String],
    own: &HashSet<u32>,
    listening: &HashSet<u32>,
    probe: Probe,
) -> Vec<Copy> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let me = std::process::id();
    let outside = |pid: u32| pid > 4 && pid != me && !own.contains(&pid);
    let matches = |pid: u32| {
        let name = &by_pid.get(&pid)?.name;
        probe(pid)
            .filter(|i| runs_from(name, i, folder, others))
            .map(|i| i.started)
    };

    let mut roots: Vec<u32> = vec![];
    for &pid in listening {
        if !outside(pid) || !by_pid.contains_key(&pid) {
            continue;
        }
        let Some(mut started) = matches(pid) else {
            continue;
        };
        // Climb to the topmost parent that is part of the same copy. A parent started after
        // its child is a reused pid, not the real parent.
        let mut root = pid;
        for _ in 0..64 {
            let parent = by_pid[&root].parent;
            if !outside(parent) || !by_pid.contains_key(&parent) {
                break;
            }
            match matches(parent) {
                Some(t) if t <= started => {
                    root = parent;
                    started = t;
                }
                _ => break,
            }
        }
        if !roots.contains(&root) {
            roots.push(root);
        }
    }

    // A root inside another copy is already covered by that copy.
    let mut copies: Vec<Copy> = roots
        .iter()
        .map(|&root| Copy {
            root,
            name: by_pid[&root].name.clone(),
            pids: tree(procs, root, &outside, probe),
        })
        .collect();
    let all: Vec<(u32, HashSet<u32>)> = copies
        .iter()
        .map(|c| (c.root, c.pids.iter().copied().collect()))
        .collect();
    copies.retain(|c| {
        !all.iter()
            .any(|(r, set)| *r != c.root && set.contains(&c.root))
    });
    copies.sort_by_key(|c| c.root);
    copies
}

/// `root` and every process under it outside Keeprun, deepest first.
fn tree(procs: &[Proc], root: u32, outside: &dyn Fn(u32) -> bool, probe: Probe) -> Vec<u32> {
    let started = |pid| probe(pid).map(|i| i.started);
    let mut order = vec![root];
    let mut i = 0;
    while i < order.len() {
        let parent = order[i];
        let parent_started = started(parent);
        for p in procs {
            if p.parent == parent && outside(p.pid) && !order.contains(&p.pid) {
                // Skip a process whose parent pid was reused after it started.
                let ok = match (parent_started, started(p.pid)) {
                    (Some(a), Some(b)) => b >= a,
                    _ => true,
                };
                if ok {
                    order.push(p.pid);
                }
            }
        }
        i += 1;
    }
    order.reverse();
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_roots_and_the_windows_folder_are_not_app_folders() {
        for f in [
            r"C:\",
            r"C:\Windows",
            r"c:/windows/System32",
            r"C:\Windows\Temp",
        ] {
            assert!(not_an_app_folder(Path::new(f)), "{f}");
        }
        for f in [
            r"C:\app",
            r"C:\WindowsApps2\x",
            r"C:\Windows\Temp\x",
            r"\\srv\share\app",
        ] {
            assert!(!not_an_app_folder(Path::new(f)), "{f}");
        }
    }

    #[test]
    fn a_start_ends_only_what_is_surely_the_app() {
        let copy = Copy {
            root: 5,
            name: "postgres.exe".into(),
            pids: vec![5],
        };
        let probe = |_: u32| -> Option<ProcInfo> {
            Some(ProcInfo {
                cmd: r"postgres.exe -D C:\app\data".into(),
                started: 1,
                cwd: None,
            })
        };
        let none = Fingerprint::default();
        // Never seen running: a database in the folder is neither ended nor shown.
        assert_eq!(copy.known(&none, &[5432], None, false, &probe), Known::No);
        assert_eq!(copy.known(&none, &[3000], None, true, &probe), Known::Maybe);
        assert_eq!(
            copy.known(&none, &[3000], Some(3000), true, &probe),
            Known::App
        );
        let seen = Fingerprint {
            ports: [3000].into(),
            ..Default::default()
        };
        assert_eq!(copy.known(&seen, &[3000], None, true, &probe), Known::App);
        assert_eq!(copy.known(&seen, &[5555], None, true, &probe), Known::No);
    }

    const SHOP: &str = r"C:\Users\me\Desktop\shop";

    fn snapshot() -> (Vec<Proc>, HashMap<u32, ProcInfo>) {
        // The tree a coding agent left behind with `npm run dev`, as seen on a real machine.
        let rows: &[(u32, u32, &str, &str, u64)] = &[
            (25944, 1, "bash.exe", "bash", 1),
            (
                21328,
                25944,
                "rtk.exe",
                r"C:\Users\me\.local\bin\rtk.exe npm run dev",
                2,
            ),
            (
                23500,
                21328,
                "cmd.exe",
                r#"cmd.exe /d /c ""C:\Program Files\nodejs\npm.cmd" run dev""#,
                3,
            ),
            (
                4108,
                23500,
                "node.exe",
                r#""C:\Program Files\nodejs\node.exe" "C:\Program Files\nodejs\node_modules\npm\bin\npm-cli.js" run dev"#,
                4,
            ),
            (
                12260,
                4108,
                "cmd.exe",
                r"C:\Windows\system32\cmd.exe /d /s /c next dev",
                5,
            ),
            (
                21224,
                12260,
                "node.exe",
                r#""node"   "C:\Users\me\Desktop\shop\node_modules\.bin\\..\next\dist\bin\next" dev"#,
                6,
            ),
            (
                16376,
                21224,
                "node.exe",
                r#""C:\Program Files\nodejs\node.exe" C:\Users\me\Desktop\shop\node_modules\next\dist\server\lib\start-server.js"#,
                7,
            ),
            (
                19860,
                16376,
                "node.exe",
                r#""node" C:\Users\me\Desktop\shop\.next\dev\build\chunks\pool.js 58462"#,
                8,
            ),
            // An editor language server for the same folder: it does not listen.
            (
                9000,
                1,
                "node.exe",
                r"node C:\Users\me\Desktop\shop\node_modules\typescript\lib\tsserver.js",
                9,
            ),
            // Another project's dev server.
            (
                9100,
                1,
                "node.exe",
                r"node C:\Users\me\Desktop\other\node_modules\next\dist\server\lib\start-server.js",
                9,
            ),
        ];
        let procs = rows
            .iter()
            .map(|r| Proc {
                pid: r.0,
                parent: r.1,
                name: r.2.into(),
            })
            .collect();
        // The dev server runs in its app folder, and so does everything around it.
        let info = rows
            .iter()
            .map(|r| {
                let cwd = (r.0 != 9100).then(|| SHOP.to_string());
                let cmd = r.3.to_string();
                (
                    r.0,
                    ProcInfo {
                        cmd,
                        started: r.4,
                        cwd,
                    },
                )
            })
            .collect();
        (procs, info)
    }

    fn run(own: &[u32], others: &[&str]) -> Vec<Copy> {
        let (procs, info) = snapshot();
        let probe = move |pid: u32| info.get(&pid).cloned();
        let others: Vec<String> = others.iter().map(|o| folder_key(Path::new(o))).collect();
        find(
            &procs,
            &folder_key(Path::new(SHOP)),
            &others,
            &own.iter().copied().collect(),
            &[16376, 9000u32, 9100]
                .into_iter()
                .filter(|p| *p != 9000)
                .collect(),
            &probe,
        )
    }

    #[test]
    fn ends_the_dev_server_from_its_topmost_process_in_the_folder() {
        assert_eq!(
            run(&[], &[]),
            vec![Copy {
                root: 21224,
                name: "node.exe".into(),
                pids: vec![19860, 16376, 21224]
            }]
        );
    }

    #[test]
    fn leaves_processes_in_keeprun_jobs_alone() {
        assert!(run(&[16376], &[]).is_empty());
    }

    #[test]
    fn leaves_a_managed_app_in_a_subfolder_alone() {
        assert!(run(&[], &[r"C:\Users\me\Desktop\shop\node_modules"]).is_empty());
    }

    #[test]
    fn finds_a_runtime_started_in_the_folder_with_a_relative_script() {
        // `npm start` runs `node server.js`: only the current folder places it.
        let procs: Vec<Proc> = [
            (10, 1, "claude.exe"),
            (11, 10, "bash.exe"),
            (12, 11, "cmd.exe"),
            (13, 12, "node.exe"),
            // A tool that listens and was started in the folder, but is not a runtime.
            (14, 11, "caddy.exe"),
        ]
        .into_iter()
        .map(|(pid, parent, name)| Proc {
            pid,
            parent,
            name: name.into(),
        })
        .collect();
        let probe = |pid: u32| {
            let cmd = match pid {
                12 => "cmd /d /s /c node server.js",
                13 => "node server.js",
                _ => "x",
            };
            Some(ProcInfo {
                cmd: cmd.into(),
                started: pid as u64,
                cwd: Some(SHOP.into()),
            })
        };
        let found = find(
            &procs,
            &folder_key(Path::new(SHOP)),
            &[],
            &HashSet::new(),
            &[10, 13, 14].into_iter().collect(),
            &probe,
        );
        assert_eq!(
            found,
            vec![Copy {
                root: 13,
                name: "node.exe".into(),
                pids: vec![13]
            }]
        );
    }

    #[test]
    fn signatures_ignore_the_program_quotes_and_numbers() {
        assert_eq!(
            signature(r#""C:\Program Files\nodejs\node.exe" C:\App\server.js"#).as_deref(),
            Some(r"c:\app\server.js")
        );
        assert_eq!(
            signature("node c:/app/server.js 51234").as_deref(),
            Some(r"c:\app\server.js")
        );
        assert_eq!(signature(r#""node.exe""#), None);
    }

    #[test]
    fn a_fingerprint_tells_the_app_from_dev_tools_in_its_folder() {
        let info: HashMap<u32, &str> = HashMap::from([
            (
                1,
                r#""C:\Program Files\nodejs\node.exe" C:\shop\node_modules\next\dist\server\lib\start-server.js"#,
            ),
            (2, r"node C:\shop\node_modules\prisma\build\index.js studio"),
        ]);
        let probe = |pid: u32| {
            info.get(&pid).map(|c| ProcInfo {
                cmd: c.to_string(),
                started: 0,
                cwd: None,
            })
        };
        let mut fp = Fingerprint::default();
        fp.commands.insert(
            signature(r"node c:\shop\node_modules\next\dist\server\lib\start-server.js").unwrap(),
        );
        fp.ports.insert(3000);
        let copy = |pid| Copy {
            root: pid,
            name: "node.exe".into(),
            pids: vec![pid],
        };
        // Same script, another port: Next moved to 3001 because Keeprun's copy holds 3000.
        assert!(fp.matches(&copy(1), &[3001], &probe));
        // Prisma Studio on its own port is not the app.
        assert!(!fp.matches(&copy(2), &[5555], &probe));
        // Whatever holds the app's port is in its way.
        assert!(fp.matches(&copy(2), &[3000], &probe));
    }

    #[test]
    fn folder_matching_ignores_case_and_slashes() {
        let k = folder_key(Path::new(r"\\?\C:\Apps\Shop\"));
        assert_eq!(k, r"c:\apps\shop\");
        assert!(names_folder("node c:/APPS//shop/server.js", &k, &[]));
        assert!(!names_folder(r"node C:\Apps\Shopping\server.js", &k, &[]));
    }
}
