//! Keeprun agent.
//!
//! `keeprun-agent run`        Run in the foreground (development, debugging).
//! `keeprun-agent install`    Install and start the Windows service (needs Administrator).
//! `keeprun-agent uninstall`  Stop and remove the Windows service.
//! `keeprun-agent config`     Print the effective settings.
//! `keeprun-agent set-port`   Change the API port and restart the service.
//! `keeprun-agent service`    Entry point used by the Service Control Manager.

mod acl;
mod api;
mod copies;
mod db;
mod dpapi;
mod eventlog;
mod free_ports;
mod health;
mod job;
mod pipe;
mod port;
mod preflight;
mod pull;
mod runas;
mod service;
mod supervisor;
mod syspath;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use keeprun_core::{Env, Settings};
use std::sync::Arc;
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(name = "keeprun-agent", version, about = "Keeprun agent")]
struct Cli {
    /// Environment: dev or prod. Defaults to KEEPRUN_ENV, then to dev for debug builds and
    /// prod for release builds.
    #[arg(long, global = true)]
    env: Option<Env>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run in the foreground. Ctrl+C stops the agent and every app it started.
    Run,
    /// Install the Windows service. Run from an Administrator terminal.
    Install {
        /// Do not start the service after installing it.
        #[arg(long)]
        no_start: bool,
        /// User (DOMAIN\name) who may use the desktop app. Defaults to the current user.
        #[arg(long, conflicts_with = "no_grant")]
        grant_user: Option<String>,
        /// Grant no user access: used by an MSI repair, which a standard user can start.
        #[arg(long)]
        no_grant: bool,
        /// API port. Saved to the config file. Empty keeps the current port.
        #[arg(long)]
        port: Option<String>,
    },
    /// Change the API port, save it to the config file and restart the service.
    /// Run from an Administrator terminal.
    SetPort {
        port: u16,
        /// Also write the outcome to this file. Used by the desktop app, which cannot read
        /// the output of an elevated process.
        #[arg(long, hide = true)]
        report: Option<std::path::PathBuf>,
    },
    /// Replace the API token and restart the service, so anyone who read the old one loses
    /// access. Run after removing a user from Keeprun Users. Run from an Administrator terminal.
    RotateToken,
    /// Stop and remove the Windows service.
    Uninstall,
    /// Print the effective settings and where they came from.
    Config,
    /// Used by the Windows Service Control Manager. Do not run by hand.
    #[command(hide = true)]
    Service,
    /// Used by the agent to run an app as another account. Do not run by hand.
    #[command(hide = true)]
    ExecAs,
    /// Used by the agent to run Git in an app's folder, with the app's rights. Do not run by
    /// hand.
    #[command(hide = true)]
    Git {
        /// Fast-forward the branch. Without it: only fetch.
        #[arg(long)]
        pull: bool,
        /// The commit of the last finished update.
        #[arg(long)]
        since: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Before the settings are read: the helper needs none, and what it writes shows in the
    // app's log.
    if matches!(cli.cmd, Some(Cmd::ExecAs)) {
        match runas::exec() {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
        }
    }
    if let Some(Cmd::Git { pull, since }) = cli.cmd {
        pull::helper(pull, since);
        return Ok(());
    }
    if let Some(env) = cli.env {
        std::env::set_var("KEEPRUN_ENV", env.as_str());
    }
    let settings = Settings::load()?;

    match cli.cmd.unwrap_or(Cmd::Run) {
        Cmd::Run => {
            init_tracing(&settings, false)?;
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(serve(Arc::new(settings), async {
                let _ = tokio::signal::ctrl_c().await;
            }))
        }
        Cmd::Service => service::run_dispatcher(settings),
        Cmd::ExecAs | Cmd::Git { .. } => unreachable!("handled above"),
        Cmd::Install {
            no_start,
            grant_user,
            no_grant,
            port,
        } => {
            let port = match port.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => Some(p.parse::<u16>().with_context(|| {
                    format!("Port \"{p}\" is not valid. Use a number from 1 to 65535.")
                })?),
                None => None,
            };
            let grant_user = grant_user.filter(|u| !u.trim().is_empty());
            let grant = if no_grant {
                service::Grant::Nobody
            } else {
                match grant_user {
                    Some(u) => service::Grant::User(u),
                    None => service::Grant::CurrentUser,
                }
            };
            service::install(&settings, !no_start, grant, port)
        }
        Cmd::SetPort { port, report } => {
            let result = port::set_port(&settings, port);
            if let Some(path) = report {
                let text = match &result {
                    Ok(()) => "ok".to_string(),
                    Err(e) => format!("{e:#}"),
                };
                let _ = std::fs::write(path, text);
            }
            result
        }
        Cmd::RotateToken => service::rotate_token(&settings),
        Cmd::Uninstall => service::uninstall(&settings),
        Cmd::Config => {
            println!("{}", serde_json::to_string_pretty(&settings)?);
            Ok(())
        }
    }
}

pub fn init_tracing(settings: &Settings, to_file: bool) -> Result<()> {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_new(&settings.log_level)
        .with_context(|| format!("Invalid log_level \"{}\"", settings.log_level))?;
    if to_file {
        std::fs::create_dir_all(&settings.data_dir)?;
        let path = settings.data_dir.join("agent.log");
        rotate(&path);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
    Ok(())
}

/// How large agent.log may be when the agent starts before a new one begins.
const AGENT_LOG_MAX: u64 = 10 * 1024 * 1024;

/// Keep one older log beside a new one, so the agent's own log does not grow forever.
fn rotate(path: &std::path::Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > AGENT_LOG_MAX) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

/// How long open requests may take to finish once the agent is asked to stop. A connection
/// that is only held open must not keep the agent, and every app, from stopping.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Wait for the servers, but not longer than `DRAIN` once `stopped` is set.
async fn drain<T>(
    servers: impl std::future::Future<Output = T>,
    mut stopped: tokio::sync::watch::Receiver<bool>,
) -> Option<T> {
    tokio::select! {
        r = servers => Some(r),
        _ = async {
            let _ = stopped.wait_for(|s| *s).await;
            tokio::time::sleep(DRAIN).await;
        } => None,
    }
}

/// Start the API (on the pipe and the port) and the supervisor, run until `shutdown`
/// resolves, then stop every app.
pub async fn serve(
    settings: Arc<Settings>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    std::fs::create_dir_all(&settings.data_dir)
        .with_context(|| format!("Cannot create data folder {}", settings.data_dir.display()))?;
    let token_path = settings.token_path();
    let (token, new_token) = keeprun_core::token::load_or_create(&token_path)?;
    if new_token && settings.env == Env::Prod {
        if let Err(e) = service::secure_token_file(&token_path, None) {
            let _ = std::fs::remove_file(&token_path);
            return Err(e);
        }
    }

    let sup = supervisor::Supervisor::load(settings.clone())?;
    let state = api::AppState {
        sup: sup.clone(),
        settings: settings.clone(),
        token: token.into(),
    };
    // One agent per environment: a second one stops here, before it starts any app.
    let pipe_name = settings.pipe_name();
    let _instance = pipe::Instance::claim(&pipe_name, settings.env == Env::Prod)
        .context("Cannot check for another agent")?
        .with_context(|| {
            format!(
                "Another {} agent is already running. Stop it first.",
                settings.env
            )
        })?;
    // The pipe is how Keeprun's own clients connect. In prod it admits the accounts that may
    // read the token file; a dev agent admits the developer.
    let me = pipe::own_sid().context("Cannot read the agent's own account")?;
    let sddl = if settings.env == Env::Prod {
        let clients = acl::allowed_sids(&token_path)
            .map(pipe::clients)
            .unwrap_or_else(|e| {
                tracing::error!("only administrators can use the pipe: {e:#}");
                vec![]
            });
        pipe::sddl(&me, &clients)
    } else {
        pipe::sddl(&me, &[])
    };
    // The port, with the token, is for scripts. Keeprun's clients never use it, so a port
    // another program holds only takes that away: the agent and its apps keep running.
    let addr = format!("{}:{}", settings.host, settings.port);
    let tcp = match TcpListener::bind(&addr).await {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!(%addr, "cannot listen on the API port, so scripts cannot reach the agent there: {e}");
            None
        }
    };

    tracing::info!(env = %settings.env, pipe = %pipe_name, %addr, data_dir = %settings.data_dir.display(), "Keeprun agent listening");
    for src in &settings.sources {
        tracing::debug!(file = %src.display(), "config loaded");
    }
    // Only after the instance is claimed, so a second agent never starts apps.
    sup.autostart()?;
    sup.watch_copies();
    sup.watch_health();
    sup.watch_updates();

    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown.await;
        let _ = stop.send(true);
    });
    let until_stop = |mut rx: tokio::sync::watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|s| *s).await;
    };
    let router = api::router(state);
    // Another program may hold the pipe's name, e.g. one started while the service was
    // stopped. The apps keep running and the agent takes the name once it is free.
    let on_pipe = {
        let router = router.clone();
        let stopped = stopped.clone();
        async move {
            let mut warned = false;
            let listener = loop {
                match pipe::PipeListener::bind(&pipe_name, &sddl) {
                    Ok(l) => break l,
                    Err(e) => {
                        if !warned {
                            tracing::error!(pipe = %pipe_name, "another program holds the pipe, so Keeprun's clients cannot connect; retrying: {e}");
                            warned = true;
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {}
                            _ = until_stop(stopped.clone()) => return Ok(()),
                        }
                    }
                }
            };
            if warned {
                tracing::info!(pipe = %pipe_name, "the pipe is Keeprun's again");
            }
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<pipe::Caller>(),
            )
            .with_graceful_shutdown(until_stop(stopped))
            .await
        }
    };
    let on_tcp = async {
        match tcp {
            Some(l) => {
                axum::serve(l, router)
                    .with_graceful_shutdown(until_stop(stopped.clone()))
                    .await
            }
            None => {
                until_stop(stopped.clone()).await;
                Ok(())
            }
        }
    };
    let ended = drain(async { tokio::join!(on_pipe, on_tcp) }, stopped.clone()).await;
    tracing::info!("shutting down, stopping apps");
    sup.stop_all().await;
    if let Some((a, b)) = ended {
        a?;
        b?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;

    /// Anyone on the computer can open the port and hold it. That must not hold the stop.
    #[tokio::test]
    async fn a_held_connection_does_not_block_the_stop() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let mut rx = stopped.clone();
        let server = async move {
            axum::serve(listener, axum::Router::new())
                .with_graceful_shutdown(async move {
                    let _ = rx.wait_for(|s| *s).await;
                })
                .await
        };
        let ended = tokio::spawn(drain(server, stopped));
        let mut held = tokio::net::TcpStream::connect(addr).await.unwrap();
        held.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = Instant::now();
        stop.send(true).unwrap();
        let r = tokio::time::timeout(DRAIN + Duration::from_secs(3), ended).await;
        assert!(r.expect("the stop hangs").unwrap().is_none());
        assert!(asked.elapsed() >= DRAIN);
        drop(held);
    }

    #[test]
    fn a_large_agent_log_starts_over_once() {
        let path = std::env::temp_dir().join(format!("keeprun-agent-{}.log", std::process::id()));
        let old = path.with_extension("log.1");
        std::fs::write(&path, "short").unwrap();
        rotate(&path);
        assert!(path.exists() && !old.exists());
        std::fs::File::create(&path)
            .unwrap()
            .set_len(AGENT_LOG_MAX + 1)
            .unwrap();
        rotate(&path);
        assert!(!path.exists() && old.exists());
        let _ = std::fs::remove_file(old);
    }
}
