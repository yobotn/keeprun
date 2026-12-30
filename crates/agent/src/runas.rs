//! Run an app as another account than LocalSystem.
//!
//! The agent cannot do it with a plain process start, and an app with fewer rights must not
//! share the agent's hidden console, where it could send Ctrl+Break to the agent and to other
//! apps. So the agent starts itself as a small helper, `keeprun-agent exec-as`, in the app's
//! job and with a console of its own. The helper signs in as the account, starts the command
//! and ends with its exit code. What to run comes over stdin, never in the arguments, which
//! every user can read. When stdin closes, the helper asks the command to stop.
//!
//! There is no way back to LocalSystem: when the sign-in fails, nothing is started.

use crate::{acl, job};
use anyhow::{bail, Context, Result};
use keeprun_core::account;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Read};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, SetHandleInformation, ERROR_ACCESS_DENIED, HANDLE, HANDLE_FLAG_INHERIT,
};
use windows::Win32::NetworkManagement::NetManagement::SERVICE_ACCOUNT_PASSWORD;
use windows::Win32::Security::{
    GetTokenInformation, ImpersonateLoggedOnUser, LogonUserW, RevertToSelf, TokenUser,
    LOGON32_LOGON_SERVICE, LOGON32_PROVIDER_DEFAULT, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    GetStdHandle, SetConsoleCtrlHandler, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};
use windows::Win32::UI::Shell::{LoadUserProfileW, PROFILEINFOW};

/// What the helper is told to run.
#[derive(Serialize, Deserialize)]
pub struct Launch {
    pub account: String,
    pub cwd: PathBuf,
    pub command: String,
    /// Laid over the account's own environment.
    pub vars: BTreeMap<String, String>,
    /// Left out of the account's own environment.
    pub drop: Vec<String>,
}

/// A signed-in account.
pub struct Token(HANDLE);

// A token handle is a kernel object handle, safe to use from any thread.
unsafe impl Send for Token {}
unsafe impl Sync for Token {}

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Sign in as a service. Neither kind of account has a password to give: Windows takes none
/// for the built-in ones, and looks a managed account's up in the directory by itself.
fn logon(name: &str) -> Result<Token> {
    let (domain, user) = account::parts(name);
    let (domain, user) = (HSTRING::from(domain), HSTRING::from(user));
    let password = if account::is_builtin(name) {
        PCWSTR::null()
    } else {
        SERVICE_ACCOUNT_PASSWORD
    };
    let mut token = HANDLE::default();
    // SAFETY: the strings outlive the call and the out-pointer is valid.
    let done = unsafe {
        LogonUserW(
            &user,
            &domain,
            password,
            LOGON32_LOGON_SERVICE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    match done {
        Ok(()) => Ok(Token(token)),
        Err(e) => bail!(
            "{}",
            logon_error(name, e.code().0 as u32 & 0xffff, &e.message())
        ),
    }
}

/// Why a sign-in failed, with what to do about the usual causes.
fn logon_error(name: &str, code: u32, message: &str) -> String {
    let what = match code {
        1326 | 1332 | 1317 => {
            "Check the name. A managed service account must also be allowed on this computer: an \
             administrator runs Install-ADServiceAccount here, and Test-ADServiceAccount must \
             say True."
        }
        1385 => {
            "Give the account the right \"Log on as a service\" on this computer, in \
             secpol.msc under Local Policies, User Rights Assignment."
        }
        1311 | 1355 => "The domain cannot be reached from this computer right now.",
        _ => "",
    };
    format!(
        "Cannot sign in as {name}: {} (Windows error {code}). {what}",
        message.trim().trim_end_matches('.')
    )
    .trim_end()
    .to_string()
}

/// Sign-ins kept for the checks, which look every few seconds: when, and None when refused.
type Kept = HashMap<String, (Instant, Option<Arc<Token>>)>;
static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

/// How long a sign-in is kept. A refused one too, or every check would try again.
fn keep_for(signed_in: bool) -> Duration {
    Duration::from_secs(if signed_in { 600 } else { 300 })
}

fn keep(name: &str, token: Option<Arc<Token>>) {
    let mut kept = KEPT.lock().unwrap();
    kept.get_or_insert_default()
        .insert(name.into(), (Instant::now(), token));
}

/// The account, signed in for a check. None when it cannot be. The start of an app never
/// depends on this: its helper signs in by itself.
fn token(name: &str) -> Option<Arc<Token>> {
    // Not locked during the sign-in, which can wait for a domain that does not answer.
    let known = KEPT.lock().unwrap().as_ref().and_then(|k| {
        let (at, t) = k.get(name)?;
        (at.elapsed() < keep_for(t.is_some())).then(|| t.clone())
    });
    known.unwrap_or_else(|| {
        let t = logon(name).ok().map(Arc::new);
        keep(name, t.clone());
        t
    })
}

/// Whether the agent can start apps as `name`. Said when the setting is saved, not at the
/// next start.
pub fn verify(name: &str) -> Result<()> {
    if !job::runs_as_local_system() {
        bail!(
            "Only the installed Keeprun service can run an app as {name}. This agent does not \
             run as LocalSystem."
        );
    }
    let token = logon(name)?;
    // An account that was refused before and works now shows so at once.
    keep(name, Some(Arc::new(token)));
    Ok(())
}

/// The SID of the account, in text.
pub fn sid(name: &str) -> Option<String> {
    let token = token(name)?;
    // Aligned for the TOKEN_USER at its start. The SID behind it is 68 bytes at most.
    let mut buf = [0u64; 32];
    let mut len = 0u32;
    // SAFETY: the buffer is valid for the size passed and lives until the SID is read.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            std::mem::size_of_val(&buf) as u32,
            &mut len,
        )
        .ok()?;
        acl::sid_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid).ok()
    }
}

/// What the account may do in a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Full,
    /// It can read the folder, but not add files to it.
    ReadOnly,
    None,
}

/// Try the folder as the account. None when that cannot be told, e.g. no sign-in.
pub fn access(name: &str, dir: &Path) -> Option<Access> {
    let token = token(name)?;
    let path = HSTRING::from(dir.as_os_str());
    // Some(false) only when Windows says the account may not.
    let may = |rights: u32| {
        // SAFETY: the path outlives the call; a handle that opens is closed right away.
        match unsafe {
            CreateFileW(
                &path,
                rights,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        } {
            Ok(h) => {
                unsafe {
                    let _ = CloseHandle(h);
                }
                Some(true)
            }
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Some(false),
            Err(_) => None,
        }
    };
    // SAFETY: the thread goes back to its own account before anything else runs on it.
    unsafe { ImpersonateLoggedOnUser(token.0).ok()? };
    let read = may(FILE_LIST_DIRECTORY.0);
    let write = may(FILE_ADD_FILE.0);
    if unsafe { RevertToSelf() }.is_err() {
        // The thread is stuck with the app's rights. Going on would only fail in odd ways.
        std::process::abort();
    }
    match (read?, write?) {
        (false, _) => Some(Access::None),
        (true, false) => Some(Access::ReadOnly),
        (true, true) => Some(Access::Full),
    }
}

/// The helper: `keeprun-agent exec-as`. Returns the exit code of the command.
pub fn exec() -> Result<i32> {
    // The console is shared with the command: its Ctrl+Break must not end the helper, which
    // has to pass on the exit code.
    unsafe extern "system" fn ignore(_: u32) -> windows::core::BOOL {
        true.into()
    }
    // SAFETY: the handler is a function that lives as long as the process.
    unsafe { SetConsoleCtrlHandler(Some(ignore), true)? };

    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let launch: Launch =
        serde_json::from_str(&line).context("This command is only for the Keeprun agent")?;
    let token = logon(&launch.account)?;
    load_profile(&launch.account, &token)?;
    let mut vars = own_environment(&token)?;
    vars.retain(|k, _| !launch.drop.iter().any(|d| d.eq_ignore_ascii_case(k)));
    overlay(&mut vars, launch.vars);

    let (process, pid) = start(
        &token,
        &launch.cwd,
        &launch.command,
        &environment_block(&vars),
    )?;
    std::thread::spawn(move || {
        // Nothing more is sent: this returns when the agent closes its end.
        let _ = std::io::stdin().lock().read_to_end(&mut vec![]);
        job::send_ctrl_break(pid);
    });
    let mut code = 1u32;
    // SAFETY: the process handle is owned here and open until the helper ends.
    unsafe {
        WaitForSingleObject(process, INFINITE);
        GetExitCodeProcess(process, &mut code)?;
    }
    Ok(code as i32)
}

/// A managed account gets its own registry and folders, as a service running as it does. The
/// built-in accounts' are always there. Unloaded when the helper ends.
fn load_profile(name: &str, token: &Token) -> Result<()> {
    if account::is_builtin(name) {
        return Ok(());
    }
    let mut user: Vec<u16> = account::parts(name).1.encode_utf16().chain([0]).collect();
    let mut info = PROFILEINFOW {
        dwSize: std::mem::size_of::<PROFILEINFOW>() as u32,
        // PI_NOUI: a service has nobody to show a message to.
        dwFlags: 1,
        lpUserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: the name and the struct outlive the call.
    unsafe { LoadUserProfileW(token.0, &mut info) }
        .with_context(|| format!("Cannot load the profile of {name}"))
}

/// The environment Windows gives the account: its own profile and TEMP, and the machine's PATH.
fn own_environment(token: &Token) -> Result<BTreeMap<String, String>> {
    let mut block = std::ptr::null_mut();
    let mut vars = BTreeMap::new();
    // SAFETY: Windows returns a block of zero-ended strings that ends with an empty one.
    unsafe {
        CreateEnvironmentBlock(&mut block, Some(token.0), false)
            .context("Cannot read the account's environment")?;
        let mut at = block as *const u16;
        while *at != 0 {
            let entry = PCWSTR(at);
            let text = String::from_utf16_lossy(entry.as_wide());
            at = at.add(entry.len() + 1);
            // A name may start with "=", as in "=C:=C:\".
            if let Some(i) = text.char_indices().skip(1).find(|(_, c)| *c == '=') {
                vars.insert(text[..i.0].to_string(), text[i.0 + 1..].to_string());
            }
        }
        let _ = DestroyEnvironmentBlock(block);
    }
    Ok(vars)
}

/// Put `over` on top of `vars`. Windows does not tell names apart by case.
fn overlay(vars: &mut BTreeMap<String, String>, over: BTreeMap<String, String>) {
    for (k, v) in over {
        vars.retain(|have, _| !have.eq_ignore_ascii_case(&k));
        vars.insert(k, v);
    }
}

/// The variables as Windows takes them: sorted by name in upper case, each ended by a zero.
fn environment_block(vars: &BTreeMap<String, String>) -> Vec<u16> {
    let mut sorted: Vec<_> = vars
        .iter()
        // A zero would end the variable early and turn the rest into another one.
        .filter(|(k, v)| !k.is_empty() && !k.contains('\0') && !v.contains('\0'))
        .collect();
    sorted.sort_by_key(|(k, _)| k.to_uppercase());
    let mut block = vec![];
    for (k, v) in sorted {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// Start the command as the account, in the helper's job and console, with its output.
fn start(token: &Token, cwd: &Path, command: &str, env: &[u16]) -> Result<(HANDLE, u32)> {
    let nul = std::fs::File::open("NUL").context("Cannot open NUL")?;
    let cmd = HSTRING::from(job::system_tool("cmd.exe").as_os_str());
    let mut line: Vec<u16> = format!("\"{cmd}\" /d /s /c \"{command}\"")
        .encode_utf16()
        .chain([0])
        .collect();
    let folder = HSTRING::from(cwd.as_os_str());
    let mut desktop = [0u16];
    // SAFETY: every buffer passed lives until the end of this function, past the call that
    // reads it, and the attribute list is as large as Windows asked for.
    unsafe {
        let input = HANDLE(nul.as_raw_handle());
        let output = GetStdHandle(STD_OUTPUT_HANDLE)?;
        let errors = GetStdHandle(STD_ERROR_HANDLE)?;
        // Only these reach the command. The helper's stdin, with the app's secrets, does not.
        let mut handles = vec![input, output];
        if errors != output {
            handles.push(errors);
        }
        for h in &handles {
            SetHandleInformation(*h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
        }
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut space = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(space.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(handles.as_ptr().cast()),
            std::mem::size_of_val(handles.as_slice()),
            None,
            None,
        )?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = input;
        startup.StartupInfo.hStdOutput = output;
        startup.StartupInfo.hStdError = errors;
        // Empty, not null: Windows makes a desktop of the account's own. The helper's is
        // closed to it, and programs that load user32 would not start.
        startup.StartupInfo.lpDesktop = PWSTR(desktop.as_mut_ptr());
        startup.lpAttributeList = list;
        let mut info = PROCESS_INFORMATION::default();
        let started = CreateProcessAsUserW(
            Some(token.0),
            &cmd,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            Some(env.as_ptr().cast()),
            &folder,
            &startup.StartupInfo,
            &mut info,
        );
        DeleteProcThreadAttributeList(list);
        started.with_context(|| format!("Cannot start \"{command}\" in {}", cwd.display()))?;
        let _ = CloseHandle(info.hThread);
        Ok((info.hProcess, info.dwProcessId))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn app_variables_win_whatever_their_case() {
        let mut have = vars(&[("Path", "machine"), ("TEMP", "own")]);
        overlay(&mut have, vars(&[("PATH", "app"), ("PORT", "3000")]));
        assert_eq!(
            have,
            vars(&[("PATH", "app"), ("TEMP", "own"), ("PORT", "3000")])
        );
    }

    #[test]
    fn environment_block_is_sorted_and_cannot_be_split() {
        let block = environment_block(&vars(&[("b", "2"), ("A", "1"), ("X", "1\0EVIL=1")]));
        assert_eq!(String::from_utf16(&block).unwrap(), "A=1\0b=2\0\0");
        assert_eq!(environment_block(&vars(&[])), [0, 0]);
    }

    #[test]
    fn sign_in_errors_say_what_to_do() {
        let e = logon_error(
            r"CONTOSO\web$",
            1326,
            "The user name or password is incorrect.",
        );
        assert!(e.contains("Test-ADServiceAccount"), "{e}");
        assert!(logon_error("x", 1385, "No.").contains("Log on as a service"));
        assert_eq!(
            logon_error("x", 5, "Access is denied."),
            "Cannot sign in as x: Access is denied (Windows error 5)."
        );
    }

    /// A refused account is not tried again at every check, one after the other.
    #[test]
    fn a_refused_sign_in_is_kept() {
        let name = r"KEEPRUN-TEST\nobody$";
        keep(name, None);
        let at = KEPT.lock().unwrap().as_ref().unwrap()[name].0;
        assert!(token(name).is_none());
        assert_eq!(KEPT.lock().unwrap().as_ref().unwrap()[name].0, at);
    }

    /// The developer's own agent must not pretend it can do this.
    #[test]
    fn refused_when_the_agent_is_not_the_service() {
        if !job::runs_as_local_system() {
            assert!(verify(account::NETWORK_SERVICE).is_err());
        }
    }
}
