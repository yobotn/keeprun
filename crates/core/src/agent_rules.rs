//! What coding agents are told about Keeprun, written once. The note in an app's CLAUDE.md or
//! AGENTS.md, the MCP server's instructions, `kr guide` and the keeprun skill are all built
//! from `RULES`, so they never say different things.
//!
//! `skills/keeprun/SKILL.md` is generated from here for agents other than Claude Code. A test
//! fails when it differs; `UPDATE=1 cargo test -p keeprun-core agent_rules` rewrites it.
//! Installed copies (the skills in Claude Code, the notes in app folders) are brought up to date
//! by `refresh`, which the CLI and the desktop app run, never the service: the service runs as
//! LocalSystem, whose profile no agent reads.

use std::path::{Path, PathBuf};

/// One thing agents are told.
pub struct Rule {
    /// For agents with a shell: a Markdown list item in the note, the skill and `kr guide`,
    /// without the leading "- ". Wrapped lines start with two spaces.
    pub shell: &'static str,
    /// The same for MCP clients, a sentence or two of the server's instructions. Empty when the
    /// tools say it themselves or enforce it.
    pub mcp: &'static str,
}

/// Why an agent must not start an app Keeprun runs. Said first everywhere.
pub const DONT_START: &str = "Do not start it yourself (`npm run dev` or similar): a second copy \
fights over the port, its errors never reach Keeprun, and Keeprun ends it.";

pub const RULES: &[Rule] = &[
    Rule {
        shell: "Restart, e.g. after changing code, config or dependencies: `kr restart`. It waits\n  \
                until the app runs and prints its URL, or the errors of the new run.",
        mcp: "Read its logs and errors here, and restart it here (restart_app) after changing \
              code, config or dependencies.",
    },
    Rule {
        shell: "Database migrations: `kr migrate` runs the app's migrate task, then restarts it.\n  \
                `kr status` says when a migration is needed.",
        mcp: "When app_status shows migration_needed, call migrate_app: it runs the app's \
              migrate task and restarts the app.",
    },
    Rule {
        shell: "New commits on the remote: `kr update` pulls (fast-forward only), then runs the\n  \
                project's own update command, or else the install, build and migrate tasks the\n  \
                change needs, and restarts. `kr status` says when the build is behind the code.",
        mcp: "New commits on the remote, or build_needed in app_status: call update_app, which \
              pulls, then installs, builds, migrates and restarts as the change needs. When that \
              tool is off, `kr update` in a shell does the same.",
    },
    Rule {
        shell: "Port and address: Keeprun sets PORT. Read it and HOST (defaults 3000 and\n  \
                0.0.0.0), never fix a port in scripts or code (`next start -p 3000` ignores\n  \
                PORT), and stop with an error when the port is taken. `kr status` says when\n  \
                the app listens elsewhere.",
        mcp: "Keeprun sets PORT and HOST: the app reads them, and never fixes a port in scripts \
              or code.",
    },
    Rule {
        shell: "A server of your own (tests, a preview, a second worktree): take its port from\n  \
                `kr port` (prints the number; `$env:PORT = kr port`), never try 3000, 3001...\n  \
                Keeprun holds it for 5 minutes. `kr ports 3000` says what holds a port.",
        mcp: "Before starting a server of your own (tests, a preview), get its port from \
              free_port instead of trying ports; who_is_on_port says what holds a port.",
    },
    Rule {
        shell: "Errors as a fix prompt: `kr issue`",
        mcp: "",
    },
    Rule {
        shell: "Logs: `kr logs` (add `-f` to follow)",
        mcp: "",
    },
    Rule {
        shell: "Installed as a service, Keeprun runs the app as LocalSystem, not as you. Programs\n  \
                that refuse administrator rights (postgres.exe; pg_ctl works) and per-user installs\n  \
                or logins fail there even when they work in your terminal.",
        mcp: "Installed as a service, Keeprun runs apps as LocalSystem, not as the user: programs \
              that refuse administrator rights, and per-user installs or logins, fail there even \
              when they work in a terminal.",
    },
    Rule {
        shell: "Only when the user asks: remove apps (`kr rm`), change or show variables\n  \
                (`kr env`), add apps (`kr add`) or run commands in an app (`kr run`). Never print\n  \
                secret values.",
        mcp: "",
    },
];

/// The rules as list items, for the note, the skill and `kr guide`.
fn bullets() -> String {
    RULES.iter().map(|r| format!("- {}\n", r.shell)).collect()
}

/// The MCP server's instructions.
pub fn mcp_instructions() -> String {
    let mut s = format!(
        "Keeprun runs the user's apps (dev servers, APIs) on Windows. {}",
        DONT_START.replace("Do not start it", "Do not start an app Keeprun runs")
    );
    for r in RULES.iter().filter(|r| !r.mcp.is_empty()) {
        s.push(' ');
        s.push_str(r.mcp);
    }
    s.push_str(
        " Tools default to the app in the current folder. In a shell, `kr` is short for \
         `keeprun` (kr restart, kr migrate, kr port).",
    );
    s
}

/// The list items of the note in an app folder.
pub fn note_body() -> String {
    format!(
        "{}- The same as MCP tools: `claude mcp add --scope user keeprun -- keeprun mcp`\n",
        bullets()
    )
}

/// What `kr guide` prints: the rules for any app, as the installed Keeprun knows them.
pub fn guide() -> String {
    format!(
        "## Apps\n\
         \n\
         Keeprun runs the user's apps on this Windows computer: dev servers, APIs, workers. `kr` is\n\
         short for `keeprun`. In an app's folder, or a folder inside it, commands need no app name;\n\
         elsewhere add the app id. `kr list` shows every app, `kr status` the app here, and\n\
         `--json` gives the output of status, list, logs and the like as JSON. Every command:\n\
         `kr --help`. How a project installs, builds and runs stands in its `keeprun.json`: change\n\
         commands there, and check them with `kr check`.\n\
         \n\
         ## Rules\n\
         \n\
         Before starting a project's server, run `kr status` in its folder. When Keeprun runs the\n\
         app:\n\
         {}\n\
         \n\
         {}",
        wrap(DONT_START),
        bullets()
    )
}

/// `text` wrapped at 92 columns.
pub(crate) fn wrap(text: &str) -> String {
    let mut out = String::new();
    let mut col = 0;
    for w in text.split(' ') {
        if col + 1 + w.len() > 92 {
            out.push('\n');
            col = 0;
        } else if !out.is_empty() {
            out.push(' ');
            col += 1;
        }
        out.push_str(w);
        col += w.len();
    }
    out
}

/// A fixed hash of `text`, the same in every Rust version: 64-bit FNV-1a.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Stands for the hash in the skill while the hash is taken.
const HASH_SLOT: &str = "{{hash}}";

/// Names the skill: changes whenever any of its text does, the rules or the rest.
pub fn hash() -> String {
    format!("{:016x}", fnv(&skill_with(HASH_SLOT)))[..12].to_string()
}

/// Marks the keeprun skill in every copy, so one we wrote can be replaced.
pub const SKILL_MARK: &str = "<!-- keeprun skill, generated from";

/// The keeprun skill.
pub fn skill() -> String {
    skill_with(&hash())
}

/// The keeprun skill with `h` as its hash.
fn skill_with(h: &str) -> String {
    format!(
        "---\n\
         name: keeprun\n\
         description: Keeprun runs the user's apps on this Windows computer (dev servers, APIs, \
         workers) and keeps them running. Use it to start, restart, update or add an app, when an \
         app crashed, fails or prints errors, to read an app's logs, and before running `npm run \
         dev` or any server in a project folder, which Keeprun may already run.\n\
         ---\n\
         \n\
         {SKILL_MARK} Keeprun's crates/core/src/agent_rules.rs. Rules {h}. -->\n\
         \n\
         # Keeprun\n\
         \n\
         ## First: is this skill up to date?\n\
         \n\
         Run `kr guide --check {h}` once per session.\n\
         \n\
         - It prints `Up to date.`: follow this skill.\n\
         - It prints that the skill is out of date: tell the user what it says, and follow the rules\n\
         \x20 it prints instead of the ones below.\n\
         - `kr` is not found: try `keeprun guide --check {h}`. When neither runs, Keeprun is not\n\
         \x20 installed here. Tell the user and offer to install it; only with their yes, run\n\
         \x20 `irm https://keeprun.app/install.ps1 | iex` in PowerShell. Windows asks them to approve\n\
         \x20 it once. It installs silently and opens the Keeprun app. Your shell keeps its old PATH:\n\
         \x20 until the session restarts, run `& \"$env:ProgramFiles\\Keeprun\\kr.exe\"`. Without a yes,\n\
         \x20 stop.\n\
         - Any other error (`guide` is not a command): Keeprun is older than this skill. Tell the\n\
         \x20 user to update Keeprun, and check a command with `kr <command> --help` before using it.\n\
         \n\
         {}",
        guide()
    )
}

/// The free-port skill, shared with RigSweep.
pub const FREE_PORT_SKILL: &str = include_str!("../../../skills/free-port/SKILL.md");
/// In every copy of the free-port skill, Keeprun's or RigSweep's.
pub const FREE_PORT_MARK: &str = "<!-- free-port skill, shared by Keeprun and RigSweep.";

/// Our skills: folder name, text, mark.
fn skills() -> [(&'static str, String, &'static str); 2] {
    [
        ("keeprun", skill(), SKILL_MARK),
        (
            "free-port",
            FREE_PORT_SKILL.replace("\r\n", "\n"),
            FREE_PORT_MARK,
        ),
    ]
}

/// Write a skill to `dir`\<name>\SKILL.md, unless a skill of that name is there that we did not
/// write. With `add` false, only a copy of ours is brought up to date. Returns the path when it
/// changed.
pub fn write_skill(
    dir: &Path,
    name: &str,
    text: &str,
    mark: &str,
    add: bool,
) -> Result<Option<PathBuf>, String> {
    let path = dir.join(name).join("SKILL.md");
    match std::fs::read_to_string(&path) {
        Ok(t) if t.replace("\r\n", "\n") == text => return Ok(None),
        Ok(t) if !t.contains(mark) => return Ok(None),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && add => {}
        // Not there and not to be added, or a file it cannot read, which is not one it wrote.
        Err(_) => return Ok(None),
    }
    let parent = path.parent().unwrap_or(dir);
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    std::fs::write(&path, text).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    Ok(Some(path))
}

/// Whether the keeprun skill in Claude Code is this Keeprun's.
pub fn installed_skill_current() -> bool {
    skills_dir().is_some_and(|d| {
        std::fs::read_to_string(d.join("keeprun").join("SKILL.md"))
            .is_ok_and(|t| t.replace("\r\n", "\n") == skill())
    })
}

/// Claude Code's skills folder, %USERPROFILE%\.claude\skills.
pub fn skills_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".claude").join("skills"))
}

/// Add our skills to `dir`, or bring them up to date. With `add` false, a skill is added only
/// when another of ours is already there, so a user who never set up agents gets none.
/// Returns the paths that changed.
pub fn install_skills(dir: &Path, add: bool) -> Result<Vec<PathBuf>, String> {
    let ours = add
        || skills().iter().any(|(name, _, mark)| {
            std::fs::read_to_string(dir.join(name).join("SKILL.md")).is_ok_and(|t| t.contains(mark))
        });
    let mut changed = Vec::new();
    for (name, text, mark) in skills() {
        if let Some(p) = write_skill(dir, name, &text, mark, ours)? {
            changed.push(p);
        }
    }
    Ok(changed)
}

/// Names everything `refresh` writes, so it does its work once per change of the texts.
fn stamp() -> String {
    let all: String = skills().iter().map(|(_, t, _)| t.as_str()).collect();
    format!(
        "{:016x}",
        fnv(&format!("{all}{}", crate::agent_note::note("app")))
    )
}

/// Where `refresh` keeps the stamp it last wrote, one per environment.
fn stamp_path(settings: &crate::Settings) -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| {
        PathBuf::from(d)
            .join("Keeprun")
            .join(format!("agent-rules-{}.txt", settings.env))
    })
}

/// Bring the installed copies up to date after Keeprun changed what it tells agents: our skills
/// in Claude Code, and the note of every app whose folder has one. Adds nothing new. Quiet and
/// quick: one small file read when nothing changed. Runs as the user, from the CLI and the
/// desktop app.
#[cfg(windows)]
pub async fn refresh(settings: &crate::Settings) {
    let Some(stamp_file) = stamp_path(settings) else {
        return;
    };
    let want = stamp();
    if std::fs::read_to_string(&stamp_file).is_ok_and(|s| s.trim() == want) {
        return;
    }
    if let Some(dir) = skills_dir() {
        let _ = install_skills(&dir, false);
    }
    let apps = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        crate::client::get::<Vec<crate::model::AppView>>(settings, "/apps"),
    )
    .await;
    // Without the list of apps the notes wait for the next run.
    let Ok(Ok(apps)) = apps else {
        return;
    };
    let mut ok = true;
    for a in &apps {
        ok &= crate::agent_note::update(&a.spec.cwd, &a.spec.id).is_ok();
    }
    // A note it could not write (a locked file) is tried again on the next run.
    if !ok {
        return;
    }
    if let Some(dir) = stamp_file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&stamp_file, want);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_fnv1a() {
        assert_eq!(fnv(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(hash().len(), 12);
        assert!(!skill().contains(HASH_SLOT));
    }

    /// The skill in the repository is the one Keeprun installs.
    #[test]
    fn repository_skill_is_generated() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/keeprun/SKILL.md");
        let want = skill();
        if std::env::var_os("UPDATE").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &want).unwrap();
        }
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            have == want,
            "skills/keeprun/SKILL.md differs from agent_rules.rs. Run: UPDATE=1 cargo test -p keeprun-core agent_rules"
        );
    }

    #[test]
    fn every_text_says_the_rules() {
        let mcp = mcp_instructions();
        let note = note_body();
        let skill = skill();
        for r in RULES {
            assert!(note.contains(r.shell) && skill.contains(r.shell));
            assert!(mcp.contains(r.mcp));
        }
        assert!(skill.contains(&format!("kr guide --check {}", hash())));
        assert!(skill.contains(&wrap(DONT_START)));
        assert!(mcp.contains("Do not start an app Keeprun runs yourself"));
    }

    #[test]
    fn skills_go_only_where_ours_are() {
        let d = std::env::temp_dir().join(format!("keeprun-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // Never set up: nothing is added.
        assert!(install_skills(&d, false).unwrap().is_empty());
        assert!(!d.exists());
        // An older free-port of ours: it is updated and the keeprun skill comes with it.
        let fp = d.join("free-port").join("SKILL.md");
        std::fs::create_dir_all(fp.parent().unwrap()).unwrap();
        std::fs::write(&fp, format!("{FREE_PORT_MARK}\nold")).unwrap();
        assert_eq!(install_skills(&d, false).unwrap().len(), 2);
        assert!(std::fs::read_to_string(d.join("keeprun").join("SKILL.md"))
            .unwrap()
            .starts_with("---\nname: keeprun"));
        assert!(install_skills(&d, true).unwrap().is_empty());
        // The user's own skill of that name is left alone.
        std::fs::write(&fp, "---\nname: free-port\n---\nmine").unwrap();
        assert!(install_skills(&d, true).unwrap().is_empty());
        assert!(std::fs::read_to_string(&fp).unwrap().ends_with("mine"));
        std::fs::remove_dir_all(&d).ok();
    }
}
