//! The agent's HTTP API from the desktop shell, for work that runs with no window open: the
//! notification area, background Git checks and automatic updates. The UI itself talks to the
//! agent from the webview.

use keeprun_core::model::{AppView, RunTask};
use keeprun_core::Settings;
use reqwest::Method;
use serde::de::DeserializeOwned;
use std::time::Duration;

pub struct Agent {
    http: reqwest::Client,
}

impl Agent {
    pub fn new() -> Self {
        Self {
            // A stop or restart waits for the app to end, which can take a while.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&RunTask>,
    ) -> Result<T, String> {
        let s = Settings::load().map_err(|e| e.to_string())?;
        let token = keeprun_core::token::read(&s.token_path())
            .map_err(|_| "The agent token could not be read.".to_string())?;
        let mut req = self
            .http
            .request(method, format!("{}{path}", s.base_url()))
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .map_err(|_| "The Keeprun agent is not reachable.".to_string())?;
        if !res.status().is_success() {
            let status = res.status();
            let msg = res
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| v.get("error")?.as_str().map(String::from))
                .unwrap_or_else(|| format!("The agent answered {status}."));
            return Err(msg);
        }
        res.json().await.map_err(|e| e.to_string())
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
