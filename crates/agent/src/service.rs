//! Windows service install, uninstall and runtime.

use anyhow::{Context, Result};
use keeprun_core::{Env, Settings};
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

static SETTINGS: OnceLock<Settings> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

pub fn run_dispatcher(settings: Settings) -> Result<()> {
    let name = settings.service_name();
    let _ = SETTINGS.set(settings);
    service_dispatcher::start(name, ffi_service_main)
        .context("Cannot connect to the Service Control Manager. Use `keeprun-agent run` to run in a terminal.")
}

fn service_main(_args: Vec<OsString>) {
    let Some(settings) = SETTINGS.get().cloned() else {
        return;
    };
    if let Err(e) = run_service(settings) {
        tracing::error!("service failed: {e:#}");
    }
}

fn run_service(settings: Settings) -> Result<()> {
    let name = settings.service_name();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let tx = std::sync::Mutex::new(Some(tx));
    // The handler reports with the handle its own registration returns.
    let reporter: Arc<OnceLock<ServiceStatusHandle>> = Arc::default();
    let reports = reporter.clone();
    let handle = service_control_handler::register(name, move |control| match control {
        ServiceControl::Stop | ServiceControl::Preshutdown => {
            // Say so before returning: `net stop`, which the installers wait on, gives up on a
            // service that still shows as running.
            if let Some(h) = reports.get() {
                stop_pending(h);
            }
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let _ = reporter.set(handle);

    let status = |state: ServiceState, accept: ServiceControlAccept, code: u32, wait: Duration| {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: wait,
            process_id: None,
        }
    };

    // Tell the SCM the agent is starting before the data folder is secured, which can take
    // a few seconds on a large logs folder: installers and `net start` wait for this.
    handle.set_service_status(status(
        ServiceState::StartPending,
        ServiceControlAccept::empty(),
        0,
        Duration::from_secs(60),
    ))?;

    let prepared = (|| -> Result<Settings> {
        // Before any file in the data folder is opened, the log included.
        let secured = secure_state(&settings);
        // A config file another user planted was read with the settings: read them again.
        let settings = match &secured {
            Ok(removed) if !removed.is_empty() => Settings::load()?,
            _ => settings,
        };
        crate::init_tracing(&settings, true)?;
        match secured {
            Ok(removed) => {
                for p in &removed {
                    tracing::warn!(path = %p.display(), "removed from the data folder: another user created it, or it is a link");
                }
            }
            // Keep the apps running, as before this check existed, and say why it failed.
            Err(e) => tracing::error!(
                "Cannot secure the data folder, so other users may change files in it: {e:#}"
            ),
        }
        crate::job::ensure_hidden_console();
        Ok(settings)
    })();
    let settings = match prepared {
        Ok(s) => s,
        Err(e) => {
            handle.set_service_status(status(
                ServiceState::Stopped,
                ServiceControlAccept::empty(),
                1,
                Duration::default(),
            ))?;
            return Err(e);
        }
    };

    // Every exit path below reports Stopped, so the SCM never shows a dead agent as running.
    let result = tokio::runtime::Runtime::new()
        .map_err(anyhow::Error::from)
        .and_then(|rt| {
            handle.set_service_status(status(
                ServiceState::Running,
                // Preshutdown, not shutdown: Windows gives the latter about 5 seconds, less
                // than an app may take to stop.
                ServiceControlAccept::STOP | ServiceControlAccept::PRESHUTDOWN,
                0,
                Duration::default(),
            ))?;
            rt.block_on(async {
                let serve = crate::serve(Arc::new(settings), async move {
                    let _ = rx.await;
                });
                // Every report raises the checkpoint, so whoever waits sees progress.
                let progress = async {
                    loop {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        if CHECKPOINT.load(Ordering::SeqCst) > 0 {
                            stop_pending(&handle);
                        }
                    }
                };
                tokio::select! {
                    r = serve => r,
                    _ = progress => unreachable!("reports until the agent has stopped"),
                }
            })
        });

    // ERROR_SERVICE_SPECIFIC_ERROR style exit: 1 means the agent failed. Details are in agent.log.
    let code = if result.is_ok() { 0 } else { 1 };
    handle.set_service_status(status(
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        code,
        Duration::default(),
    ))?;
    result
}

/// How often the agent has reported that it is stopping. 0 while it runs.
static CHECKPOINT: AtomicU32 = AtomicU32::new(0);

/// How long Windows waits for the agent when the computer shuts down: the stop timeout of the
/// apps, and twice that for a running task.
const PRESHUTDOWN: Duration = Duration::from_secs(60);

fn stop_pending(handle: &ServiceStatusHandle) {
    let _ = handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::StopPending,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: CHECKPOINT.fetch_add(1, Ordering::SeqCst) + 1,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    });
}

/// Wait until a service that was asked to stop has stopped. Starting it before that fails, and
/// the agent would then stay stopped.
fn wait_stopped(service: &windows_service::service::Service) -> Result<()> {
    let deadline = std::time::Instant::now() + PRESHUTDOWN + Duration::from_secs(30);
    while service.query_status()?.current_state != ServiceState::Stopped {
        if std::time::Instant::now() > deadline {
            anyhow::bail!(
                "The agent service did not stop in time. See agent.log in the data folder, then \
                 start the service again: net start KeeprunAgent"
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

/// Who `install` gives access to the agent.
pub enum Grant {
    /// The user running the install (not LocalSystem, as under an MSI).
    CurrentUser,
    User(String),
    Nobody,
}

pub fn install(settings: &Settings, start: bool, grant: Grant, port: Option<u16>) -> Result<()> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context(
        "Cannot open the Service Control Manager. Run this command from an Administrator terminal.",
    )?;

    ensure_users_group();
    // The UI runs non-elevated, where UAC hides Administrators membership, so the user who
    // installs gets read access directly (works at once) and through the group (survives
    // reinstall and can be managed with `net localgroup`).
    let user = match grant {
        Grant::CurrentUser => current_user(),
        Grant::User(u) => named_user(u),
        Grant::Nobody => None,
    }
    .filter(|u| !is_machine_account(u));
    let removed = secure_state(settings)?;
    for p in &removed {
        println!(
            "Removed {}: another user created it, or it is a link.",
            p.display()
        );
    }
    let settings = &if removed.is_empty() {
        settings.clone()
    } else {
        Settings::load()?
    };
    if settings.env == Env::Prod {
        let cfg = settings.writable_config_path();
        if !cfg.exists() {
            std::fs::write(&cfg, include_str!("../../../config/prod.toml"))?;
            println!("Wrote default config to {}", cfg.display());
        }
        share_config(&cfg)?;
    }
    let mut settings = settings.clone();
    if let Some(port) = port.filter(|p| *p != settings.port) {
        crate::port::ensure_free(&settings, port)?;
        let path = crate::port::write(&settings, port)?;
        println!("Saved port {port} to {}.", path.display());
        settings.port = port;
    }
    let settings = &settings;

    let token_path = settings.token_path();
    keeprun_core::token::load_or_create(&token_path)?;
    if let Some(u) = &user {
        add_to_users_group(u);
    }
    if let Err(e) = secure_token_file(&token_path, user.as_deref()) {
        // Never leave a token behind that more users can read than intended.
        let _ = std::fs::remove_file(&token_path);
        return Err(e);
    }

    let exe = std::env::current_exe()?;
    let info = ServiceInfo {
        name: settings.service_name().into(),
        display_name: match settings.env {
            Env::Prod => "Keeprun Agent".into(),
            Env::Dev => "Keeprun Agent (dev)".into(),
        },
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec![
            "service".into(),
            "--env".into(),
            settings.env.as_str().into(),
        ],
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let service = match manager.open_service(settings.service_name(), access) {
        Ok(existing) => {
            // Upgrade or repair: keep the service, refresh its configuration.
            existing
                .change_config(&info)
                .context("Cannot update the existing service")?;
            println!(
                "Updated service {} ({} environment).",
                settings.service_name(),
                settings.env
            );
            existing
        }
        Err(_) => {
            let created = manager
                .create_service(&info, access)
                .with_context(|| format!("Cannot create service {}.", settings.service_name()))?;
            println!(
                "Installed service {} ({} environment).",
                settings.service_name(),
                settings.env
            );
            created
        }
    };
    let _ = service
        .set_description("Runs and supervises internal apps. Managed by the Keeprun UI and CLI.");

    // If the agent itself crashes, Windows restarts it: 5s, 10s, then every 30s.
    let restart = |s| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(s),
    };
    let actions = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart(5), restart(10), restart(30)]),
    };
    if let Err(e) = service.update_failure_actions(actions) {
        eprintln!("Warning: could not set service recovery actions: {e}");
    }
    let _ = service.set_failure_actions_on_non_crash_failures(true);
    if let Err(e) = service.set_preshutdown_timeout(PRESHUTDOWN) {
        eprintln!("Warning: could not set how long Windows waits at shutdown: {e}");
    }

    if settings.env == Env::Prod {
        if let Err(e) = crate::eventlog::install() {
            eprintln!("Warning: could not register with the Windows Event Log: {e}");
        }
    }

    // Installed builds put the CLI next to the agent. Make `keeprun` work in any new terminal.
    if settings.env == Env::Prod {
        if let Some(dir) = std::env::current_exe()?
            .parent()
            .filter(|d| d.join("keeprun.exe").is_file())
        {
            match crate::syspath::add(dir) {
                Ok(true) => println!(
                    "Added {} to PATH. Open a new terminal to use `keeprun`.",
                    dir.display()
                ),
                Ok(false) => {}
                Err(e) => eprintln!("Warning: {e:#}"),
            }
            add_short_name(dir);
        }
    }

    // An upgrade asks the old agent to stop first, and its apps can take a while.
    if start && service.query_status()?.current_state == ServiceState::StopPending {
        wait_stopped(&service)?;
    }
    if start && service.query_status()?.current_state == ServiceState::Stopped {
        service
            .start::<&str>(&[])
            .context("Service installed but did not start. Check agent.log in the data folder.")?;
        println!("Started. API at {}", settings.base_url());
    }
    Ok(())
}

/// Restart the installed service if it is running. Returns false when it is not installed
/// or not running.
pub fn restart_if_running(settings: &Settings) -> Result<bool> {
    let Ok(manager) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
    else {
        return Ok(false);
    };
    let Ok(service) = manager.open_service(
        settings.service_name(),
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::START,
    ) else {
        return Ok(false);
    };
    if service.query_status()?.current_state != ServiceState::Running {
        return Ok(false);
    }
    service.stop().context(
        "Cannot stop the agent service. Run this command from an Administrator terminal.",
    )?;
    wait_stopped(&service)?;
    service
        .start::<&str>(&[])
        .context("The agent service did not start. Check agent.log in the data folder.")?;
    Ok(true)
}

/// `keeprun-agent rotate-token`: replace the API token and restart the service. Everyone who
/// read the old token loses access; members of Keeprun Users read the new one. Run after
/// removing someone from the group, which on its own does not take away a token they read.
pub fn rotate_token(settings: &Settings) -> Result<()> {
    let path = settings.token_path();
    if path.exists() {
        std::fs::remove_file(&path).with_context(|| {
            format!(
                "Cannot replace {}. Run this command from an Administrator terminal.",
                path.display()
            )
        })?;
    }
    keeprun_core::token::load_or_create(&path)?;
    if settings.env == Env::Prod {
        if let Err(e) = secure_token_file(&path, None) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
    }
    println!("Wrote a new token to {}.", path.display());
    match restart_if_running(settings)? {
        true => println!("Restarted the agent: the old token no longer works."),
        false => println!("The service is not running. It uses the new token when it starts."),
    }
    println!(
        "Only members of {USERS_GROUP} can read the new token. Restart the desktop app to use it."
    );
    Ok(())
}

const USERS_GROUP: &str = "Keeprun Users";

fn current_user() -> Option<String> {
    let u = std::env::var("USERNAME").ok()?;
    Some(match std::env::var("USERDOMAIN") {
        Ok(d) => format!(r"{d}\{u}"),
        Err(_) => u,
    })
}

/// The account to grant, as `DOMAIN\name`. The MSI passes the SID of the user who installs: the
/// name alone could be another account's, a local one with the same name as a domain one. A SID
/// Windows cannot name is skipped, so it does not fail the install.
fn named_user(u: String) -> Option<String> {
    if !u.starts_with("S-1-") {
        return Some(u);
    }
    // LocalSystem, as under Intune or SCCM, whatever Windows calls it in its language.
    if u == "S-1-5-18" {
        return None;
    }
    let name = crate::pipe::account_name(&u);
    if name.is_none() {
        eprintln!("Warning: Windows cannot name the account {u}, so it was given no access. Add the user to {USERS_GROUP}.");
    }
    name
}

/// SYSTEM and computer accounts (`NAME$`) appear when an MSI runs the install as LocalSystem.
fn is_machine_account(u: &str) -> bool {
    u.ends_with('$')
        || u.eq_ignore_ascii_case("SYSTEM")
        || u.to_ascii_uppercase().ends_with(r"\SYSTEM")
}

fn net(args: &[&str]) -> bool {
    std::process::Command::new(crate::job::system_tool("net.exe"))
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn ensure_users_group() {
    if !net(&["localgroup", USERS_GROUP]) {
        net(&[
            "localgroup",
            USERS_GROUP,
            "/add",
            "/comment:Can use the Keeprun desktop app and CLI.",
        ]);
    }
}

fn add_to_users_group(user: &str) {
    // Fails harmlessly when the user is already a member.
    net(&["localgroup", USERS_GROUP, user, "/add"]);
}

/// `kr`, the short name of the CLI that coding agents are told to use.
const SHORT_NAME: &str = "kr.exe";

/// Put `kr.exe`, a copy of the CLI, next to `keeprun.exe`. Every install and upgrade copies it
/// again, so it always matches. Skipped when another `kr` is on PATH: it would win or lose
/// depending on PATH order, and run the wrong tool either way.
fn add_short_name(dir: &std::path::Path) {
    let other = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .filter(|d| !d.as_os_str().is_empty() && !same_dir(d, dir))
            .flat_map(|d| ["kr.exe", "kr.cmd", "kr.bat"].map(|f| d.join(f)))
            .find(|p| p.is_file())
    });
    if let Some(p) = other {
        eprintln!(
            "Warning: {} is another `kr` on PATH, so Keeprun did not add its own. Use `keeprun` instead.",
            p.display()
        );
        return;
    }
    // A running program can be renamed but not written over: a coding agent may have
    // `kr mcp` open. The installer removes the old file next time.
    let short = dir.join(SHORT_NAME);
    let copy = || std::fs::copy(dir.join("keeprun.exe"), &short);
    let copied = copy().or_else(|_| {
        let aside = dir.join(format!("kr-{}.tmp.old", std::process::id()));
        std::fs::rename(&short, aside).and_then(|_| copy())
    });
    if let Err(e) = copied {
        eprintln!("Warning: could not add kr.exe, the short name of keeprun.exe: {e}");
    }
}

fn same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    let key = |p: &std::path::Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    key(a) == key(b)
}

pub fn uninstall(settings: &Settings) -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context(
        "Cannot open the Service Control Manager. Run this command from an Administrator terminal.",
    )?;
    let service = manager.open_service(
        settings.service_name(),
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    );
    let Ok(service) = service else {
        println!(
            "Service {} is not installed. Nothing to remove.",
            settings.service_name()
        );
        return Ok(());
    };

    if service.query_status()?.current_state != ServiceState::Stopped {
        if service.query_status()?.current_state != ServiceState::StopPending {
            service.stop()?;
        }
        wait_stopped(&service)?;
    }
    service.delete()?;
    if settings.env == Env::Prod {
        crate::eventlog::uninstall();
        if let Some(dir) = std::env::current_exe()?.parent() {
            let _ = crate::syspath::remove(dir);
            let _ = std::fs::remove_file(dir.join(SHORT_NAME));
        }
    }
    println!(
        "Removed service {}. Data in {} was kept.",
        settings.service_name(),
        settings.data_dir.display()
    );
    Ok(())
}

/// Protect the prod data folder (and the folder the config moves it to) before the agent
/// trusts anything in it. Returns what was removed. Dev data is the developer's own.
pub fn secure_state(settings: &Settings) -> Result<Vec<std::path::PathBuf>> {
    if settings.env != Env::Prod {
        return Ok(vec![]);
    }
    let readers: &[&str] = if net(&["localgroup", USERS_GROUP]) {
        &[USERS_GROUP]
    } else {
        &[]
    };
    let home = Settings::prod_home();
    let mut removed = crate::acl::secure_data_dir(&home, readers, true)?;
    if !same_dir(&home, &settings.data_dir) {
        removed.extend(crate::acl::secure_data_dir(
            &settings.data_dir,
            readers,
            false,
        )?);
    }
    let cfg = home.join("config.toml");
    if cfg.is_file() {
        share_config(&cfg)?;
    }
    Ok(removed)
}

/// Let every local user read the config file: the desktop app and CLI read the port from it,
/// also for a user whose Keeprun Users membership applies only from their next sign-in. It
/// holds no secrets. Read only: nobody but administrators can change it.
fn share_config(cfg: &Path) -> Result<()> {
    let o = std::process::Command::new(crate::job::system_tool("icacls.exe"))
        .arg(cfg)
        .args(["/grant", "*S-1-5-32-545:R"])
        .output()
        .context("Cannot run icacls")?;
    if !o.status.success() {
        anyhow::bail!(
            "Cannot let users read {}: {}",
            cfg.display(),
            String::from_utf8_lossy(&o.stdout).trim()
        );
    }
    Ok(())
}

/// Limit the token file to SYSTEM, Administrators, the Keeprun Users group and, optionally,
/// one extra user (the UI user).
pub fn secure_token_file(path: &Path, extra_user: Option<&str>) -> Result<()> {
    let mut args: Vec<String> = vec![
        path.display().to_string(),
        "/inheritance:r".into(),
        "/grant:r".into(),
        "*S-1-5-18:F".into(),
        "/grant:r".into(),
        "*S-1-5-32-544:F".into(),
    ];
    if net(&["localgroup", USERS_GROUP]) {
        args.push("/grant:r".into());
        args.push(format!("{USERS_GROUP}:R"));
    }
    if let Some(u) = extra_user {
        args.push("/grant:r".into());
        args.push(format!("{u}:R"));
    }
    // A token readable by every local user would give them full control of the agent.
    let o = std::process::Command::new(crate::job::system_tool("icacls.exe"))
        .args(&args)
        .output()
        .context("Cannot run icacls")?;
    if !o.status.success() {
        anyhow::bail!(
            "Cannot restrict access to {}: {}",
            path.display(),
            String::from_utf8_lossy(&o.stdout).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sid_is_granted_by_its_full_name() {
        let me = crate::pipe::own_sid().unwrap();
        let name = named_user(me).unwrap();
        assert!(name.contains('\\'), "{name}");
        assert_eq!(named_user("S-1-5-18".into()), None);
        assert_eq!(named_user("S-1-5-21-1-2-3-4".into()), None);
        assert_eq!(named_user(r"CORP\ann".into()).unwrap(), r"CORP\ann");
    }
}
