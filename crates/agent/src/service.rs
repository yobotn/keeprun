//! Windows service install, uninstall and runtime.

use anyhow::{Context, Result};
use keeprun_core::{Env, Settings};
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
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
    let handle = service_control_handler::register(name, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;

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
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
                0,
                Duration::default(),
            ))?;
            rt.block_on(crate::serve(Arc::new(settings), async move {
                let _ = rx.await;
            }))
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
        Grant::User(u) => Some(u),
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
        let cfg = settings.data_dir.join("config.toml");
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
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(500));
        if service.query_status()?.current_state == ServiceState::Stopped {
            break;
        }
    }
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
    if let Err(e) = std::fs::copy(dir.join("keeprun.exe"), dir.join(SHORT_NAME)) {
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
        service.stop()?;
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(500));
            if service.query_status()?.current_state == ServiceState::Stopped {
                break;
            }
        }
    }
    service.delete()?;
    if settings.env == Env::Prod {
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
