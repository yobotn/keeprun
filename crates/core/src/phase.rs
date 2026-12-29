//! Where a running app is in starting up: starting, building, compiling or ready. "Running" only says
//! the process is up. A dev server can run for half a minute before its port answers, and
//! compiles a page on its first request. The listening port says when it is up; the output
//! says when it compiles: Next prints `○ Compiling / ...`, webpack `compiling...`, tsc
//! `Starting compilation`, cargo `Compiling foo v1`. A start command that makes a production
//! build first, such as a script that runs `next build` and then serves, is building.

/// What an output line says about the phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// A compile began.
    Compiling,
    /// A production build began, in the app's own run.
    Building,
    /// A production build ended. The server is not up yet.
    Built,
    /// The server says it is ready: it listens, or finished starting.
    Ready,
}

/// A compile that prints no further line is taken as over after this long.
pub const COMPILE_MAX_MS: u64 = 120_000;
/// A production build that never prints its end is taken as over after this long. Builds can
/// be slow: a Next.js build with a type check took 40 minutes on a busy computer.
pub const BUILD_MAX_MS: u64 = 2 * 60 * 60 * 1000;

/// Words a line starts with, after symbols, that mean a compile began.
const COMPILE_STARTS: &[&str] = &["compiling", "building..."];
/// Text anywhere in a line that means a compile began.
const COMPILE_CONTAINS: &[&str] = &[
    "webpack compiling",
    "- compiling ",
    "starting compilation",
    "starting incremental compilation",
];
/// Words a line starts with, after symbols, that mean a production build began. The first
/// ones are the command as npm prints it: `> next build`.
const BUILD_STARTS: &[&str] = &[
    "next build",
    "vite build",
    "creating an optimized production build",
];
/// Words a line starts with that mean the build is done: Next's route table, Vite's summary.
const BUILT_STARTS: &[&str] = &["route (app)", "route (pages)", "built in "];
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
    if BUILD_STARTS.iter().any(|s| text.starts_with(s))
        || text.starts_with("vite v") && text.contains(" building ")
    {
        return Some(Signal::Building);
    }
    if BUILT_STARTS.iter().any(|s| text.starts_with(s)) {
        return Some(Signal::Built);
    }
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
    /// When the production build in progress began, in Unix milliseconds.
    building_since: Option<u64>,
    /// The server said it is ready.
    ready: bool,
}

impl PhaseTracker {
    /// Take in one output line of the app. Any line after a compile began ends it: dev
    /// servers print nothing else while they compile, and the next line is the result, such
    /// as `GET / 200 in 4.1s` or an error. A production build prints many lines, so only its
    /// end or a ready server ends it. Once the server was ready, a build line is not the start
    /// of the app any more.
    pub fn feed(&mut self, line: &str, ts: u64) {
        if line.trim().is_empty() {
            return;
        }
        match classify(line) {
            Some(Signal::Compiling) => {
                self.compiling_since.get_or_insert(ts);
            }
            Some(Signal::Building) => {
                self.compiling_since = None;
                if !self.ready {
                    self.building_since.get_or_insert(ts);
                }
            }
            Some(Signal::Built) => {
                self.compiling_since = None;
                self.building_since = None;
            }
            Some(Signal::Ready) => {
                self.ready = true;
                self.compiling_since = None;
                self.building_since = None;
            }
            None => self.compiling_since = None,
        }
    }

    /// A compile is in progress at `now`.
    pub fn compiling(&self, now: u64) -> bool {
        self.compiling_since
            .is_some_and(|t| now.saturating_sub(t) < COMPILE_MAX_MS)
    }

    /// A production build is in progress at `now`, before the server first starts.
    pub fn building(&self, now: u64) -> bool {
        self.building_since
            .is_some_and(|t| now.saturating_sub(t) < BUILD_MAX_MS)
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
    fn a_production_build_lasts_until_its_end() {
        // The output of a start script that builds with Next.js, then serves.
        let mut t = PhaseTracker::default();
        t.feed("Building the app...", 1_000);
        t.feed("> next build", 2_000);
        for (l, ts) in [
            ("\u{25b2} Next.js 16.4.6 (Turbopack)", 3_000),
            ("  Creating an optimized production build ...", 4_000),
            ("✓ Compiled successfully in 3.2min", 200_000),
            ("  Running TypeScript ...", 201_000),
            ("  Finished TypeScript in 36.3min ...", 2_400_000),
            (
                "  Generating static pages using 7 workers (0/41) ...",
                2_401_000,
            ),
        ] {
            t.feed(l, ts);
            assert!(t.building(ts), "{l}");
        }
        t.feed("Route (app)", 2_402_000);
        assert!(!t.building(2_402_000) && !t.ready());
        t.feed("✓ Ready in 297ms", 2_403_000);
        assert!(t.ready());
        // The app serves: a build line in its output is not its start.
        t.feed("> next build", 2_500_000);
        assert!(!t.building(2_500_000));

        t.clear();
        t.feed(
            "vite v8.0.0 building client environment for production...",
            1_000,
        );
        assert!(t.building(2_000));
        t.feed("✓ built in 3.41s", 5_000);
        assert!(!t.building(5_000));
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
