//! The telemetry dashboard: polls nodes, stores a week of readings and serves a web UI.
//!
//! - [`sensors`]: what each node is asked for and how the replies are decoded.
//! - [`tracker`]: rules that turn replies into online / offline / unknown.
//! - [`poller`]: the thread that owns the gateway and decides what to send when.
//! - [`simulate`]: a pretend gateway, for running without hardware.
//! - [`store`]: the SQLite database.
//! - [`web`]: the JSON API and the web page.
//!
//! See `docs/dashboard.md` for how to run it and how to add a sensor.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

pub mod poller;
pub mod sensors;
pub mod simulate;
pub mod store;
pub mod tracker;
pub mod web;

/// A command sent to a node and what came back. Shown in the UI's command log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandRecord {
    /// When the reply arrived, in UTC milliseconds.
    pub ts: i64,
    pub command: String,
    /// `ACK`, `NACK`, or `ERROR` if the gateway itself didn't answer properly.
    pub outcome: String,
    /// Why it failed. For an ACK, set only if the payload could not be used.
    pub reason: Option<String>,
    pub latency_ms: i64,
}

/// The current time in UTC milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}
