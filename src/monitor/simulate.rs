//! A pretend gateway with two nodes, for trying the dashboard without hardware.
//!
//! It follows a script, so the page can be seen in every state:
//! - Node 1 drops out from the third to the fourth minute of every ten.
//! - Node 2 is switched on after one minute. Use "Scan now" to find it.

use super::poller::{Clock, NodeLink};
use crate::client::ClientError;
use crate::protocol::{Command, NackReason};

const MINUTE: i64 = 60_000;

pub struct SimulatedGateway {
    clock: Clock,
    started: i64,
}

impl SimulatedGateway {
    /// The script starts now, by `clock`.
    pub fn new(clock: Clock) -> Self {
        let started = clock();
        Self { clock, started }
    }
}

impl NodeLink for SimulatedGateway {
    fn request(
        &mut self,
        command: Command,
        node_id: u8,
        _data: &[u8],
    ) -> Result<Vec<u8>, ClientError> {
        let now = (self.clock)();
        let elapsed = now - self.started;
        let answers = match node_id {
            1 => !(2 * MINUTE..3 * MINUTE).contains(&(elapsed % (10 * MINUTE))),
            2 => elapsed >= MINUTE,
            _ => return Err(ClientError::Nack(NackReason::UnknownNode)),
        };
        if !answers {
            return Err(ClientError::Nack(NackReason::NodeUnreachable));
        }

        // A slow daily swing with a little ripple, offset between the two nodes.
        let day = std::f64::consts::TAU * now as f64 / (24.0 * 60.0 * MINUTE as f64);
        let swing = (day + f64::from(node_id)).sin() + 0.1 * (day * 97.0).sin();
        let temp = (20.5 + 2.5 * swing) as f32;
        let humidity = (50.0 - 8.0 * swing) as f32;
        match command {
            Command::Ping => Ok(Vec::new()),
            Command::GetTelemetry => Ok([temp.to_be_bytes(), humidity.to_be_bytes()].concat()),
            Command::GetTemp => Ok(temp.to_be_bytes().to_vec()),
            Command::GetHumidity => Ok(humidity.to_be_bytes().to_vec()),
            Command::GetGpsCord => Err(ClientError::Nack(NackReason::Unsupported)),
        }
    }
}

#[cfg(test)]
mod tests;
