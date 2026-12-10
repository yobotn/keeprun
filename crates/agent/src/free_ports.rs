//! Free ports for coding agents. An agent that starts a server of its own (tests, a scratch
//! server, a second worktree) asks the agent for a port instead of trying 3000, 3001... Each
//! port handed out is held for a few minutes, so two agents asking at once never get the same
//! one, and `PORT=auto` apps skip it too. The holds live in the service, not in `keeprun mcp`:
//! every agent session runs its own MCP process.

use keeprun_core::model::{FreePort, HeldPort};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// At most this many ports are held at once, so a loop cannot hold every port.
pub const MAX_HOLDS: usize = 64;
/// Longest label kept, in characters.
const MAX_LABEL: usize = 200;

struct Hold {
    port: u16,
    until: Instant,
    until_unix: u64,
    label: Option<String>,
}

#[derive(Default)]
pub struct Holds(Mutex<Vec<Hold>>);

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A label fit to show: one line, no control characters, at most MAX_LABEL characters.
fn clean_label(label: Option<&str>) -> Option<String> {
    let s: String = label?
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL)
        .collect();
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

impl Holds {
    fn live(&self) -> std::sync::MutexGuard<'_, Vec<Hold>> {
        // a panic in a `pick` leaves the list as it was: keep using it
        let mut holds = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        holds.retain(|h| h.until > now);
        holds
    }

    /// The ports held now.
    #[cfg(test)]
    pub fn ports(&self) -> Vec<u16> {
        self.live().iter().map(|h| h.port).collect()
    }

    /// The holds now, by port.
    pub fn list(&self) -> Vec<HeldPort> {
        let mut out: Vec<HeldPort> = self
            .live()
            .iter()
            .map(|h| HeldPort {
                port: h.port,
                held_until: h.until_unix,
                label: h.label.clone(),
            })
            .collect();
        out.sort_by_key(|h| h.port);
        out
    }

    /// Run `f` with the ports held now, with the lock kept, so no port is handed out while
    /// it runs. `PORT=auto` picks its port this way.
    pub fn with_held<T>(&self, f: impl FnOnce(&[u16]) -> T) -> T {
        let holds = self.live();
        let held: Vec<u16> = holds.iter().map(|h| h.port).collect();
        f(&held)
    }

    /// Pick a port and hold it for `hold`. `pick` gets the ports held now, to skip, and
    /// returns a free port. The lock is kept while it runs, so two callers never get the
    /// same port.
    pub fn take(
        &self,
        label: Option<&str>,
        hold: Duration,
        pick: impl FnOnce(&[u16]) -> Option<u16>,
    ) -> Result<FreePort, String> {
        let mut holds = self.live();
        if holds.len() >= MAX_HOLDS {
            return Err(format!(
                "{MAX_HOLDS} ports are held already. Start the servers on the ports you have, or wait a few minutes for the holds to end."
            ));
        }
        let held: Vec<u16> = holds.iter().map(|h| h.port).collect();
        let port = pick(&held).ok_or("No free port found from 3000 up.")?;
        let until_unix = unix_now() + hold.as_secs();
        holds.push(Hold {
            port,
            until: Instant::now() + hold,
            until_unix,
            label: clean_label(label),
        });
        Ok(FreePort {
            port,
            held_until: until_unix,
            hold_secs: hold.as_secs(),
            source: "keeprun".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first port from 3000 up that is not in `held`.
    fn first_free(held: &[u16]) -> Option<u16> {
        (3000..=65535).find(|p| !held.contains(p))
    }

    #[test]
    fn two_callers_get_different_ports() {
        let h = Holds::default();
        let hold = Duration::from_secs(300);
        let a = h.take(Some("C:\\src\\a"), hold, first_free).unwrap();
        let b = h.take(None, hold, first_free).unwrap();
        assert_eq!((a.port, b.port), (3000, 3001));
        assert_eq!(a.hold_secs, 300);
        assert_eq!(a.source, "keeprun");
        assert_eq!(h.ports(), vec![3000, 3001]);
        let list = h.list();
        assert_eq!(list[0].label.as_deref(), Some("C:\\src\\a"));
        assert_eq!(list[1].label, None);
    }

    #[test]
    fn holds_end() {
        let h = Holds::default();
        h.take(None, Duration::ZERO, first_free).unwrap();
        assert!(h.ports().is_empty());
        assert_eq!(h.take(None, Duration::ZERO, first_free).unwrap().port, 3000);
    }

    #[test]
    fn holds_are_capped() {
        let h = Holds::default();
        for _ in 0..MAX_HOLDS {
            h.take(None, Duration::from_secs(60), first_free).unwrap();
        }
        assert!(h.take(None, Duration::from_secs(60), first_free).is_err());
    }

    #[test]
    fn labels_are_one_clean_line() {
        assert_eq!(
            clean_label(Some("  a\nb\x1b[31m ")).as_deref(),
            Some("ab[31m")
        );
        assert_eq!(clean_label(Some(" \n ")), None);
        assert_eq!(
            clean_label(Some(&"x".repeat(500))).unwrap().len(),
            MAX_LABEL
        );
    }

    /// The answer RigSweep copies: same keys, so agent instructions work with either.
    #[test]
    fn answer_shape() {
        let h = Holds::default();
        let p = h.take(None, Duration::from_secs(300), first_free).unwrap();
        let v = serde_json::to_value(&p).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["held_until", "hold_secs", "port", "source"]);
    }
}
