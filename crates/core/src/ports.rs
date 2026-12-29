//! Ports an app listens on, against the port it is set to. Keeprun sets PORT, but an
//! app can ignore them: `next start -p 3000` listens on 3000 whatever PORT says, and a server
//! bound to 127.0.0.1 is out of reach of the rest of the network. Keeprun cannot change that
//! from outside, so it says so and writes a prompt a coding agent can fix it with.

use crate::model::{AppState, AppView, Pinned, PortKind, RunPhase};
use std::net::{IpAddr, UdpSocket};
use std::path::Path;

/// How an app should take its port and address, for a coding agent. Also in the note
/// `keeprun agent-setup` writes.
pub const CONVENTION: &str = "\
- Read the port from the PORT environment variable, with 3000 (or the framework's usual \
port) as the default. Never fix a port in package.json scripts, start scripts or code: \
`next start -p 3000` ignores PORT.
- Read the address to listen on from HOST, with 0.0.0.0 as the default, so other computers \
on the network can open the app. 127.0.0.1 or localhost only when HOST says so.
- When the port is taken, stop with a clear error. Do not move to another port by yourself.
";

/// The app listens, but not on `wanted`. No ports yet means it is still starting.
pub fn mismatch(wanted: Option<u16>, listening: &[u16]) -> bool {
    wanted.is_some_and(|w| !listening.is_empty() && !listening.contains(&w))
}

/// What fixes the app to a port other than `wanted`: its command, or the npm script it runs.
/// E.g. `the "start" script in package.json: next start -H 0.0.0.0 -p 3000`.
pub fn pinned_by(cwd: &Path, command: &str, wanted: u16) -> Option<Pinned> {
    let other = |text: &str| crate::detect::port_in(text).is_some_and(|p| p != wanted);
    if other(command) {
        return Some(Pinned {
            script: None,
            text: command.to_string(),
        });
    }
    let (name, body) = crate::build::npm_script_named(cwd, command)?;
    other(&body).then_some(Pinned {
        script: Some(name),
        text: body,
    })
}

/// Whether other computers can reach a socket bound to `addr`.
pub fn reachable(addr: IpAddr) -> bool {
    !addr.is_loopback()
}

/// The address other computers on the network reach this one at: the source address of the
/// default route. Connecting a UDP socket only looks up the route; nothing is sent.
pub fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("1.1.1.1:80").ok()?;
    let ip = s.local_addr().ok()?.ip();
    usable(ip).then_some(ip)
}

/// An address worth showing in a URL: not loopback, unspecified or link-local (169.254.x.x,
/// which Windows gives an adapter without a network).
pub fn usable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !v.is_loopback() && !v.is_unspecified() && !v.is_link_local(),
        IpAddr::V6(v) => {
            !v.is_loopback() && !v.is_unspecified() && (v.segments()[0] & 0xffc0) != 0xfe80
        }
    }
}

/// `http://192.168.1.20:3000`, with brackets around an IPv6 address.
pub fn url(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v) => format!("http://{v}:{port}"),
        IpAddr::V6(v) => format!("http://[{v}]:{port}"),
    }
}

/// Programs that are databases, by executable name without ".exe".
const DATABASES: &[&str] = &[
    "postgres",
    "pg_ctl",
    "mysqld",
    "mariadbd",
    "mongod",
    "redis-server",
    "memurai",
    "sqlservr",
    "clickhouse",
    "influxd",
    "cockroach",
    "valkey-server",
    "keydb-server",
    "etcd",
];

fn stem(process: &str) -> String {
    let p = process.to_ascii_lowercase();
    p.strip_suffix(".exe").map(str::to_string).unwrap_or(p)
}

/// Whether `process`, e.g. "postgres.exe", is a database server.
pub fn is_database(process: &str) -> bool {
    DATABASES.contains(&stem(process).as_str())
}

/// The app's own port among `uses` (port, process): `wanted` when it listens there, else the
/// lowest port that is not a database's. A database's port is never the app's: an app that
/// starts its own Postgres opens that port long before its own.
pub fn pick_main(wanted: Option<u16>, uses: &[(u16, &str)]) -> Option<u16> {
    if let Some(w) = wanted.filter(|w| uses.iter().any(|(p, _)| p == w)) {
        return Some(w);
    }
    uses.iter()
        .filter(|(_, name)| !is_database(name))
        .map(|(p, _)| *p)
        .min()
}

/// What a port held by `process` is for, given the app's own port and the process holding it.
pub fn kind(port: u16, process: &str, main: Option<(u16, &str)>) -> PortKind {
    match main {
        Some((m, _)) if m == port => PortKind::App,
        _ if is_database(process) => PortKind::Database,
        Some((_, owner)) if !process.is_empty() && stem(owner) == stem(process) => {
            PortKind::Internal
        }
        _ => PortKind::Other,
    }
}

/// The port to open a running app at: its own port, or for an agent before 0.7.2, the first.
/// While it is starting, building or compiling and the agent names no port, None: the ports open then
/// are often a build tool's, such as a Next.js build worker, not the app's.
pub fn main_port(app: &AppView) -> Option<u16> {
    let s = app
        .stats
        .as_ref()
        .filter(|_| app.state == AppState::Running)?;
    if s.main_port.is_none() && app.phase.is_some_and(RunPhase::is_busy) {
        return None;
    }
    s.main_port.or_else(|| s.ports.first().copied())
}

/// The app's own port, when only this computer can open it. Empty otherwise.
pub fn local_only(app: &AppView) -> Vec<u16> {
    match (main_port(app), &app.stats) {
        (Some(p), Some(s)) if s.local_only.contains(&p) => vec![p],
        _ => vec![],
    }
}

/// The URL other computers on the network open a running app at. Empty when its port is
/// open only on this computer, or the computer has no network address.
pub fn lan_urls(app: &AppView) -> Vec<String> {
    let (Some(p), Some(s)) = (main_port(app), &app.stats) else {
        return vec![];
    };
    match s.lan_ip {
        Some(ip) if !s.local_only.contains(&p) => vec![url(ip, p)],
        _ => vec![],
    }
}

/// The other ports of a running app, one line each, e.g. "54320 database (postgres.exe)".
pub fn other_ports_text(app: &AppView) -> Vec<String> {
    let Some(s) = app
        .stats
        .as_ref()
        .filter(|_| app.state == AppState::Running)
    else {
        return vec![];
    };
    s.uses
        .iter()
        .filter(|u| u.kind != PortKind::App)
        .map(|u| {
            let what = match u.kind {
                PortKind::Database => "database",
                PortKind::Internal => "internal port of the app",
                _ => "other",
            };
            match u.process.as_str() {
                "" => format!("{} {what} (PID {})", u.port, u.pid),
                name => format!("{} {what} ({name}, PID {})", u.port, u.pid),
            }
        })
        .collect()
}

/// One line on what is wrong with the port or address, for a terminal. None when nothing is.
pub fn problem_text(app: &AppView) -> Option<String> {
    let mut parts = vec![];
    if let Some(m) = &app.port_mismatch {
        let listening: Vec<String> = m.listening.iter().map(u16::to_string).collect();
        let mut s = format!(
            "PORT is {}, but the app listens on {}",
            m.wanted,
            listening.join(", ")
        );
        if let Some(by) = &m.pinned_by {
            s.push_str(&format!(", set by {by}"));
        }
        parts.push(s);
    }
    if !local_only(app).is_empty() {
        parts.push("it listens only on this computer (127.0.0.1)".into());
    }
    (!parts.is_empty()).then(|| {
        let mut s = parts.join("; ");
        s[..1].make_ascii_uppercase();
        s
    })
}

/// Text for a coding agent when the app ignores its port, or listens only on this computer.
/// None when neither is the case.
pub fn fix_prompt(app: &AppView) -> Option<String> {
    let mismatch = app.port_mismatch.as_ref();
    let local = local_only(app);
    if mismatch.is_none() && local.is_empty() {
        return None;
    }
    let spec = &app.spec;
    let id = &spec.id;
    let mut p = format!(
        "My app \"{}\" runs in Keeprun, a Windows service that starts it with the PORT \
         environment variable set. ",
        spec.name
    );
    p.push_str(match (mismatch.is_some(), local.is_empty()) {
        (true, true) => "It does not listen on the port Keeprun gives it.",
        (false, _) => {
            "It listens only on this computer, so nobody else on the network can open it."
        }
        (true, false) => {
            "It does not listen on the port Keeprun gives it, and it listens only on this \
             computer, so nobody else on the network can open it."
        }
    });
    p.push_str(" Fix it in the project, so Keeprun decides the port and address.\n\n");
    p.push_str(&format!("Folder: {}\n", spec.cwd.display()));
    p.push_str(&format!("Command: {}\n", spec.command));
    if let Some(m) = mismatch {
        let listening: Vec<String> = m.listening.iter().map(u16::to_string).collect();
        p.push_str(&format!(
            "PORT is {}, but the app listens on {}.\n",
            m.wanted,
            listening.join(", ")
        ));
        if let Some(by) = &m.pinned_by {
            p.push_str(&format!("The other port comes from {by}\n"));
        }
    }
    if !local.is_empty() {
        let ports: Vec<String> = local.iter().map(u16::to_string).collect();
        p.push_str(&format!(
            "It listens on port {} at 127.0.0.1 or ::1 only, not at 0.0.0.0.\n",
            ports.join(", ")
        ));
    }
    p.push_str("\nThe convention to follow:\n");
    p.push_str(CONVENTION);
    p.push_str(&format!(
        "\nKeep the change small: the start command, scripts or server setup that decide the port \
         and address. Then check it:\n\
         - `keeprun restart {id}` restarts the app and prints the URL it listens on\n\
         - `keeprun status {id}` says whether the port and address are right now\n\
         Do not start the app yourself, and do not change its settings in Keeprun.\n"
    ));
    Some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn mismatch_waits_for_a_port() {
        assert!(!mismatch(Some(676), &[]));
        assert!(!mismatch(Some(676), &[676, 9229]));
        assert!(mismatch(Some(676), &[3000]));
        assert!(!mismatch(None, &[3000]));
    }

    #[test]
    fn pinned_by_names_the_script() {
        let d = std::env::temp_dir().join(format!("kr-ports-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("package.json"),
            r#"{"scripts":{"start":"next start -H 0.0.0.0 -p 3000","dev":"next dev"}}"#,
        )
        .unwrap();
        let npm = r#""C:\Program Files\nodejs\npm.cmd" run start"#;
        assert_eq!(
            pinned_by(&d, npm, 676).map(|p| p.to_string()).as_deref(),
            Some("the \"start\" script in package.json: next start -H 0.0.0.0 -p 3000")
        );
        // Pinned to the port it is set to: nothing to fix.
        assert_eq!(pinned_by(&d, npm, 3000), None);
        assert_eq!(pinned_by(&d, "npm run dev", 676), None);
        assert_eq!(
            pinned_by(&d, "node server.js --port 4000", 676)
                .map(|p| p.to_string())
                .as_deref(),
            Some("the command: node server.js --port 4000")
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn main_port_and_kinds() {
        let uses = [
            (54320, "postgres.exe"),
            (676, "node.exe"),
            (50243, "node.exe"),
        ];
        assert_eq!(pick_main(Some(676), &uses), Some(676));
        // Not on its port: the lowest port that is not the database's.
        assert_eq!(pick_main(Some(3000), &uses), Some(676));
        // Only the database listens yet: the app has no port of its own so far.
        assert_eq!(pick_main(Some(676), &[(54320, "postgres.exe")]), None);
        assert_eq!(pick_main(None, &[(5432, "postgres.exe")]), None);
        assert_eq!(pick_main(Some(676), &[]), None);
        let main = Some((676, "node.exe"));
        assert_eq!(kind(676, "node.exe", main), PortKind::App);
        assert_eq!(kind(54320, "postgres.exe", main), PortKind::Database);
        assert_eq!(kind(50243, "node.exe", main), PortKind::Internal);
        assert_eq!(kind(9000, "caddy.exe", main), PortKind::Other);
        assert_eq!(kind(9000, "", main), PortKind::Other);
    }

    #[test]
    fn no_url_guessed_while_starting() {
        let mut app: AppView = serde_json::from_value(serde_json::json!({
            "id": "web", "name": "web", "cwd": "C:\\apps\\web",
            "command": "start.cmd", "state": "running", "pid": 1, "exit_code": null,
            "started_at": null, "next_restart_at": null,
            "stats": {"cpu_percent": 1.0, "memory_bytes": 1, "processes": 2, "ports": [61708]}
        }))
        .unwrap();
        // A build worker's port while the app, set to 3000, still builds: no URL.
        app.phase = Some(RunPhase::Starting);
        assert_eq!(main_port(&app), None);
        app.phase = Some(RunPhase::Building);
        assert_eq!(main_port(&app), None);
        app.phase = Some(RunPhase::Compiling);
        assert_eq!(main_port(&app), None);
        // Once the agent names the app's own port, a recompile keeps the URL.
        app.stats.as_mut().unwrap().main_port = Some(3000);
        assert_eq!(main_port(&app), Some(3000));
        // An older agent without phases: the first port, as before.
        app.phase = None;
        app.stats.as_mut().unwrap().main_port = None;
        assert_eq!(main_port(&app), Some(61708));
    }

    #[test]
    fn usable_addresses() {
        assert!(usable(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))));
        assert!(!usable(IpAddr::V4(Ipv4Addr::new(169, 254, 83, 107))));
        assert!(!usable(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!usable(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(!usable("fe80::1".parse().unwrap()));
        assert!(usable("2001:db8::5".parse().unwrap()));
        assert!(!reachable(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(reachable(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert_eq!(
            url("2001:db8::5".parse().unwrap(), 80),
            "http://[2001:db8::5]:80"
        );
    }
}
