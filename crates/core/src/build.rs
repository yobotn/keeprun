//! Spots an app whose code moved on since its last build, and finds the task that builds it.
//!
//! A build task that ran through Keeprun stamps the commit it built. When the checked-out
//! commit differs later, after a pull from Keeprun or from a terminal, the build is stale and
//! the app needs the task again, then a restart. The commit is read from the `.git` files
//! directly: the agent runs as a service account that may not run Git at all, and only needs
//! to know which commit is checked out.
//!
//! Like migrations, the first look only records the commit: Keeprun cannot know whether the
//! build in the folder came from it. A folder with no build at all, such as a fresh clone, is
//! not recorded: the app was never built. A build made from a terminal leaves the notice standing,
//! so the user can mark the app as built.
//!
//! A development server (`npm run dev`, `next dev`, a watcher) builds as it runs: it is never
//! built, and its build is never behind.

use crate::model::TaskSpec;
use std::path::{Path, PathBuf};

/// Words in a task name that mean something other than building the app for a run: a
/// watcher, a dev server, a clean-up or a check. Such a task is never picked.
const NOT_A_BUILD: &[&str] = &[
    "watch",
    "dev",
    "clean",
    "test",
    "lint",
    "check",
    "analyze",
    "storybook",
    "docs",
    "image",
    "docker",
];

fn words(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
}

/// The command without paths, e.g. "D:\dev\shop\node_modules\.bin\tsc -p ." gives "-p .": a
/// folder named "dev" or "docs" says nothing about what the command does.
fn arguments(command: &str) -> String {
    command
        .split_whitespace()
        .filter(|t| !t.contains('\\') && !t.contains('/'))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a task builds the app, judged by its name and command.
fn builds(t: &TaskSpec) -> bool {
    let args = arguments(&t.command);
    let name_says = words(&t.name).any(|w| w == "build" || w == "compile" || w == "bundle");
    let command_says = words(&args).any(|w| w == "build");
    let other = words(&t.name)
        .chain(words(&args))
        .any(|w| NOT_A_BUILD.contains(&w.as_str()));
    (name_says || command_says) && !other
}

/// Words in a start command that mean a development server or a watcher.
const DEV: &[&str] = &["dev", "develop", "watch", "nodemon", "hmr", "hot"];

/// The script `npm run X`, `pnpm X`, `yarn X` or `bun run X` runs, from package.json in `cwd`.
fn npm_script(cwd: &Path, command: &str) -> Option<String> {
    npm_script_named(cwd, command).map(|(_, body)| body)
}

/// The name and body of the script `npm run X`, `pnpm X`, `yarn X` or `bun run X` runs.
pub fn npm_script_named(cwd: &Path, command: &str) -> Option<(String, String)> {
    // The program may be quoted, as Keeprun saves it: "C:\Program Files\nodejs\npm.cmd" run x
    let (program, rest) = match command.trim_start().strip_prefix('"') {
        Some(r) => r.split_once('"')?,
        None => command
            .trim_start()
            .split_once(' ')
            .unwrap_or((command, "")),
    };
    let mut it = std::iter::once(program)
        .chain(rest.split_whitespace())
        .map(|w| {
            let w = w.trim_end_matches(".cmd").trim_end_matches(".exe");
            w.rsplit(['\\', '/'])
                .next()
                .unwrap_or(w)
                .to_ascii_lowercase()
        });
    let tool = it.next()?;
    if !matches!(tool.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        return None;
    }
    let mut name = it.next()?;
    if name == "run" || name == "run-script" {
        name = it.next()?;
    }
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cwd.join("package.json")).ok()?).ok()?;
    let body = json.get("scripts")?.get(&name)?.as_str()?.to_string();
    Some((name, body))
}

/// Whether the app runs a development server, which builds as it runs: `npm run dev`,
/// `next dev`, `vite`, a watcher. Such an app is never built and never behind.
pub fn dev_server(cwd: &Path, command: &str) -> bool {
    let is_dev = |c: &str| {
        let args = arguments(c);
        words(&args).any(|w| DEV.contains(&w.as_str()))
            || args.split_whitespace().next() == Some("vite")
    };
    is_dev(command) || npm_script(cwd, command).is_some_and(|s| is_dev(&s))
}

/// The saved task that builds the app: one named "build" first, whatever else its command
/// mentions, then the first task whose name or command says it builds. Watchers never end, so
/// they are never picked.
pub fn task(tasks: &[TaskSpec]) -> Option<&TaskSpec> {
    tasks
        .iter()
        .find(|t| {
            t.name.eq_ignore_ascii_case("build")
                && !words(&arguments(&t.command)).any(|w| w == "watch")
        })
        .or_else(|| tasks.iter().find(|t| builds(t)))
}

/// Folders the usual Node tools build into.
const NODE_OUTPUT: &[&str] = &[
    "build",
    "dist",
    "out",
    "lib",
    "public/build",
    ".next",
    ".nuxt",
    ".output",
    ".svelte-kit/output",
    ".vercel/output",
];

/// Whether the app in `cwd` was never built here, such as in a fresh clone: a Node, .NET or
/// Rust project with none of the folders the usual tools build into. Others are not judged.
pub fn never_built(cwd: &Path) -> bool {
    let none = |dirs: &[&str]| !dirs.iter().any(|d| cwd.join(d).is_dir());
    if cwd.join("package.json").is_file() {
        return none(NODE_OUTPUT);
    }
    if cwd.join("Cargo.toml").is_file() {
        // A member of a workspace builds into the folder of the workspace.
        return !cwd
            .ancestors()
            .any(|d| d.join("target").is_dir() && d.join("Cargo.toml").is_file());
    }
    let project = std::fs::read_dir(cwd).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            matches!(
                e.path().extension().and_then(|x| x.to_str()),
                Some("csproj" | "fsproj" | "vbproj")
            )
        })
    });
    project && none(&["bin", "obj", "publish", "out"])
}

/// Whether `command` starts a program of the project that is not there, such as
/// `target\release\app.exe` in a fresh clone: its build makes it.
pub fn output_missing(cwd: &Path, command: &str) -> bool {
    let command = command.trim_start();
    let program = match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next(),
        None => command.split_whitespace().next(),
    }
    .unwrap_or_default();
    let path = cwd.join(program);
    let exists = ["", ".exe", ".cmd", ".bat", ".com"].iter().any(|ext| {
        let mut file = path.clone().into_os_string();
        file.push(ext);
        Path::new(&file).is_file()
    });
    // A variable or a cmd.exe construct is not plainly a file.
    program.contains(['\\', '/'])
        && !program.contains(['%', '(', ')', '&', '|', '<', '>', '=', '^', '!', '*', '?'])
        && path.starts_with(cwd)
        && cwd.is_dir()
        && !exists
}

/// The script in `dir` that `command` starts, itself or through an npm script, when it runs a
/// build: `start.mjs` with `vite build` in it. A guess from its text, for advice only.
pub fn script_that_builds(dir: &Path, command: &str) -> Option<String> {
    const SCRIPTS: &[&str] = &["js", "mjs", "cjs", "ts", "mts", "cmd", "bat", "ps1", "py"];
    const TOOLS: &[&str] = &[
        "vite", "next", "nuxt", "astro", "run", "dotnet", "cargo", "go",
    ];
    let command = npm_script_named(dir, command).map_or(command.to_string(), |(_, body)| body);
    let stem = |w: &str| {
        let path = Path::new(w);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let named = ["js", "mjs", "cmd", "exe"].contains(&ext);
        let name = if named {
            path.file_stem()
        } else {
            path.file_name()
        };
        name.and_then(|n| n.to_str()).unwrap_or("").to_string()
    };
    command.split_whitespace().find_map(|w| {
        let file = Path::new(w.trim_matches('"'));
        let ext = file.extension()?.to_str()?.to_ascii_lowercase();
        if file.is_absolute() || !SCRIPTS.contains(&ext.as_str()) {
            return None;
        }
        let text = std::fs::read_to_string(dir.join(file)).ok()?;
        let builds = text
            .lines()
            .map(str::trim_start)
            .filter(|l| {
                let l = l.to_ascii_lowercase();
                !["//", "#", "rem ", "::", "*", "/*"]
                    .iter()
                    .any(|c| l.starts_with(c))
            })
            .any(|l| {
                let words: Vec<&str> = l
                    .split(|c: char| c.is_whitespace() || "'\"`,()[]".contains(c))
                    .filter(|w| !w.is_empty())
                    .collect();
                words.windows(2).any(|p| {
                    (p[1] == "build" && TOOLS.contains(&stem(p[0]).as_str()))
                        || (p[1] == "publish" && stem(p[0]) == "dotnet")
                })
            });
        builds.then(|| file.display().to_string())
    })
}

/// Whether the project builds a program Windows locks while it runs, so the app has to stop for
/// its build: .NET, Rust and Go.
pub fn locks_output(cwd: &Path) -> bool {
    ["Cargo.toml", "go.mod"]
        .iter()
        .any(|f| cwd.join(f).is_file())
        || std::fs::read_dir(cwd).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                matches!(
                    e.path().extension().and_then(|x| x.to_str()),
                    Some("csproj" | "fsproj" | "vbproj" | "sln" | "slnx")
                )
            })
        })
}

/// Whether an install command fills a Python virtual environment that is not there yet.
pub fn venv_missing(cwd: &Path, command: &str) -> bool {
    // As a folder with the environment's programs in it: `-m venv` names a module.
    let parts: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || matches!(c, '\\' | '/' | '"' | '(' | ')'))
        .collect();
    [".venv", "venv"].iter().any(|v| {
        parts
            .windows(2)
            .any(|w| w[0] == *v && w[1].eq_ignore_ascii_case("scripts"))
            && !cwd.join(v).is_dir()
    })
}

/// Whether the packages of a Node project were never installed: no node_modules in `cwd`, or
/// above it in the same repository, where a workspace keeps them.
pub fn packages_missing(cwd: &Path) -> bool {
    crate::detect::package_json(cwd).is_some_and(|p| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|k| p[*k].as_object().is_some_and(|m| !m.is_empty()))
    }) && {
        let top = repo(cwd).map_or_else(|| cwd.to_path_buf(), |(top, _)| top);
        !cwd.ancestors()
            .take_while(|d| d.starts_with(&top))
            .any(|d| d.join("node_modules").is_dir() || d.join(".pnp.cjs").is_file())
    }
}

/// The `.git` folder of the repository that holds `dir`: in `dir` or a parent below the drive
/// root. A `.git` file (a worktree or submodule) points at the folder. The agent reads these
/// files as LocalSystem, so a `.git` at a drive root, where any local user can create one, is
/// ignored, and pointers to network or device paths are refused.
fn git_dir(dir: &Path) -> Option<PathBuf> {
    for d in dir.ancestors() {
        if d.parent().is_none() {
            break;
        }
        let dot = d.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let target = text.trim().strip_prefix("gitdir:")?.trim();
            return local_path(d, target);
        }
    }
    None
}

/// `target` resolved against `base`, unless it names a network share or a device path
/// (`\\server\share`, `\\?\`, `//host`), which the agent must never open for a repository.
fn local_path(base: &Path, target: &str) -> Option<PathBuf> {
    if target.starts_with("\\\\") || target.starts_with("//") {
        return None;
    }
    let target = Path::new(target);
    Some(if target.is_absolute() {
        target.to_path_buf()
    } else {
        base.join(target)
    })
}

/// The top folder of the repository that holds `dir`, and its `.git` folder. None outside a
/// repository. Reads the folders only: no Git needed.
pub fn repo(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let git = git_dir(dir)?;
    let top = dir
        .ancestors()
        .find(|d| d.join(".git").exists())?
        .to_path_buf();
    Some((top, git))
}

/// The folder that holds the shared refs of a worktree: its `commondir`, or the dir itself.
fn common_dir(git: &Path) -> Option<PathBuf> {
    match std::fs::read_to_string(git.join("commondir")) {
        Ok(t) => local_path(git, t.trim()),
        Err(_) => Some(git.to_path_buf()),
    }
}

/// Whether `reference` is a ref name Git could have written: `refs/...` or `HEAD`, with no
/// `..`, no drive or stream colon and no leading separator.
fn safe_ref(reference: &str) -> bool {
    !reference.is_empty()
        && !reference.contains("..")
        && !reference.contains(':')
        && !reference.starts_with(['/', '\\'])
}

/// How many `ref:` links to follow, as Git does (SYMREF_MAXDEPTH).
const MAX_REF_DEPTH: usize = 5;

/// The commit a ref points at, from its loose file or `packed-refs`.
fn resolve(common: &Path, reference: &str) -> Option<String> {
    let mut reference = reference.to_string();
    for _ in 0..=MAX_REF_DEPTH {
        if !safe_ref(&reference) {
            return None;
        }
        if let Ok(t) = std::fs::read_to_string(common.join(&reference)) {
            let t = t.trim();
            if let Some(next) = t.strip_prefix("ref:") {
                reference = next.trim().to_string();
                continue;
            }
            if is_hash(t) {
                return Some(t.to_string());
            }
        }
        let packed = std::fs::read_to_string(common.join("packed-refs")).ok()?;
        return packed.lines().find_map(|l| {
            let (hash, name) = l.split_once(' ')?;
            (name.trim() == reference && is_hash(hash)).then(|| hash.to_string())
        });
    }
    None
}

fn is_hash(s: &str) -> bool {
    s.len() >= 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The commit checked out in the repository that holds `dir`. None outside a repository, or
/// on a branch with no commit yet. Reads the `.git` files only: no Git needed, nothing written.
pub fn head(dir: &Path) -> Option<String> {
    let git = git_dir(dir)?;
    let text = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let text = text.trim();
    match text.strip_prefix("ref:") {
        Some(reference) => resolve(&common_dir(&git)?, reference.trim()),
        None => is_hash(text).then(|| text.to_string()),
    }
}

/// The first 7 characters, as Git shows a commit.
pub fn short(hash: &str) -> &str {
    hash.get(..7).unwrap_or(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str, command: &str) -> TaskSpec {
        TaskSpec {
            name: name.into(),
            command: command.into(),
            about: None,
        }
    }

    #[test]
    fn a_start_script_that_builds_is_found() {
        let dir = std::env::temp_dir().join(format!("keeprun-script-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        file(
            "package.json",
            r#"{"scripts":{"start":"node --x start.mjs"}}"#,
        );
        file(
            "start.mjs",
            "// npm start\nspawn(node, ['node_modules/vite/bin/vite.js', 'build'], {});",
        );
        file(
            "start.cmd",
            "@echo off\r\ncall npm run build\r\nnode server.js",
        );
        file(
            "server.js",
            "// run `npm run build` first\nimport('./build/handler.js'); serve('build');",
        );
        let found = |c: &str| script_that_builds(&dir, c);
        assert_eq!(found("npm run start").as_deref(), Some("start.mjs"));
        assert_eq!(found("start.cmd").as_deref(), Some("start.cmd"));
        assert_eq!(found("node server.js"), None);
        assert_eq!(found("node gone.js"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_the_build_makes_says_whether_it_ran() {
        let root = std::env::temp_dir().join(format!("keeprun-output-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cwd = root.join("svc");
        // The folder above has a "target" of something else.
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("Cargo.toml"), "").unwrap();
        assert!(never_built(&cwd));
        let run = r"target\release\svc --port 1";
        assert!(output_missing(&cwd, run));
        assert!(output_missing(&cwd, r#""bin/my app.exe" x"#));
        for not_judged in [
            "node server.js",
            "start.cmd",
            r"%TOOLS%\svc.exe",
            r"C:\no-such-folder\svc.exe",
            "",
        ] {
            assert!(!output_missing(&cwd, not_judged), "{not_judged}");
        }
        std::fs::create_dir_all(cwd.join(r"target\release")).unwrap();
        std::fs::write(cwd.join(r"target\release\svc.exe"), "").unwrap();
        assert!(!output_missing(&cwd, run) && !never_built(&cwd));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn picks_the_build_task() {
        let tasks = [
            t("build:watch", "npm run build -- --watch"),
            t("compile", "tsc -p ."),
            t("build", "npm run build"),
        ];
        assert_eq!(task(&tasks).unwrap().name, "build");
        let tasks = [t("test", "npm test"), t("bundle", "npm run build:prod")];
        assert_eq!(task(&tasks).unwrap().name, "bundle");
        let tasks = [t("dev", "npm run build:dev"), t("docs:build", "typedoc")];
        assert!(task(&tasks).is_none());
        let tasks = [t("publish", "dotnet build -c Release")];
        assert_eq!(task(&tasks).unwrap().name, "publish");
        // Named "build", it is the build, also when the command mentions a check.
        let tasks = [t("build", "docker build . && npm test")];
        assert_eq!(task(&tasks).unwrap().name, "build");
        assert!(task(&[t("build", "tsc --watch")]).is_none());
        // A folder named dev or docs in a tool path does not count.
        let tasks = [t(
            "build",
            "D:\\dev\\docs-site\\node_modules\\.bin\\next build",
        )];
        assert_eq!(task(&tasks).unwrap().name, "build");
    }

    #[test]
    fn spots_development_servers() {
        let dir = std::env::temp_dir().join(format!("keeprun-dev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{ "scripts": { "start": "next start -p 3000", "dev": "next dev", "serve": "vite" } }"#,
        )
        .unwrap();
        assert!(dev_server(&dir, "npm run dev"));
        assert!(dev_server(&dir, "pnpm serve"));
        assert!(dev_server(&dir, "npx nodemon server.js"));
        assert!(!dev_server(&dir, "npm start"));
        assert!(!dev_server(&dir, "npm.cmd run start"));
        // Keeprun saves the program quoted when its path has spaces.
        let npm = r#""C:\Program Files\nodejs\npm.cmd""#;
        assert!(dev_server(&dir, &format!("{npm} run serve")));
        assert!(!dev_server(&dir, &format!("{npm} run start")));
        assert_eq!(
            npm_script_named(&dir, &format!("{npm} run start")),
            Some(("start".into(), "next start -p 3000".into()))
        );
        assert!(!dev_server(&dir, "node .next\\standalone\\server.js"));
        assert!(!dev_server(&dir, "C:\\dev\\tools\\node.exe server.js"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_head_from_loose_and_packed_refs() {
        let dir = std::env::temp_dir().join(format!("keeprun-build-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let git = dir.join("app/.git");
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        std::fs::write(git.join("refs/heads/main"), format!("{a}\n")).unwrap();
        assert_eq!(head(&dir.join("app")).as_deref(), Some(a.as_str()));
        // A subfolder of the repository, as an app folder in a monorepo.
        std::fs::create_dir_all(dir.join("app/packages/web")).unwrap();
        assert_eq!(
            head(&dir.join("app/packages/web")).as_deref(),
            Some(a.as_str())
        );
        // Packed after `git gc`: the loose file is gone.
        std::fs::remove_file(git.join("refs/heads/main")).unwrap();
        std::fs::write(
            git.join("packed-refs"),
            format!("# pack-refs with: peeled fully-peeled sorted\n{b} refs/heads/main\n"),
        )
        .unwrap();
        assert_eq!(head(&dir.join("app")).as_deref(), Some(b.as_str()));
        // Detached.
        std::fs::write(git.join("HEAD"), format!("{a}\n")).unwrap();
        assert_eq!(head(&dir.join("app")).as_deref(), Some(a.as_str()));
        // No repository.
        assert_eq!(head(&dir), None);
        assert_eq!(short(&a), "aaaaaaa");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_ref_loops_and_network_git_dirs() {
        let dir = std::env::temp_dir().join(format!("keeprun-build-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let git = dir.join("app/.git");
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        // A ref that points at itself: Git stops after 5 links, and so does the agent.
        std::fs::write(git.join("HEAD"), "ref: refs/heads/x\n").unwrap();
        std::fs::write(git.join("refs/heads/x"), "ref: refs/heads/x\n").unwrap();
        assert_eq!(head(&dir.join("app")), None);
        // A ref that climbs out of the repository.
        std::fs::write(git.join("HEAD"), "ref: ../../outside\n").unwrap();
        assert_eq!(head(&dir.join("app")), None);
        // A worktree file or commondir naming a network share is never opened.
        let wt = dir.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: \\\\server\\share\\repo\n").unwrap();
        assert_eq!(git_dir(&wt), None);
        std::fs::write(git.join("commondir"), "\\\\server\\share\n").unwrap();
        assert_eq!(common_dir(&git), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
