//! Shared types and configuration for the Keeprun agent, CLI and desktop UI.

pub mod account;
pub mod agent_note;
pub mod agent_rules;
pub mod build;
pub mod check;
#[cfg(windows)]
pub mod client;
pub mod config;
pub mod detect;
pub mod git;
pub mod issue;
pub mod migrate;
pub mod model;
pub mod phase;
pub mod ports;
pub mod sessions;
pub mod token;
pub mod update;
pub mod user;

pub use config::{Env, Settings};
