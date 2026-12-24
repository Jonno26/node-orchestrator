//! Host application for the stm32f4-rs radio gateway.
//!
//! - [`protocol`]: the USB command frame format, commands and telemetry decoding.
//! - [`client`]: [`GatewayClient`], which sends commands over the gateway's USB serial port.
//! - [`monitor`]: the telemetry dashboard: polling, storage and the web server.

pub mod client;
pub mod monitor;
pub mod protocol;

pub use client::{ClientError, GatewayClient, find_gateway_port};
pub use protocol::{Command, NackReason, Telemetry};

/// Node ids the host may find. [`GatewayClient::survey`] checks which of these answer.
///
/// Keep in step with `RX_NODES` in the firmware: the gateway NACKs any id not in
/// `RX_NODES`, so such ids are never found.
pub const AVAILABLE_NODES: [u8; 2] = [1, 2];
