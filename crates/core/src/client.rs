//! Talk to the agent over its named pipe, as the desktop app, the tray, the CLI and the MCP
//! server do.
//!
//! The pipe needs no token: Windows lets only the accounts the agent allows open it (Keeprun
//! Users, the user who installed it, administrators), and the agent learns the caller's account
//! from the pipe. Before sending anything, the client checks that the pipe belongs to
//! LocalSystem or Administrators. Another user can create a pipe of the same name while the
//! agent is stopped, but cannot give it that owner, so a client never talks to an impostor.
//! There is no fallback to the TCP port, where a process holding the port could not be told
//! apart from the agent.

use crate::{Env, Settings};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::{CONTENT_TYPE, HOST};
pub use hyper::{Method, StatusCode};
use std::fmt;
use tokio::net::windows::named_pipe::NamedPipeClient;
pub use tokio_tungstenite::tungstenite::Message;

/// Why the agent could not be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    /// No pipe: the agent is not running.
    NotRunning,
    /// The pipe exists, but Windows refused this account.
    Denied,
    /// The pipe is not the agent's: another user created it.
    NotAgent,
    Other(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentError::NotRunning => write!(f, "The Keeprun agent is not running."),
            AgentError::Denied => write!(
                f,
                "Your Windows account may not use the Keeprun agent. Ask an administrator to add \
                 you to the Keeprun Users group, then sign out and in again."
            ),
            AgentError::NotAgent => write!(
                f,
                "Another program is posing as the Keeprun agent, so Keeprun did not connect. \
                 Restart the Keeprun Agent service, or ask an administrator to."
            ),
            AgentError::Other(e) => write!(f, "Cannot talk to the Keeprun agent: {e}"),
        }
    }
}

impl std::error::Error for AgentError {}

/// A response from the agent.
pub struct Reply {
    pub status: StatusCode,
    pub body: Bytes,
}

impl Reply {
    /// The JSON body, or the agent's error message for a failed request.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        if !self.status.is_success() {
            return Err(self.error());
        }
        serde_json::from_slice(&self.body)
            .map_err(|e| format!("Unexpected response from the agent: {e}"))
    }

    /// The agent's error message, or the status when the body has none.
    pub fn error(&self) -> String {
        serde_json::from_slice::<crate::model::ApiError>(&self.body)
            .map(|e| e.error)
            .unwrap_or_else(|_| self.status.to_string())
    }
}

/// Open a connection to the agent's pipe and check who owns it.
#[cfg(windows)]
pub async fn connect(settings: &Settings) -> Result<NamedPipeClient, AgentError> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING,
    };
    // Read and write data, read attributes and the owner: not GENERIC_WRITE, which would ask
    // for the right to create pipe instances too, which the agent grants nobody.
    const ACCESS: u32 = 0x0001 | 0x0002 | 0x0080 | 0x0002_0000 | 0x0010_0000;
    // Overlapped for tokio; identification only, so the agent can tell who calls but cannot
    // act as the caller.
    const FLAGS: u32 = 0x4000_0000 | 0x0010_0000 | 0x0001_0000;
    let name = HSTRING::from(settings.pipe_name());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let handle = loop {
        // SAFETY: a plain CreateFileW call; the handle is owned by the client below. Only the
        // handle's value outlives this block, so the future stays Send.
        let r = unsafe {
            CreateFileW(
                &name,
                ACCESS,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(FLAGS),
                None,
            )
        }
        .map(|h| h.0 as isize);
        let busy = match r {
            Ok(h) => break h,
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                if std::time::Instant::now() >= deadline {
                    return Err(AgentError::Other(e.message()));
                }
                true
            }
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                return Err(AgentError::NotRunning)
            }
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                return Err(AgentError::Denied)
            }
            Err(e) => return Err(AgentError::Other(e.message())),
        };
        if busy {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    // SAFETY: the handle is a fresh overlapped pipe handle that nothing else owns.
    let client = unsafe { NamedPipeClient::from_raw_handle(handle as _) }
        .map_err(|e| AgentError::Other(e.to_string()))?;
    if settings.env == Env::Prod && !owned_by_system(&client) {
        return Err(AgentError::NotAgent);
    }
    Ok(client)
}

/// Whether LocalSystem or Administrators own the pipe: only the service can create it so.
#[cfg(windows)]
fn owned_by_system(pipe: &NamedPipeClient) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
    };
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid handle and out-pointers; the descriptor and string are freed below.
    unsafe {
        let err = GetSecurityInfo(
            HANDLE(pipe.as_raw_handle() as _),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        );
        if err.is_err() {
            return false;
        }
        let mut text = PWSTR::null();
        let sid = ConvertSidToStringSidW(owner, &mut text)
            .ok()
            .and_then(|_| text.to_string().ok());
        if !text.is_null() {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        matches!(sid.as_deref(), Some("S-1-5-18") | Some("S-1-5-32-544"))
    }
}

/// Send one request. `body` is JSON when given.
pub async fn request(
    settings: &Settings,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<Reply, AgentError> {
    let pipe = connect(settings).await?;
    let io = hyper_util::rt::TokioIo::new(pipe);
    let other = |e: &dyn fmt::Display| AgentError::Other(e.to_string());
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|e| other(&e))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut req = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, "keeprun");
    if body.is_some() {
        req = req.header(CONTENT_TYPE, "application/json");
    }
    let req = req
        .body(Full::new(Bytes::from(body.unwrap_or_default())))
        .map_err(|e| other(&e))?;
    let res = sender.send_request(req).await.map_err(|e| other(&e))?;
    let status = res.status();
    let body = res
        .into_body()
        .collect()
        .await
        .map_err(|e| other(&e))?
        .to_bytes();
    Ok(Reply { status, body })
}

/// GET `path` and decode the JSON, with the agent's message on failure.
pub async fn get<T: serde::de::DeserializeOwned>(
    settings: &Settings,
    path: &str,
) -> Result<T, String> {
    request(settings, Method::GET, path, None)
        .await
        .map_err(|e| e.to_string())?
        .json()
}

/// The log stream of an app: a WebSocket over the pipe. A 404 means no such app.
pub async fn websocket(
    settings: &Settings,
    path: &str,
) -> Result<tokio_tungstenite::WebSocketStream<NamedPipeClient>, Result<StatusCode, AgentError>> {
    let pipe = connect(settings).await.map_err(Err)?;
    match tokio_tungstenite::client_async(format!("ws://keeprun{path}"), pipe).await {
        Ok((ws, _)) => Ok(ws),
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(Ok(r.status())),
        Err(e) => Err(Err(AgentError::Other(e.to_string()))),
    }
}
