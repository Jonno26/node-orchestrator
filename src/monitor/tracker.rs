//! Decides whether a node is online from its replies. No I/O and no clock, so every rule
//! can be tested directly.

use serde::Serialize;

use crate::client::ClientError;
use crate::protocol::NackReason;

/// Whether a node is responding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Online,
    Offline,
    /// The node can't be checked: the gateway is disconnected or the dashboard wasn't
    /// running.
    Unknown,
}

/// What one request says about a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The node replied, even if it refused the command.
    Alive,
    /// The node didn't answer the gateway's radio request.
    Silent,
    /// The gateway doesn't have this node in its `RX_NODES`.
    NotConfigured,
    /// The gateway didn't answer properly, so nothing is known about any node.
    GatewayLost,
    /// The gateway answered, but the reason doesn't show whether the node is alive.
    Inconclusive,
}

/// Works out what a reply says about the node it was addressed to.
pub fn evidence(result: &Result<Vec<u8>, ClientError>) -> Evidence {
    let reason = match result {
        Ok(_) => return Evidence::Alive,
        Err(ClientError::Nack(reason)) => reason,
        Err(_) => return Evidence::GatewayLost,
    };
    match reason {
        // The gateway only sends these after hearing from the node.
        NackReason::Unsupported | NackReason::ResponseTooLarge | NackReason::MalformedResponse => {
            Evidence::Alive
        }
        NackReason::NodeUnreachable => Evidence::Silent,
        NackReason::UnknownNode => Evidence::NotConfigured,
        // The gateway sends UnknownCommand itself, without asking the node, if its own
        // firmware doesn't know the command. Calling that alive would show every node
        // as online.
        NackReason::UnknownCommand
        | NackReason::MalformedFrame
        | NackReason::Unspecified
        | NackReason::Other(_) => Evidence::Inconclusive,
    }
}

/// One node's status and when it last changed.
#[derive(Debug, Clone)]
pub struct Tracker {
    status: Status,
    since: i64,
    /// An online node missed its last request. One more miss makes it offline.
    missed: bool,
}

impl Tracker {
    pub fn new(status: Status, since: i64) -> Self {
        Self {
            status,
            since,
            missed: false,
        }
    }

    pub fn status(&self) -> Status {
        self.status
    }

    /// When the current status began, in UTC milliseconds.
    pub fn since(&self) -> i64 {
        self.since
    }

    /// True after an online node misses one request. Ping it again soon: the next result
    /// decides whether it is offline.
    pub fn needs_check(&self) -> bool {
        self.missed
    }

    /// Applies the result of one request. Returns `true` if the status changed.
    pub fn observe(&mut self, evidence: Evidence, now: i64) -> bool {
        let next = match evidence {
            Evidence::Inconclusive => return false,
            Evidence::Alive => Status::Online,
            Evidence::NotConfigured => Status::Offline,
            Evidence::GatewayLost => Status::Unknown,
            // The gateway already retried over the radio, but a brief fade can outlast
            // that. Don't end a long online period on a single miss.
            Evidence::Silent if self.status == Status::Online && !self.missed => {
                self.missed = true;
                return false;
            }
            Evidence::Silent => Status::Offline,
        };
        self.missed = false;
        if next == self.status {
            return false;
        }
        self.status = next;
        self.since = now;
        true
    }
}

#[cfg(test)]
mod tests;
