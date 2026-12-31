//! The API on a named pipe, `\\.\pipe\keeprun`, for the desktop app, tray, CLI and MCP.
//!
//! Windows checks the pipe's access list when a client opens it, so a caller needs no token.
//! In prod the list admits whoever may read the token file (SYSTEM, Administrators, Keeprun
//! Users and the user who installed Keeprun), so both doors to the agent let in the same
//! accounts; `rotate-token` and its restart update both. The agent creates the first instance,
//! so it never shares the name with another program, and refuses remote clients.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::AsRawHandle;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    SID_NAME_USE, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Who is on the other end of a pipe connection: their Windows account, `DOMAIN\name`.
#[derive(Clone, Debug, Default)]
pub struct Caller {
    pub user: String,
}

/// Read and write data, read attributes and the security descriptor: what a client needs.
/// Not FILE_CREATE_PIPE_INSTANCE, so no client can serve other clients under this name.
const CLIENT_ACCESS: u32 = 0x0012_018b;

/// The security descriptor for the pipe: owned by the agent's own account (`server`,
/// LocalSystem for the service, which clients check), full control for it, SYSTEM and
/// Administrators, client access for each of `clients`. The owner needs full control to
/// create the second and later instances.
pub fn sddl(server: &str, clients: &[String]) -> String {
    let mut s = format!("O:{server}D:P(A;;GA;;;SY)(A;;GA;;;BA)");
    let full = ["S-1-5-18", "S-1-5-32-544", server];
    if !full[..2].contains(&server) {
        s.push_str(&format!("(A;;GA;;;{server})"));
    }
    for sid in clients {
        if !full.contains(&sid.as_str()) {
            s.push_str(&format!("(A;;0x{CLIENT_ACCESS:x};;;{sid})"));
        }
    }
    s
}

/// Groups that hold every local user. The token file never lists them once it is locked
/// down, but if it ever does, the pipe still admits only named accounts and Keeprun Users.
const BROAD: &[&str] = &["S-1-1-0", "S-1-5-11", "S-1-5-32-545", "S-1-5-4", "S-1-5-7"];

/// The pipe's clients from the token file's access list, without groups that hold everyone.
pub fn clients(token_sids: Vec<String>) -> Vec<String> {
    token_sids
        .into_iter()
        .filter(|sid| {
            let broad = BROAD.contains(&sid.as_str());
            if broad {
                tracing::warn!(%sid, "the token file admits a group of all users; the pipe does not");
            }
            !broad
        })
        .collect()
}

/// Holds the name `keeprun-agent-<pipe>` while this agent runs, so a second agent of the same
/// environment stops at once. For the service the name is in `Global\`, where a standard
/// user cannot create objects, so nobody can take it first.
pub struct Instance(isize);

impl Instance {
    pub fn claim(pipe_name: &str, global: bool) -> io::Result<Option<Self>> {
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        let tail = pipe_name.rsplit('\\').next().unwrap_or(pipe_name);
        let name = HSTRING::from(format!(
            "{}\\keeprun-agent-{tail}",
            if global { "Global" } else { "Local" }
        ));
        // SAFETY: plain CreateMutexW; the handle is closed in Drop.
        unsafe {
            let h = CreateMutexW(None, false, &name).map_err(io::Error::other)?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return Ok(None);
            }
            Ok(Some(Instance(h.0 as isize)))
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle from CreateMutexW, closed once.
        unsafe {
            let _ = CloseHandle(HANDLE(self.0 as _));
        }
    }
}

/// A security descriptor kept alive for as long as pipe instances are created with it.
struct Security {
    sd: PSECURITY_DESCRIPTOR,
    attrs: SECURITY_ATTRIBUTES,
}

// SAFETY: the descriptor is immutable after creation and freed only on drop.
unsafe impl Send for Security {}
unsafe impl Sync for Security {}

impl Security {
    fn new(sddl: &str) -> io::Result<Self> {
        let text = HSTRING::from(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid SDDL string and out-pointer; freed in Drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(text.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(io::Error::other)?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        Ok(Security { sd, attrs })
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.sd.0)));
        }
    }
}

pub struct PipeListener {
    name: String,
    security: Security,
    next: Option<NamedPipeServer>,
    /// Account names by SID: looking one up can ask a domain controller, so once per account.
    names: std::collections::HashMap<String, String>,
}

impl PipeListener {
    /// Create the first instance. Fails if any program already has a pipe of this name.
    pub fn bind(name: &str, sddl: &str) -> io::Result<Self> {
        let mut l = PipeListener {
            name: name.to_string(),
            security: Security::new(sddl)?,
            next: None,
            names: Default::default(),
        };
        l.next = Some(l.create(true)?);
        Ok(l)
    }

    fn create(&self, first: bool) -> io::Result<NamedPipeServer> {
        let mut o = ServerOptions::new();
        o.first_pipe_instance(first).reject_remote_clients(true);
        // SAFETY: the attributes and their descriptor live as long as `self`.
        unsafe {
            o.create_with_security_attributes_raw(
                &self.name,
                &self.security.attrs as *const SECURITY_ATTRIBUTES as *mut c_void,
            )
        }
    }
}

impl axum::serve::Listener for PipeListener {
    type Io = NamedPipeServer;
    type Addr = Caller;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let server = match self.next.take() {
                Some(s) => s,
                None => match self.create(false) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::error!("cannot create a pipe instance: {e}");
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        continue;
                    }
                },
            };
            if let Err(e) = server.connect().await {
                tracing::debug!("pipe client left before connecting: {e}");
                continue;
            }
            // The next client gets a new instance while this one is served.
            self.next = self.create(false).ok();
            let user = client_sid(&server).map(|sid| {
                self.names
                    .entry(sid.clone())
                    .or_insert_with(|| account_name(&sid).unwrap_or(sid))
                    .clone()
            });
            let caller = Caller {
                user: user.unwrap_or_else(|| "unknown".into()),
            };
            return (server, caller);
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(Caller::default())
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, PipeListener>>
    for Caller
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, PipeListener>) -> Self {
        stream.remote_addr().clone()
    }
}

/// The SID of the account of the process on the other end of the pipe.
fn client_sid(pipe: &NamedPipeServer) -> Option<String> {
    let mut pid = 0u32;
    // SAFETY: valid pipe handle and out-pointer.
    unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle() as _), &mut pid) }.ok()?;
    with_process_sid(pid, |sid| crate::acl::sid_string(sid).ok())
}

/// Run `f` with the SID of the account a process runs as.
fn with_process_sid<T>(
    pid: u32,
    f: impl FnOnce(windows::Win32::Security::PSID) -> Option<T>,
) -> Option<T> {
    // SAFETY: handles are closed before returning; the buffer is sized by the first call and
    // outlives `f`.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        opened.ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        f(user.User.Sid)
    }
}

/// `DOMAIN\\name` for a SID string.
pub fn account_name(sid: &str) -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows::Win32::Security::PSID;
    let text = HSTRING::from(sid);
    let mut psid = PSID::default();
    // SAFETY: valid string and out-pointer; the SID is freed below.
    unsafe { ConvertStringSidToSidW(PCWSTR(text.as_ptr()), &mut psid) }.ok()?;
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let (mut n, mut d) = (name.len() as u32, domain.len() as u32);
    let mut kind = SID_NAME_USE::default();
    // SAFETY: buffers and lengths match; psid is valid until freed.
    let found = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            psid,
            Some(windows::core::PWSTR(name.as_mut_ptr())),
            &mut n,
            Some(windows::core::PWSTR(domain.as_mut_ptr())),
            &mut d,
            &mut kind,
        )
    };
    // SAFETY: allocated by ConvertStringSidToSidW.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(psid.0)));
    }
    found.ok()?;
    let name = String::from_utf16_lossy(&name[..n as usize]);
    let domain = String::from_utf16_lossy(&domain[..d as usize]);
    Some(if domain.is_empty() {
        name
    } else {
        format!("{domain}\\{name}")
    })
}

/// The SID of the account this process runs as, as a string.
pub fn own_sid() -> Option<String> {
    with_process_sid(std::process::id(), |sid| crate::acl::sid_string(sid).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_clients_no_right_to_create_instances() {
        let s = sddl(
            "S-1-5-18",
            &[
                "S-1-5-18".into(),
                "S-1-5-32-544".into(),
                "S-1-5-21-1-2-3-1009".into(),
            ],
        );
        assert_eq!(
            s,
            "O:S-1-5-18D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12018b;;;S-1-5-21-1-2-3-1009)"
        );
        // A dev agent runs as its developer, who gets full control of their own pipe.
        let me = "S-1-5-21-1-2-3-1001".to_string();
        assert_eq!(
            sddl(&me, std::slice::from_ref(&me)),
            "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;S-1-5-21-1-2-3-1001)"
        );
        // FILE_CREATE_PIPE_INSTANCE is 0x4.
        assert_eq!(CLIENT_ACCESS & 0x4, 0);
    }

    #[test]
    fn leaves_groups_of_all_users_out() {
        let kept = clients(vec![
            "S-1-5-18".into(),
            "S-1-5-32-545".into(),
            "S-1-1-0".into(),
            "S-1-5-21-1-2-3-1009".into(),
        ]);
        assert_eq!(kept, vec!["S-1-5-18", "S-1-5-21-1-2-3-1009"]);
    }

    #[test]
    fn a_second_claim_on_the_same_pipe_fails() {
        let name = format!(r"\\.\pipe\keeprun-test-{}", std::process::id());
        let first = Instance::claim(&name, false).unwrap();
        assert!(first.is_some());
        assert!(Instance::claim(&name, false).unwrap().is_none());
        drop(first);
        assert!(Instance::claim(&name, false).unwrap().is_some());
    }

    #[test]
    fn names_the_account_of_this_process() {
        let me = account_name(&own_sid().unwrap()).unwrap();
        assert!(me.contains('\\'), "{me}");
    }
}
