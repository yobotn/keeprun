//! Git for the updates an app opted into, which the agent runs by itself: nobody has to be
//! signed in, and the desktop app does not have to be open.
//!
//! Git runs in a helper, `keeprun-agent git`, started like a task of the app: in a job, and as
//! the account the app runs as. A repository's own config can name programs that Git starts, so
//! Git must never get more rights than the app that can change that config.
//!
//! That account has no Git sign-in. A public repository needs none; for a private one the app
//! has a read-only access token in its secret variable `KEEPRUN_GIT_TOKEN`. It goes to the helper in
//! its environment and from there to Git as a header for the host of the app's remote only,
//! over https only. The app and its tasks do not get it.

use crate::job;
use keeprun_core::git::{self, GitStatus, Pulled, Sync};
use keeprun_core::model::GIT_TOKEN;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// What the helper is asked for.
#[derive(Debug, Clone)]
pub enum Ask {
    /// Fetch, and say how the branch stands.
    Check,
    /// Fast-forward the branch. Holds the commit of the last finished update.
    Pull(Option<String>),
}

/// What the helper prints, on a line of its own.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Status(GitStatus),
    Pulled(Pulled),
    Failed(Failure),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub error: String,
    /// The remote wants a sign-in the account does not have, or refuses the token.
    pub sign_in: bool,
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Failure {
            sign_in: wants_sign_in(&error),
            error,
        }
    }
}

/// Longer than Git's own limits in `git`, which say better what hangs.
const LIMIT: Duration = Duration::from_secs(180);

/// Run Git in the app's folder, as the app's account.
pub async fn ask(
    cwd: &Path,
    run_as: Option<&str>,
    token: Option<&str>,
    ask: Ask,
) -> Result<Answer, Failure> {
    // A test has no agent program to start: the same work, as the user who tests.
    if cfg!(test) {
        let cwd = cwd.to_path_buf();
        let done = tokio::task::spawn_blocking(move || answer(&cwd, ask)).await;
        return match done.map_err(|e| e.to_string())? {
            Answer::Failed(f) => Err(f),
            a => Ok(a),
        };
    }
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = format!("\"{}\" git", program.display());
    if let Ask::Pull(since) = &ask {
        command.push_str(" --pull");
        // It comes from a file next to the logs, and goes into a command line.
        if let Some(c) = since
            .as_ref()
            .filter(|c| c.chars().all(|c| c.is_ascii_hexdigit()))
        {
            command.push_str(&format!(" --since {c}"));
        }
    }
    let env: BTreeMap<String, String> = token
        .map(|t| (GIT_TOKEN.to_string(), t.to_string()))
        .into_iter()
        .collect();
    let (child, job, stopper) =
        job::spawn_in_job(cwd, &command, &env, run_as).map_err(|e| format!("{e:#}"))?;
    let out = tokio::time::timeout(LIMIT, child.wait_with_output()).await;
    // Ends what Git left behind, also after the time limit.
    job.terminate(1);
    drop(stopper);
    let out = out
        .map_err(|_| "Git did not finish in 3 minutes.".to_string())?
        .map_err(|e| e.to_string())?;
    let text = job::output_text(&out.stdout);
    let line = text.lines().rev().find(|l| l.starts_with('{'));
    match line.and_then(|l| serde_json::from_str(l).ok()) {
        Some(Answer::Failed(f)) => Err(f),
        Some(a) => Ok(a),
        // It did not get that far: the account cannot sign in or open the folder, say.
        None => Err(Failure::from(
            job::output_text(&out.stderr).trim().to_string(),
        )),
    }
}

/// The helper: `keeprun-agent git`. Runs in the app's folder.
pub fn helper(pull: bool, since: Option<String>) {
    let cwd = std::env::current_dir().unwrap_or_default();
    let token = std::env::var(GIT_TOKEN).ok().filter(|t| !t.is_empty());
    // Git gets it as a header, and nothing Git starts needs the variable.
    std::env::remove_var(GIT_TOKEN);
    // Another account owns most app folders, and Git refuses those. Whoever added the app
    // trusts its folder: the agent runs programs from it. This process touches no other.
    let mut config = vec![("safe.directory".to_string(), "*".to_string())];
    set_config(&config);
    if let Some(token) = token {
        let host = git::remote_url(&cwd).as_deref().and_then(https_host);
        if let Some(host) = host {
            config.extend(sign_in(&host, &token));
            set_config(&config);
        }
    }
    let ask = if pull { Ask::Pull(since) } else { Ask::Check };
    let line = serde_json::to_string(&answer(&cwd, ask)).unwrap_or_default();
    println!("\n{line}");
}

fn answer(cwd: &Path, ask: Ask) -> Answer {
    let r = match ask {
        Ask::Check => git::status(cwd)
            .and_then(|s| match s.sync {
                // Nothing to fetch from.
                Sync::NoRemote => Ok(s),
                _ => git::fetch(cwd),
            })
            .map(Answer::Status),
        Ask::Pull(since) => git::pull_since(cwd, since.as_deref(), false)
            .map(Answer::Pulled)
            .map_err(|e| git::explain_pull(cwd, &e)),
    };
    r.unwrap_or_else(|e| {
        let e = match e.as_str() {
            "no-git" => "Git is not found. Install it for all users of this computer, then \
                         restart the Keeprun Agent service."
                .to_string(),
            _ => e,
        };
        Answer::Failed(e.into())
    })
}

/// Git settings for every Git this process starts, above those of the repository.
fn set_config(entries: &[(String, String)]) {
    for (i, (k, v)) in entries.iter().enumerate() {
        std::env::set_var(format!("GIT_CONFIG_KEY_{i}"), k);
        std::env::set_var(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
    std::env::set_var("GIT_CONFIG_COUNT", entries.len().to_string());
}

/// The host, with its port, of an https address. None for any other: a token is never sent in
/// the clear.
fn https_host(url: &str) -> Option<String> {
    let scheme = url.get(..8)?;
    let rest = url
        .get(8..)
        .filter(|_| scheme.eq_ignore_ascii_case("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

/// The settings that sign Git in to `host` with `token`, and to no other. A token of the form
/// `name:token` names the user too, for the hosts that want one.
fn sign_in(host: &str, token: &str) -> [(String, String); 2] {
    let pair = if token.contains(':') {
        token.to_string()
    } else {
        format!("x-access-token:{token}")
    };
    [
        // No other sign-in is tried, and none is saved.
        ("credential.helper".into(), String::new()),
        (
            format!("http.https://{host}/.extraHeader"),
            format!("Authorization: Basic {}", base64(pair.as_bytes())),
        ),
    ]
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = u32::from(c[0]) << 16
            | u32::from(*c.get(1).unwrap_or(&0)) << 8
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() {
                ABC[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Whether Git failed for want of a sign-in. Git runs with `LC_ALL=C`, so this is English.
/// Hosts say a private repository does not exist to whoever may not read it.
fn wants_sign_in(error: &str) -> bool {
    [
        "could not read Username",
        "could not read Password",
        "Authentication failed",
        "terminal prompts disabled",
        // Of SSH. A file the account may not write is another matter.
        "Permission denied (",
        "Host key verification failed",
        "Repository not found",
        "returned error: 401",
        "returned error: 403",
    ]
    .iter()
    .any(|s| error.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_goes_to_the_https_host_of_the_remote_only() {
        let host = |u: &str| https_host(u);
        assert_eq!(
            host("https://github.com/a/b.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            host("HTTPS://me:pw@git.local:8443/a").as_deref(),
            Some("git.local:8443")
        );
        for no in [
            "http://github.com/a/b.git",
            "git@github.com:a/b.git",
            "ssh://git@github.com/a",
            r"\\server\repos\a",
            "https://",
            "é",
        ] {
            assert_eq!(host(no), None, "{no}");
        }
        let [helper, header] = sign_in("github.com", "abc");
        assert_eq!(helper, ("credential.helper".into(), String::new()));
        assert_eq!(header.0, "http.https://github.com/.extraHeader");
        // x-access-token:abc
        assert_eq!(header.1, "Authorization: Basic eC1hY2Nlc3MtdG9rZW46YWJj");
        assert!(sign_in("h", "me:abc")[1].1.ends_with("bWU6YWJj"));
    }

    #[test]
    fn base64_pads() {
        for (text, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(text.as_bytes()), want);
        }
    }

    #[test]
    fn answers_survive_the_way_back() {
        let a = Answer::Failed(
            "fatal: could not read Username for 'https://x'"
                .to_string()
                .into(),
        );
        let text = serde_json::to_string(&a).unwrap();
        let Answer::Failed(f) = serde_json::from_str(&text).unwrap() else {
            panic!("{text}")
        };
        assert!(f.sign_in);
        for (error, sign_in) in [
            ("fatal: Could not resolve host", false),
            ("git@github.com: Permission denied (publickey).", true),
            (
                "error: cannot open '.git/FETCH_HEAD': Permission denied",
                false,
            ),
        ] {
            assert_eq!(Failure::from(error.to_string()).sign_in, sign_in, "{error}");
        }
    }
}
