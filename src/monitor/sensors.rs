//! The sensors each node is polled for.
//!
//! **To add a sensor, add an entry to [`SENSORS`].** Storage, the API and the web UI all
//! work from this list. `docs/dashboard.md` walks through an example, including the
//! firmware side.

use serde::Serialize;

use crate::protocol::{Command, Telemetry};

/// One number a sensor reports, and how to show it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Metric {
    /// Stored in the database with every sample, so don't change it once it is in use.
    pub key: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
    /// Decimal places shown in the UI.
    pub decimals: u8,
}

/// The result of decoding a sensor's reply.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// One value per entry in [`Sensor::metrics`], in the same order.
    Reading(Vec<f64>),
    /// The node answered, but its sensor isn't working.
    Fault,
    /// The payload isn't in the expected format.
    Malformed,
}

/// Something a node can be asked for: a command, and how to read the reply.
#[derive(Debug)]
pub struct Sensor {
    /// Shown in the UI when the sensor has a fault.
    pub name: &'static str,
    pub command: Command,
    pub metrics: &'static [Metric],
    pub decode: fn(&[u8]) -> Decoded,
}

/// Every sensor to poll. A node that answers `Unsupported` isn't asked again until it
/// next comes online, so sensors that only some nodes have can be listed here.
pub const SENSORS: &[Sensor] = &[Sensor {
    name: "Temperature and humidity",
    command: Command::GetTelemetry,
    metrics: &[
        Metric {
            key: "temp_c",
            name: "Temperature",
            unit: "°C",
            decimals: 1,
        },
        Metric {
            key: "humidity",
            name: "Humidity",
            unit: "% RH",
            decimals: 0,
        },
    ],
    decode: decode_climate,
}];

/// Every metric of every sensor, in display order.
pub fn metrics() -> impl Iterator<Item = &'static Metric> {
    SENSORS.iter().flat_map(|sensor| sensor.metrics)
}

/// Decodes [`Command::GetTelemetry`].
///
/// The firmware has no error status for a failed sensor read: `rx_node.rs` sends -1 for
/// both values instead. One value of -1 is real, since -1 °C is a normal temperature.
fn decode_climate(payload: &[u8]) -> Decoded {
    let Some(Telemetry { temp_c, humidity }) = Telemetry::from_bytes(payload) else {
        return Decoded::Malformed;
    };
    let failed = temp_c == -1.0 && humidity == -1.0;
    if failed || !temp_c.is_finite() || !humidity.is_finite() {
        return Decoded::Fault;
    }
    Decoded::Reading(vec![temp_c.into(), humidity.into()])
}

#[cfg(test)]
mod tests;
