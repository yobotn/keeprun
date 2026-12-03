//! Where a running app is in starting up: starting, compiling or ready. "Running" only says
//! the process is up. A dev server can run for half a minute before its port answers, and
//! compiles a page on its first request. The listening port says when it is up; the output
//! says when it compiles: Next prints `○ Compiling / ...`, webpack `compiling...`, tsc
//! `Starting compilation`, cargo `Compiling foo v1`.

/// What an output line says about the phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A compile began.
    Compiling,
    /// The server says it is ready: it listens, or finished starting.
    Ready,
}

/// A compile that prints no further line is taken as over after this long.
pub const COMPILE_MAX_MS: u64 = 120_000;

/// Words a line starts with, after symbols, that mean a compile began.
const COMPILE_STARTS: &[&str] = &["compiling", "building..."];
/// Text anywhere in a line that means a compile began.
const COMPILE_CONTAINS: &[&str] = &[
    "webpack compiling",
    "- compiling ",
    "starting compilation",
    "starting incremental compilation",
];
/// Text that means the server is ready.
const READY: &[&str] = &[
    "ready in ",
    "ready on ",
    "ready started server",
    "local:  ",
    "local: http",
    "listening on ",
    "listening at ",
    "now listening on",
    "started server on",
    "server running at",
    "server running on",
    "server started on",
    "application startup complete",
    "uvicorn running on",
    "running on http",
];

/// What `line` says about the phase. Lines that say nothing are None.
pub fn classify(line: &str) -> Option<Signal> {
    let lower = line.to_lowercase();
    // Drop the marks dev servers put first: "○ Compiling", "✓ Ready", "- Local:", "[vite]".
    let text = lower
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_start();
    if text.contains("compiled") || text.starts_with("compiling") && text.contains(" in ") {
        return None;
    }
    if COMPILE_STARTS.iter().any(|s| text.starts_with(s))
        || COMPILE_CONTAINS.iter().any(|s| text.contains(s))
    {
        return Some(Signal::Compiling);
    }
    READY
        .iter()
        .any(|s| text.contains(s))
        .then_some(Signal::Ready)
}

/// The phase signals of the current run's output.
#[derive(Debug, Default, Clone)]
pub struct PhaseTracker {
    /// When the compile in progress began, in Unix milliseconds.
    compiling_since: Option<u64>,
    /// The server said it is ready.
    ready: bool,
}

impl PhaseTracker {
    /// Take in one output line of the app. Any line after a compile began ends it: dev
    /// servers print nothing else while they compile, and the next line is the result, such
    /// as `GET / 200 in 4.1s` or an error.
    pub fn feed(&mut self, line: &str, ts: u64) {
        if line.trim().is_empty() {
            return;
        }
        match classify(line) {
            Some(Signal::Compiling) => {
                self.compiling_since.get_or_insert(ts);
            }
            Some(Signal::Ready) => {
                self.ready = true;
                self.compiling_since = None;
            }
            None => self.compiling_since = None,
        }
    }

    /// A compile is in progress at `now`.
    pub fn compiling(&self, now: u64) -> bool {
        self.compiling_since
            .is_some_and(|t| now.saturating_sub(t) < COMPILE_MAX_MS)
    }

    /// The server said it is ready in this run.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// A new run starts from nothing.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_dev_server_lines() {
        for l in [
            "○ Compiling / ...",
            "○ Compiling instrumentation Node.js ...",
            "wait  - compiling /page (client and server)...",
            "<i> [webpack-dev-server] webpack compiling...",
            "[12:00:01] File change detected. Starting incremental compilation...",
            "   Compiling keeprun-core v0.7.1 (C:\\x)",
        ] {
            assert_eq!(classify(l), Some(Signal::Compiling), "{l}");
        }
        for l in [
            "✓ Ready in 17.2s",
            "- Local:         http://localhost:676",
            "  VITE v5.4.0  ready in 312 ms",
            "INFO:     Application startup complete.",
            "Now listening on: http://localhost:5000",
            "Server listening on 0.0.0.0:3000",
        ] {
            assert_eq!(classify(l), Some(Signal::Ready), "{l}");
        }
        for l in [
            "✓ Compiled /x in 2.1s",
            " GET / 200 in 5.2s (compile: 4.9s, render: 300ms)",
            "Did you mean to import READY_STATUSES?",
            "webpack compiled successfully",
            "[auth] Still on the starting password",
        ] {
            assert_eq!(classify(l), None, "{l}");
        }
    }

    #[test]
    fn the_next_line_ends_a_compile() {
        let mut t = PhaseTracker::default();
        t.feed("✓ Ready in 17.2s", 1_000);
        assert!(t.ready() && !t.compiling(1_000));
        t.feed("○ Compiling / ...", 2_000);
        t.feed("", 2_500);
        assert!(t.compiling(3_000));
        t.feed(" GET / 200 in 5.2s (compile: 4.9s)", 7_000);
        assert!(!t.compiling(7_000));
        // A compile that prints nothing more is over after a while.
        t.feed("○ Compiling /slow ...", 10_000);
        assert!(t.compiling(10_000 + COMPILE_MAX_MS - 1));
        assert!(!t.compiling(10_000 + COMPILE_MAX_MS));
        t.clear();
        assert!(!t.ready());
    }
}
