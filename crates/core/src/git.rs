//! Git state of an app folder, and pulling it. The desktop app and the CLI run this as the
//! signed-in user, with their credentials. The agent runs it for automatic updates only, in a
//! process of its own with the rights of the app: see its `pull` module.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How the branch compares with its remote, from the remote-tracking refs of the last fetch.
#[derive(Serialize, Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Sync {
    /// Same commit as the upstream branch.
    #[default]
    InSync,
    /// The upstream has commits to pull.
    Behind,
    /// Local commits not pushed.
    Ahead,
    /// Both: a pull cannot fast-forward.
    Diverged,
    /// Nothing to pull or push, and every commit is already in the remote's default branch.
    Merged,
    /// The upstream branch was deleted on the remote, often after its pull request merged.
    Gone,
    /// The branch tracks no remote branch.
    NoUpstream,
    /// The repository has no remote.
    NoRemote,
    Detached,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct GitStatus {
    /// None on a detached HEAD.
    pub branch: Option<String>,
    /// Tracked remote branch, e.g. "origin/main".
    pub upstream: Option<String>,
    /// Commits not pushed and not pulled, as of the last fetch.
    pub ahead: u32,
    pub behind: u32,
    /// Changed, added, deleted and untracked files.
    pub changed: u32,
    pub commit: Option<Commit>,
    pub sync: Sync,
    /// The remote's default branch, e.g. "origin/main". None when unknown.
    pub default_branch: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    pub author: String,
    /// Unix time in milliseconds.
    pub time: u64,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Pulled {
    /// New commits on this branch.
    pub commits: u32,
    /// A file that lists dependencies changed, so they need installing.
    pub dependencies: bool,
    /// A migration was added or changed, so the database may need migrating.
    pub migrations: bool,
    pub status: GitStatus,
}

/// Settings no repository can turn on for the Git that Keeprun runs. A repository's own
/// config can name a program for `core.fsmonitor`, which `git status` runs, and hooks run on
/// pull and clone. In a folder another user can write, either would run their program as
/// the user who opened Keeprun. Ext transports run a command too.
pub const SAFE_CONFIG: [&str; 6] = [
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=NUL",
    "-c",
    "protocol.ext.allow=never",
];

/// Run git in `cwd`. `interactive` lets Git ask for credentials, for a pull the user clicked.
fn git(cwd: &Path, args: &[&str], interactive: bool, timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(SAFE_CONFIG)
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("LC_ALL", "C")
        // Reading the state must not write in the repository: no index refresh by `status`.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !interactive {
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "no-git".to_string()
        } else {
            format!("Cannot run git: {e}")
        }
    })?;
    // Read both pipes on threads so a chatty git never blocks on a full pipe.
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "git {} did not finish in {} seconds.",
                args[0],
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    if status.success() {
        Ok(out)
    } else {
        let msg = err.trim();
        Err(if msg.is_empty() {
            out.trim().to_string()
        } else {
            msg.to_string()
        })
    }
}

const QUICK: Duration = Duration::from_secs(10);
const NETWORK: Duration = Duration::from_secs(120);
/// A background fetch: short, since nobody is waiting on it and it must never pile up.
const FETCH: Duration = Duration::from_secs(45);

fn parse_status(text: &str) -> GitStatus {
    let mut s = GitStatus::default();
    let mut counted = false;
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            s.branch = (head != "(detached)").then(|| head.to_string());
        } else if let Some(up) = line.strip_prefix("# branch.upstream ") {
            s.upstream = Some(up.to_string());
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            counted = true;
            for part in ab.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    s.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    s.behind = n.parse().unwrap_or(0);
                }
            }
        } else if !line.starts_with('#') && !line.is_empty() {
            s.changed += 1;
        }
    }
    s.sync = match (&s.branch, &s.upstream) {
        (None, _) => Sync::Detached,
        (Some(_), None) => Sync::NoUpstream,
        // Git leaves out the counts when the upstream ref no longer exists.
        (Some(_), Some(_)) if !counted => Sync::Gone,
        _ => match (s.ahead, s.behind) {
            (0, 0) => Sync::InSync,
            (_, 0) => Sync::Ahead,
            (0, _) => Sync::Behind,
            _ => Sync::Diverged,
        },
    };
    s
}

/// The remote's default branch as a remote-tracking ref, e.g. "origin/main": what
/// `<remote>/HEAD` points to, else `<remote>/main` or `<remote>/master` when it exists.
fn default_branch(cwd: &Path, remote: &str) -> Option<String> {
    let head = format!("refs/remotes/{remote}/HEAD");
    if let Ok(r) = git(
        cwd,
        &["symbolic-ref", "--quiet", "--short", &head],
        false,
        QUICK,
    ) {
        let r = r.trim();
        if !r.is_empty() {
            return Some(r.to_string());
        }
    }
    ["main", "master"].iter().find_map(|b| {
        let r = format!("refs/remotes/{remote}/{b}");
        git(cwd, &["rev-parse", "--verify", "--quiet", &r], false, QUICK)
            .ok()
            .map(|_| format!("{remote}/{b}"))
    })
}

/// Fill in the remote, the default branch and whether the branch is merged into it.
fn compare_with_remote(cwd: &Path, s: &mut GitStatus) {
    let remotes = git(cwd, &["remote"], false, QUICK).unwrap_or_default();
    let remotes: Vec<&str> = remotes
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .collect();
    // The upstream's remote, else origin, else the only one.
    let remote = s
        .upstream
        .as_deref()
        .and_then(|u| remotes.iter().find(|r| u.starts_with(&format!("{r}/"))))
        .or_else(|| remotes.iter().find(|r| **r == "origin"))
        .or(remotes.first())
        .copied();
    let Some(remote) = remote else {
        if s.sync == Sync::NoUpstream {
            s.sync = Sync::NoRemote;
        }
        return;
    };
    s.default_branch = default_branch(cwd, remote);
    let (Some(branch), Some(default)) = (&s.branch, &s.default_branch) else {
        return;
    };
    // The default branch itself is never "merged into" itself.
    let tracks_default = s.upstream.as_ref() == Some(default)
        || default.strip_prefix(&format!("{remote}/")) == Some(branch.as_str());
    let settled = matches!(s.sync, Sync::InSync | Sync::Gone | Sync::NoUpstream);
    if !tracks_default
        && settled
        && git(
            cwd,
            &["merge-base", "--is-ancestor", "HEAD", default],
            false,
            QUICK,
        )
        .is_ok()
    {
        s.sync = Sync::Merged;
    }
}

fn parse_commit(text: &str) -> Option<Commit> {
    let mut f = text.trim_end_matches(['\r', '\n']).split('\u{1f}');
    let hash = f.next()?.to_string();
    let subject = f.next()?.to_string();
    let author = f.next()?.to_string();
    let time = f.next()?.trim().parse::<u64>().ok()? * 1000;
    (!hash.is_empty()).then_some(Commit {
        hash,
        subject,
        author,
        time,
    })
}

/// Git state of the folder, without network access. Fails when it is not in a Git repository
/// or Git is not installed ("no-git").
pub fn status(cwd: &Path) -> Result<GitStatus, String> {
    let text = git(cwd, &["status", "--porcelain=v2", "--branch"], false, QUICK)?;
    let mut s = parse_status(&text);
    compare_with_remote(cwd, &mut s);
    s.commit = git(
        cwd,
        &["log", "-1", "--format=%h%x1f%s%x1f%an%x1f%ct"],
        false,
        QUICK,
    )
    .ok()
    .and_then(|t| parse_commit(&t));
    Ok(s)
}

/// Files whose change means dependencies need installing.
fn lists_dependencies(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    matches!(
        name.as_str(),
        "package.json"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "requirements.txt"
            | "pyproject.toml"
            | "poetry.lock"
            | "uv.lock"
            | "pipfile.lock"
            | "packages.lock.json"
            | "directory.packages.props"
    ) || name.ends_with(".csproj")
        || (name.starts_with("requirements") && name.ends_with(".txt"))
}

/// Fetch without asking for credentials, then return the state. Only updates remote-tracking
/// refs, never the working tree. `--prune` drops refs of branches deleted on the remote, so a
/// merged and deleted branch shows as gone, not as in sync with a stale ref.
pub fn fetch(cwd: &Path) -> Result<GitStatus, String> {
    git(
        cwd,
        &["fetch", "--quiet", "--no-tags", "--prune"],
        false,
        FETCH,
    )?;
    status(cwd)
}

/// Fast-forward the branch to its upstream. Never merges or rebases: diverged branches and
/// local changes in the way are reported, and nothing changes. `interactive` lets Git ask for
/// credentials.
pub fn pull(cwd: &Path, interactive: bool) -> Result<Pulled, String> {
    pull_since(cwd, None, interactive)
}

/// `pull`, with `dependencies` and `migrations` told from what changed since the commit
/// `since`, the last one the app was updated to, and not only by this pull.
pub fn pull_since(cwd: &Path, since: Option<&str>, interactive: bool) -> Result<Pulled, String> {
    let before = git(cwd, &["rev-parse", "HEAD"], false, QUICK)?;
    // A repository on this computer only has nowhere to pull from: its commits are all there is.
    let remote = !git(cwd, &["remote"], false, QUICK)?.trim().is_empty();
    let pull = if remote {
        git
    } else {
        |_: &Path, _: &[&str], _, _| Ok(String::new())
    };
    pull(
        cwd,
        &["pull", "--ff-only", "--no-rebase", "--quiet", "--prune"],
        interactive,
        NETWORK,
    )
    .map_err(|e| {
        // Killed at the time limit: most often Git waited for a sign-in nobody saw.
        if e.contains("did not finish in") {
            format!(
                "{e} Git may have been waiting for a sign-in. Run git pull once in a terminal \
                 in this folder to sign in, then update again."
            )
        } else {
            e
        }
    })?;
    let after = git(cwd, &["rev-parse", "HEAD"], false, QUICK)?;
    let (before, after) = (before.trim(), after.trim());
    let commits = if before == after {
        0
    } else {
        let range = format!("{before}..{after}");
        git(cwd, &["rev-list", "--count", &range], false, QUICK)?
            .trim()
            .parse()
            .unwrap_or(0)
    };
    let base = since.unwrap_or(before);
    let (dependencies, migrations) = if base == after {
        (false, false)
    } else {
        // Paths relative to the app folder's repository root.
        match git(cwd, &["diff", "--name-only", base, after], false, QUICK) {
            Ok(files) => (
                files.lines().any(lists_dependencies),
                files.lines().any(crate::migrate::is_migration_path),
            ),
            // The commit is gone, e.g. after a rebase and a cleanup: assume the most.
            Err(_) if since.is_some() => (true, true),
            Err(e) => return Err(e),
        }
    };
    Ok(Pulled {
        commits,
        dependencies,
        migrations,
        status: status(cwd)?,
    })
}

/// Files that tools rewrite by themselves: npm rewrites the lockfile on install, and editors
/// and TypeScript tools rewrite tsconfig.json. A change to them is rarely a person's work.
const TOOL_FILES: &[&str] = &["package-lock.json", "tsconfig.json"];

/// Git's message when local changes stop a pull. Git runs with `LC_ALL=C`, so it is English.
const OVERWRITE: &str = "Your local changes to the following files would be overwritten";

/// A pull Git refused because of local changes, and what is changed.
#[derive(Serialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Blocked {
    /// Tracked files with local changes, relative to the repository root.
    pub files: Vec<String>,
    /// Every change is to a file tools rewrite, in the working tree only, so discarding them
    /// is safe to offer. False when a person edited or staged anything: they decide.
    pub tools_only: bool,
}

/// One tracked file with local changes, from `git status --porcelain -z`.
#[derive(Debug, PartialEq)]
struct Change {
    path: String,
    /// The index column: ' ' when nothing is staged.
    staged: char,
    /// The working tree column.
    worktree: char,
}

/// Untracked and ignored files are left out: a checkout never touches them, and they are not
/// what stops this pull.
fn parse_porcelain(text: &str) -> Vec<Change> {
    let mut out = vec![];
    let mut entries = text.split('\0');
    while let Some(e) = entries.next() {
        let mut chars = e.chars();
        let (Some(x), Some(y)) = (chars.next(), chars.next()) else {
            continue;
        };
        let Some(path) = e.get(3..).filter(|p| !p.is_empty()) else {
            continue;
        };
        // A rename or copy is followed by its old path.
        if matches!(x, 'R' | 'C') {
            entries.next();
        }
        if (x, y) == ('?', '?') || (x, y) == ('!', '!') {
            continue;
        }
        out.push(Change {
            path: path.to_string(),
            staged: x,
            worktree: y,
        });
    }
    out
}

fn is_tool_change(c: &Change) -> bool {
    let name = c.path.rsplit('/').next().unwrap_or(&c.path);
    TOOL_FILES.contains(&name) && c.staged == ' ' && matches!(c.worktree, 'M' | 'D')
}

fn classify(changes: &[Change]) -> Blocked {
    Blocked {
        files: changes.iter().map(|c| c.path.clone()).collect(),
        tools_only: !changes.is_empty() && changes.iter().all(is_tool_change),
    }
}

/// The local changes of the repository that holds `cwd`.
pub fn local_changes(cwd: &Path) -> Result<Blocked, String> {
    let text = git(cwd, &["status", "--porcelain", "-z"], false, QUICK)?;
    Ok(classify(&parse_porcelain(&text)))
}

/// The files of `cwd` that Git tracks and that match `patterns`, relative to `cwd`.
pub fn tracked(cwd: &Path, patterns: &[&str]) -> Result<Vec<String>, String> {
    let mut args = vec!["ls-files", "-z", "--"];
    args.extend(patterns);
    let text = git(cwd, &args, false, QUICK)?;
    Ok(text
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(str::to_string)
        .collect())
}

/// When `error` is Git refusing a pull because of local changes, the changes.
pub fn blocked_pull(cwd: &Path, error: &str) -> Option<Blocked> {
    if !error.contains(OVERWRITE) {
        return None;
    }
    local_changes(cwd).ok().filter(|b| !b.files.is_empty())
}

/// Why a pull failed, with what to do when local changes stopped it.
pub fn explain_pull(cwd: &Path, error: &str) -> String {
    match blocked_pull(cwd, error) {
        Some(b) => format!(
            "Git did not pull in {}: the pull would overwrite changes made to these files on this computer: {}. {}",
            cwd.display(),
            b.files.join(", "),
            if b.tools_only {
                format!(
                    "Only npm and TypeScript tools rewrite these files by themselves. Discard their changes with git checkout -- {}, then update again.",
                    b.files.join(" ")
                )
            } else {
                "Commit, stash or undo the changes, then update again.".to_string()
            }
        ),
        None => format!("git pull in {}: {error}", cwd.display()),
    }
}

/// The address the checked-out branch is pulled from.
pub fn remote_url(cwd: &Path) -> Option<String> {
    let ask = |args: &[&str]| {
        git(cwd, args, false, QUICK)
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    };
    let remote = ask(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .and_then(|b| ask(&["config", "--get", &format!("branch.{b}.remote")]))
        .unwrap_or_else(|| "origin".into());
    ask(&["remote", "get-url", "--", &remote])
}

/// Discard the local changes of files tools rewrite, with `git checkout -- <files>`, so a pull
/// they stopped can go on. The changes are read again here, not taken from the caller: when
/// any other file is changed, or one of these is staged, nothing is discarded. Returns the
/// files it reset.
pub fn discard_tool_changes(cwd: &Path) -> Result<Vec<String>, String> {
    let b = local_changes(cwd)?;
    if b.files.is_empty() {
        return Ok(vec![]);
    }
    if !b.tools_only {
        return Err(format!(
            "Other files changed too, so nothing was discarded: {}. Decide what to keep, then update.",
            b.files.join(", ")
        ));
    }
    // Porcelain paths are relative to the repository root, pathspecs to the folder Git runs in.
    let top = git(cwd, &["rev-parse", "--show-toplevel"], false, QUICK)?;
    let mut args = vec!["checkout", "--"];
    args.extend(b.files.iter().map(String::as_str));
    git(Path::new(top.trim()), &args, false, QUICK)?;
    Ok(b.files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_branch_upstream_and_changes() {
        let s = parse_status(
            "# branch.oid 1234\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +2 -3\n\
             1 .M N... 100644 100644 100644 a b src/app.ts\n? notes.txt\n",
        );
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.upstream.as_deref(), Some("origin/main"));
        assert_eq!((s.ahead, s.behind, s.changed), (2, 3, 2));
        let d = parse_status("# branch.oid 1234\n# branch.head (detached)\n");
        assert_eq!((d.branch, d.upstream, d.changed), (None, None, 0));
        assert_eq!(d.sync, Sync::Detached);
        let gone = parse_status("# branch.head feature\n# branch.upstream origin/feature\n");
        assert_eq!(gone.sync, Sync::Gone);
    }

    /// A remote with a default branch, and a clone of it.
    struct Repos {
        root: std::path::PathBuf,
        origin: std::path::PathBuf,
        clone: std::path::PathBuf,
    }

    impl Repos {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("keeprun-sync-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let (origin, clone) = (root.join("origin"), root.join("clone"));
            std::fs::create_dir_all(&origin).unwrap();
            let r = Repos {
                root,
                origin,
                clone,
            };
            r.run(&r.origin, &["init", "-q", "-b", "main"]);
            r.identify(&r.origin);
            r.commit(&r.origin, "first");
            r.run(
                &r.root,
                &["clone", "-q", r.origin.to_str().unwrap(), "clone"],
            );
            r.identify(&r.clone);
            r
        }

        /// Commits and merges need an identity; CI runners have no global one.
        fn identify(&self, dir: &Path) {
            self.run(dir, &["config", "user.email", "t@example.com"]);
            self.run(dir, &["config", "user.name", "T"]);
        }

        fn run(&self, dir: &Path, args: &[&str]) -> String {
            git(dir, args, false, QUICK).unwrap()
        }

        fn commit(&self, dir: &Path, name: &str) {
            std::fs::write(dir.join(name), name).unwrap();
            self.run(dir, &["add", "."]);
            self.run(dir, &["commit", "-q", "-m", name]);
        }

        fn sync(&self) -> Sync {
            fetch(&self.clone).unwrap().sync
        }
    }

    impl Drop for Repos {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn sync_states_come_from_real_comparisons() {
        let r = Repos::new("states");
        let s = fetch(&r.clone).unwrap();
        assert_eq!(s.sync, Sync::InSync);
        assert_eq!(s.default_branch.as_deref(), Some("origin/main"));

        r.commit(&r.origin, "remote");
        assert_eq!(r.sync(), Sync::Behind);
        r.run(&r.clone, &["pull", "-q", "--ff-only"]);
        assert_eq!(r.sync(), Sync::InSync);

        r.commit(&r.clone, "local");
        assert_eq!(r.sync(), Sync::Ahead);
        r.commit(&r.origin, "remote2");
        let s = fetch(&r.clone).unwrap();
        assert_eq!((s.sync, s.ahead, s.behind), (Sync::Diverged, 1, 1));

        r.run(&r.clone, &["checkout", "-q", "--detach"]);
        assert_eq!(r.sync(), Sync::Detached);
    }

    /// The real case: a feature branch equal to its remote branch, already merged into main.
    #[test]
    fn a_merged_branch_says_merged_and_a_deleted_one_gone() {
        let r = Repos::new("merged");
        r.run(&r.clone, &["checkout", "-q", "-b", "feature"]);
        r.commit(&r.clone, "feature");
        r.run(&r.clone, &["push", "-q", "-u", "origin", "feature"]);
        assert_eq!(r.sync(), Sync::InSync);

        r.run(
            &r.origin,
            &["merge", "-q", "--no-ff", "-m", "Merge", "feature"],
        );
        assert_eq!(r.sync(), Sync::Merged);

        // Deleted on the remote after the merge: the prune drops the stale ref.
        r.run(&r.origin, &["branch", "-q", "-D", "feature"]);
        let s = fetch(&r.clone).unwrap();
        assert_eq!(s.upstream.as_deref(), Some("origin/feature"));
        assert_eq!(s.sync, Sync::Merged);

        // Deleted without being merged, e.g. after a squash merge or a closed pull request.
        r.run(&r.clone, &["checkout", "-q", "-b", "other"]);
        r.commit(&r.clone, "other");
        r.run(&r.clone, &["push", "-q", "-u", "origin", "other"]);
        assert_eq!(r.sync(), Sync::InSync);
        r.run(&r.origin, &["branch", "-q", "-D", "other"]);
        assert_eq!(r.sync(), Sync::Gone);
    }

    #[test]
    fn no_upstream_and_no_remote_are_states() {
        let r = Repos::new("upstream");
        r.run(&r.clone, &["checkout", "-q", "-b", "local-only"]);
        r.commit(&r.clone, "x");
        assert_eq!(status(&r.clone).unwrap().sync, Sync::NoUpstream);

        r.run(&r.clone, &["remote", "remove", "origin"]);
        let s = status(&r.clone).unwrap();
        assert_eq!((s.sync, s.default_branch), (Sync::NoRemote, None));
    }

    #[test]
    fn reads_the_last_commit() {
        let c = parse_commit("ab12cd3\u{1f}Fix login\u{1f}Dana\u{1f}1700000000\n").unwrap();
        assert_eq!(c.hash, "ab12cd3");
        assert_eq!(c.subject, "Fix login");
        assert_eq!(c.time, 1_700_000_000_000);
        assert!(parse_commit("").is_none());
    }

    #[test]
    fn spots_dependency_files() {
        assert!(lists_dependencies("package-lock.json"));
        assert!(lists_dependencies("apps/web/pnpm-lock.yaml"));
        assert!(lists_dependencies("api/Api.csproj"));
        assert!(lists_dependencies("requirements-dev.txt"));
        assert!(!lists_dependencies("src/package.ts"));
        assert!(!lists_dependencies("README.md"));
    }

    /// A real repository: a clone is behind until it pulls, and a lockfile change is spotted.
    #[test]
    fn a_repository_without_a_remote_has_nothing_to_pull() {
        let r = Repos::new("no-remote");
        r.run(&r.clone, &["remote", "remove", "origin"]);
        let p = pull(&r.clone, false).unwrap();
        assert_eq!((p.commits, p.dependencies), (0, false));
    }

    #[test]
    fn pulls_a_fast_forward() {
        let root = std::env::temp_dir().join(format!("keeprun-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (origin, clone) = (root.join("origin"), root.join("clone"));
        std::fs::create_dir_all(&origin).unwrap();
        let run = |dir: &Path, args: &[&str]| git(dir, args, false, QUICK).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        run(&origin, &["config", "user.email", "t@example.com"]);
        run(&origin, &["config", "user.name", "T"]);
        std::fs::write(origin.join("server.js"), "1").unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-q", "-m", "First"]);
        run(&root, &["clone", "-q", origin.to_str().unwrap(), "clone"]);

        let s = status(&clone).unwrap();
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert_eq!(s.upstream.as_deref(), Some("origin/main"));
        assert_eq!(s.commit.as_ref().unwrap().subject, "First");

        std::fs::write(origin.join("package-lock.json"), "{}").unwrap();
        std::fs::create_dir_all(origin.join("prisma/migrations/2_add")).unwrap();
        std::fs::write(origin.join("prisma/migrations/2_add/migration.sql"), "").unwrap();
        run(&origin, &["add", "."]);
        run(&origin, &["commit", "-q", "-m", "Lock"]);
        let fetched = fetch(&clone).unwrap();
        assert_eq!(fetched.behind, 1);

        let p = pull(&clone, false).unwrap();
        assert_eq!((p.commits, p.dependencies, p.status.behind), (1, true, 0));
        assert!(p.migrations);
        let again = pull(&clone, false).unwrap();
        assert_eq!((again.commits, again.dependencies), (0, false));

        assert!(status(&root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_porcelain_changes() {
        let c = parse_porcelain(
            " M package-lock.json\0M  web/tsconfig.json\0?? notes.txt\0R  new.js\0old.js\0 D src/a.ts\0",
        );
        let paths: Vec<_> = c.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "package-lock.json",
                "web/tsconfig.json",
                "new.js",
                "src/a.ts"
            ]
        );
        assert!(is_tool_change(&c[0]));
        // Staged: a person did that.
        assert!(!is_tool_change(&c[1]));
        assert!(!classify(&c).tools_only);
        assert!(classify(&c[..1]).tools_only);
        assert!(!classify(&[]).tools_only);
    }

    /// A remote commit that touches `files`, and the same files changed in the clone.
    fn refused_pull(name: &str, files: &[&str]) -> (Repos, String) {
        let r = Repos::new(name);
        for f in files {
            std::fs::write(r.origin.join(f), "{}").unwrap();
        }
        r.run(&r.origin, &["add", "."]);
        r.run(&r.origin, &["commit", "-q", "-m", "base"]);
        r.run(&r.clone, &["pull", "-q", "--ff-only"]);
        for f in files {
            std::fs::write(r.origin.join(f), "{\"remote\":1}").unwrap();
            std::fs::write(r.clone.join(f), "{\"local\":1}").unwrap();
        }
        r.run(&r.origin, &["commit", "-q", "-am", "remote"]);
        let err = pull(&r.clone, false).unwrap_err();
        (r, err)
    }

    #[test]
    fn a_pull_stopped_by_tool_files_offers_the_discard_and_then_pulls() {
        let (r, err) = refused_pull("tools", &["package-lock.json", "tsconfig.json"]);
        let b = blocked_pull(&r.clone, &err).expect("refused for local changes");
        assert!(b.tools_only);
        assert_eq!(b.files, ["package-lock.json", "tsconfig.json"]);

        assert_eq!(discard_tool_changes(&r.clone).unwrap(), b.files);
        let p = pull(&r.clone, false).unwrap();
        assert_eq!(p.commits, 1);
        let lock = std::fs::read_to_string(r.clone.join("package-lock.json")).unwrap();
        assert_eq!(lock, "{\"remote\":1}");
    }

    #[test]
    fn a_pull_stopped_by_a_person_s_edit_discards_nothing() {
        let (r, err) = refused_pull("person", &["package-lock.json", "server.js"]);
        let b = blocked_pull(&r.clone, &err).expect("refused for local changes");
        assert!(!b.tools_only);
        assert_eq!(b.files, ["package-lock.json", "server.js"]);

        let refused = discard_tool_changes(&r.clone).unwrap_err();
        assert!(refused.contains("server.js"), "{refused}");
        // Both edits are still there.
        let lock = std::fs::read_to_string(r.clone.join("package-lock.json")).unwrap();
        assert_eq!(lock, "{\"local\":1}");
        assert_eq!(local_changes(&r.clone).unwrap().files.len(), 2);
    }

    #[test]
    fn other_pull_errors_are_not_blocked_pulls() {
        let r = Repos::new("other-error");
        assert_eq!(
            blocked_pull(&r.clone, "fatal: Not possible to fast-forward"),
            None
        );
    }
}

/// Whether `s` is a Git remote URL rather than a folder: `https://`, `http://`, `ssh://`,
/// `git://`, `file://`, or scp style `user@host:path`. `D:\apps\x` is a folder.
pub fn is_url(s: &str) -> bool {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    if [
        "https://",
        "http://",
        "ssh://",
        "git://",
        "git+ssh://",
        "file://",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
    {
        return s.len() > lower.find("://").unwrap() + 3;
    }
    // scp style: user@host:path, with no backslash and no drive letter.
    match s.split_once(':') {
        Some((host, path)) => {
            host.contains('@')
                && !host.contains(['/', '\\', ' '])
                && !path.is_empty()
                && !s.contains('\\')
        }
        None => false,
    }
}

/// The folder name a clone of `url` gets: its last path part without `.git`.
pub fn repo_name(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches(['/', '\\']);
    let last = url.rsplit(['/', ':', '\\']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    let name: String = name
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        .collect();
    (!name.is_empty() && name != "." && name != "..").then_some(name)
}

/// A clone can download a large repository.
const CLONE: Duration = Duration::from_secs(30 * 60);

/// Check that `dest` can take a clone: it does not exist, or it is an empty folder.
pub fn clone_target(dest: &Path) -> Result<(), String> {
    if dest.is_file() {
        return Err(format!(
            "{} is a file. Choose a folder to clone into.",
            dest.display()
        ));
    }
    if dest.is_dir()
        && std::fs::read_dir(dest)
            .map(|mut rd| rd.next().is_some())
            .unwrap_or(true)
    {
        return Err(format!(
            "{} already exists and is not empty. Choose another folder, or pick that folder to add it as it is.",
            dest.display()
        ));
    }
    Ok(())
}

/// The arguments of `git clone`. Only the branch is checked out.
pub fn clone_args(url: &str, dest: &Path, branch: Option<&str>) -> Vec<String> {
    let mut args = vec!["clone".to_string()];
    if let Some(b) = branch.map(str::trim).filter(|b| !b.is_empty()) {
        args.extend(["--branch".into(), b.to_string()]);
    }
    args.extend([
        "--".into(),
        url.trim().to_string(),
        dest.display().to_string(),
    ]);
    args
}

/// `host` and `owner/repo` of a Git URL, without the user name and password it may hold.
fn address(url: &str) -> (String, String) {
    let u = url.trim().trim_end_matches('/');
    let u = u.split_once("://").map_or(u, |(_, r)| r);
    // git@host:owner/repo has its colon after the host, host:22/owner/repo a port.
    let (host, path) = u.split_once(['/', ':']).unwrap_or((u, ""));
    let (host, path) = match host.rsplit_once('@') {
        Some((_, h)) => (h, path),
        // user:password@host/owner/repo was split inside the login.
        None => match path.split('/').next().and_then(|p| p.rsplit_once('@')) {
            Some((login, h)) => (
                h.split(':').next().unwrap_or(h),
                &path[login.len() + 1 + h.len()..],
            ),
            None => (host, path),
        },
    };
    let path = path.trim_start_matches('/');
    let path = path
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .strip_prefix('/')
        .unwrap_or(path);
    (host.to_string(), path.trim_end_matches(".git").to_string())
}

/// Why a clone failed, in words that say what to do. Hosts such as GitHub answer "not found"
/// for a private repository the account may not read, so both are named. Git's own message
/// when the cause is not known.
pub fn explain_clone(url: &str, branch: Option<&str>, error: &str) -> String {
    let e = error.to_ascii_lowercase();
    let has = |list: &[&str]| list.iter().any(|s| e.contains(s));
    let (host, repo) = address(url);
    let ssh = url.trim().starts_with("ssh://") || !url.contains("://");
    if has(&["remote branch"]) {
        return format!(
            "{repo} has no branch \"{}\". Check the name, or leave it out to use the default branch.",
            branch.unwrap_or_default().trim()
        );
    }
    if has(&["host key verification failed"]) {
        return format!(
            "This computer does not know {host} yet. Run once in a terminal: ssh -T git@{host}, check the key it shows and accept it, then try again."
        );
    }
    if has(&[
        "could not resolve host",
        "failed to connect",
        "couldn't connect",
        "timed out",
        "connection refused",
    ]) {
        return format!(
            "{host} cannot be reached from this computer. Check the address, the network and the proxy, then try again."
        );
    }
    if has(&[
        "repository not found",
        "not found",
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied",
        "access denied",
        "does not appear to be a git repository",
        "error: 401",
        "error: 403",
        "invalid username",
    ]) {
        let fix = if ssh {
            format!("Add this computer's SSH key to an account that can read it, or to the repository as a read-only deploy key. Test it with: ssh -T git@{host}")
        } else if host.eq_ignore_ascii_case("github.com") {
            "Sign in on this computer with an account that can read it: gh auth login, then gh auth setup-git. Or ask the owner for access.".to_string()
        } else {
            format!("Sign in on this computer with an account that can read it: git ls-remote with the same address asks for it in a terminal. Or ask the owner for access on {host}.")
        };
        return format!(
            "No access to {repo} on {host}, or it does not exist. {fix} Then try again."
        );
    }
    error.trim().to_string()
}

/// Clone `url` into `dest`, on `branch` or the remote's default branch. `interactive` lets
/// Git ask for credentials (Git Credential Manager), for a clone the user clicked. Git's own
/// message is returned when it fails.
pub fn clone(
    url: &str,
    dest: &Path,
    branch: Option<&str>,
    interactive: bool,
) -> Result<(), String> {
    clone_target(dest)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("{} has no parent folder.", dest.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    let args = clone_args(url, dest, branch);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let existed = dest.is_dir();
    git(parent, &args, interactive, CLONE).map_err(|e| {
        // Git removes what it created. Leave no empty folder it made behind either.
        if !existed {
            let _ = std::fs::remove_dir(dest);
        }
        match e.as_str() {
            "no-git" => {
                "Git is not installed or not on PATH. Install Git for Windows, then try again."
                    .into()
            }
            _ => explain_clone(url, branch, &e),
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod clone_tests {
    use super::*;

    #[test]
    fn says_why_a_clone_failed() {
        let github = "https://github.com/acme/hr-portal.git";
        for (url, err, wants) in [
            (github, "remote: Repository not found.\nfatal: repository 'x' not found", &["No access to acme/hr-portal on github.com", "gh auth login"][..]),
            (github, "fatal: could not read Username for 'https://github.com': terminal prompts disabled", &["No access to acme/hr-portal"]),
            ("https://me:s3cret@git.corp.local:8443/acme/x.git", "fatal: Authentication failed for 'x'", &["No access to acme/x on git.corp.local", "ls-remote"]),
            ("git@github.com:acme/x.git", "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.", &["No access to acme/x on github.com", "deploy key"]),
            ("ssh://git@host:22/acme/x", "Host key verification failed.", &["does not know host yet"]),
            (github, "fatal: unable to access 'x': Could not resolve host: github.com", &["github.com cannot be reached"]),
            (github, "fatal: Remote branch prod not found in upstream origin", &["acme/hr-portal has no branch \"prod\""]),
            (github, "fatal: disk full", &["fatal: disk full"]),
        ] {
            let text = explain_clone(url, Some("prod"), err);
            for w in wants {
                assert!(text.contains(w), "{url}: {text}");
            }
            assert!(!text.contains("s3cret"), "{text}");
        }
    }

    #[test]
    fn tells_urls_from_folders() {
        for url in [
            "https://github.com/acme/hr-portal.git",
            "http://git.local/x",
            "git@github.com:acme/hr-portal.git",
            "ssh://git@host:22/acme/x",
            "file:///C:/repos/x.git",
        ] {
            assert!(is_url(url), "{url}");
        }
        for dir in [
            r"D:\apps\x",
            "D:/apps/x",
            r"C:\Users\me@corp\x",
            "apps",
            "https://",
            r"\\server\share\x",
        ] {
            assert!(!is_url(dir), "{dir}");
        }
    }

    #[test]
    fn names_the_clone_folder() {
        let n = |u| repo_name(u).unwrap();
        assert_eq!(n("https://github.com/acme/hr-portal.git"), "hr-portal");
        assert_eq!(n("https://github.com/acme/hr-portal/"), "hr-portal");
        assert_eq!(n("git@github.com:acme/api.git"), "api");
        assert_eq!(n("git@host:api"), "api");
        assert_eq!(repo_name("https://host/"), Some("host".into()));
    }

    #[test]
    fn clones_a_local_repository() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let base = std::env::temp_dir().join(format!("keeprun-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let run = |args: &[&str]| git(&src, args, false, QUICK).unwrap();
        run(&["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(src.join("keeprun.json"), r#"{"run":"start.cmd"}"#).unwrap();
        run(&["add", "."]);
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "--quiet",
            "-m",
            "x",
        ]);
        run(&["branch", "other"]);

        let url = format!("file:///{}", src.display().to_string().replace('\\', "/"));
        let dest = base.join("apps").join(repo_name(&url).unwrap());
        clone(&url, &dest, None, false).unwrap();
        assert!(dest.join("keeprun.json").is_file());
        assert_eq!(status(&dest).unwrap().branch.as_deref(), Some("main"));

        // A folder with files in it is refused before Git runs.
        let err = clone(&url, &dest, None, false).unwrap_err();
        assert!(err.contains("not empty"), "{err}");

        let other = base.join("apps").join("other");
        clone(&url, &other, Some("other"), false).unwrap();
        assert_eq!(status(&other).unwrap().branch.as_deref(), Some("other"));

        // The missing branch is named, and no empty folder is left.
        let missing = base.join("apps").join("missing");
        let err = clone(&url, &missing, Some("no-such-branch"), false).unwrap_err();
        assert!(err.contains("no-such-branch"), "{err}");
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
