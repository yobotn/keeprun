//! The agent's API from the desktop shell, over its named pipe: for the webview, which holds
//! no token and calls through `agent_request`, and for work that runs with no window open:
//! the notification area, background Git checks and automatic updates.

use keeprun_core::client::Method;
use keeprun_core::model::{AppView, RunTask};
use keeprun_core::Settings;
use serde::de::DeserializeOwned;
use std::time::Duration;

pub struct Agent;

impl Agent {
    pub fn new() -> Self {
        Self
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&RunTask>,
    ) -> Result<T, String> {
        let s = Settings::load().map_err(|e| e.to_string())?;
        let body = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| e.to_string())?;
        // A stop or restart waits for the app to end, which can take a while.
        tokio::time::timeout(
            Duration::from_secs(120),
            keeprun_core::client::request(&s, method, path, body),
        )
        .await
        .map_err(|_| "The Keeprun agent did not answer.".to_string())?
        .map_err(|e| e.to_string())?
        .json()
    }

    pub async fn app(&self, id: &str) -> Result<AppView, String> {
        self.call(Method::GET, &format!("/apps/{}", enc(id)), None)
            .await
    }

    pub async fn run_task(&self, id: &str, name: &str) -> Result<AppView, String> {
        let body = RunTask {
            name: Some(name.to_string()),
            command: None,
            restart: false,
            start: false,
        };
        self.call(
            Method::POST,
            &format!("/apps/{}/tasks/run", enc(id)),
            Some(&body),
        )
        .await
    }

    /// "start", "stop" or "restart".
    pub async fn action(&self, id: &str, verb: &str) -> Result<AppView, String> {
        self.call(Method::POST, &format!("/apps/{}/{verb}", enc(id)), None)
            .await
    }

    /// Wait for the task started at or after `since` to end. Its exit code, or None when it
    /// was stopped or reported none.
    pub async fn task_end(&self, id: &str, since: u64) -> Result<Option<i32>, String> {
        // Builds can take a while: give up after an hour.
        for _ in 0..7200 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let v = self.app(id).await?;
            if let Some(r) = v.task.filter(|r| r.started_at >= since && !r.running) {
                return Ok(r.exit_code);
            }
        }
        Err("The task did not end within an hour.".into())
    }
}

/// Percent-encode an app id for a URL path.
fn enc(id: &str) -> String {
    id.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
