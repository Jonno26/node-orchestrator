//! Host application for the stm32f4-rs radio gateway.
//!
//! - [`protocol`]: the USB command frame format, commands and telemetry decoding.
//! - [`client`]: [`GatewayClient`], which sends commands over the gateway's USB serial port.

pub mod client;
pub mod protocol;

pub use client::{ClientError, GatewayClient, find_gateway_port};
pub use protocol::{Command, Telemetry};

pub const AVAILABLE_NODES: [u8; 2] = [0, 1];
