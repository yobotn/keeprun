//! The agent's API from the desktop shell, over its named pipe: for the webview, which holds
//! no token and calls through `agent_request`, and for work that runs with no window open:
//! the notification area, background Git checks and automatic updates.

use keeprun_core::client::Method;
use keeprun_core::model::AppView;
use keeprun_core::update;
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
        body: Option<&update::Request>,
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

    /// Run the steps an update needs after the pull. Answers once they began.
    pub async fn update(
        &self,
        id: &str,
        body: &update::Request,
    ) -> Result<update::Started, String> {
        self.call(
            Method::POST,
            &format!("/apps/{}/update", enc(id)),
            Some(body),
        )
        .await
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
