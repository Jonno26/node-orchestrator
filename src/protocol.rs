//! Host side of the gateway's USB command protocol.
//!
//! This mirrors `stm32f4-rs/src/channel/mod.rs` and `stm32f4-rs/src/command/mod.rs`.
//! The firmware crate is `no_std` and built for the MCU, so it can't be shared with the
//! host. If you change the frame format or command numbers there, change them here too.
//!
//! Every frame, in both directions, has the same 4-byte header:
//!
//! ```text
//! [MAGIC: u8][payload len: u16 big-endian][command: u8][payload]
//! ```
//!
//! Host to gateway: the payload is `[node id][data]`. The gateway sends `[command][data]`
//! over the radio to that node.
//!
//! Gateway to host: the command is [`ACK`] with the node's result as the payload, or
//! [`NACK`] with a 1-byte [`NackReason`] payload saying why the request failed.

use std::fmt;

/// First byte of every frame.
pub const MAGIC: u8 = 0xA5;
/// Largest payload a frame can carry, in either direction.
pub const MAX_PAYLOAD: usize = 256;
/// Header length: magic, two length bytes, command.
pub const HEADER_LEN: usize = 4;
/// Reply command: the request succeeded. The payload is the node's response.
pub const ACK: u8 = 0x80;
/// Reply command: the request failed. The payload is a [`NackReason`] byte.
pub const NACK: u8 = 0x81;

/// Commands a node understands. The values match the firmware's `Command` enum.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Temperature and humidity together. The node replies with a [`Telemetry`].
    GetTelemetry = 0,
    /// Temperature in degrees Celsius, as a big-endian `f32`.
    GetTemp = 1,
    /// Relative humidity in percent, as a big-endian `f32`.
    GetHumidity = 2,
    /// GPS coordinates. Nodes without a GPS NACK it with [`NackReason::Unsupported`].
    GetGpsCord = 3,
    /// "Are you alive?" The node answers with an empty ACK.
    Ping = 4,
}

/// Why the gateway NACKed a request: the 1-byte payload of a NACK frame.
///
/// Mirrors `NackReason` in `stm32f4-rs/src/channel/mod.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NackReason {
    /// The command byte isn't one the gateway or the node knows.
    UnknownCommand,
    /// The node knows the command but can't carry it out.
    Unsupported,
    /// The node id is missing or isn't one of the gateway's `RX_NODES`.
    UnknownNode,
    /// The node didn't answer the radio request after all retries.
    NodeUnreachable,
    /// The gateway couldn't parse the frame the host sent.
    MalformedFrame,
    /// The node's result is too large for a host frame.
    ResponseTooLarge,
    /// The node's response had no status byte or an unknown status.
    MalformedResponse,
    /// A NACK with no reason byte, from gateway firmware older than this protocol.
    Unspecified,
    /// A reason code this host doesn't know.
    Other(u8),
}

impl NackReason {
    /// Decodes a NACK frame's payload.
    pub fn from_payload(payload: &[u8]) -> Self {
        match payload.first() {
            None => NackReason::Unspecified,
            Some(1) => NackReason::UnknownCommand,
            Some(2) => NackReason::Unsupported,
            Some(3) => NackReason::UnknownNode,
            Some(4) => NackReason::NodeUnreachable,
            Some(5) => NackReason::MalformedFrame,
            Some(6) => NackReason::ResponseTooLarge,
            Some(7) => NackReason::MalformedResponse,
            Some(&code) => NackReason::Other(code),
        }
    }
}

impl fmt::Display for NackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NackReason::UnknownCommand => write!(f, "unknown command"),
            NackReason::Unsupported => write!(f, "command not supported by the node"),
            NackReason::UnknownNode => write!(f, "unknown node id"),
            NackReason::NodeUnreachable => write!(f, "node did not answer"),
            NackReason::MalformedFrame => write!(f, "gateway could not parse the request"),
            NackReason::ResponseTooLarge => write!(f, "node's response is too large"),
            NackReason::MalformedResponse => write!(f, "node sent a malformed response"),
            NackReason::Unspecified => {
                write!(f, "no reason given (gateway firmware is likely out of date)")
            }
            NackReason::Other(code) => write!(f, "reason code {code}"),
        }
    }
}

/// A temperature and humidity reading, sent in reply to [`Command::GetTelemetry`].
///
/// On the wire it is [`Telemetry::WIRE_LEN`] bytes: `temp_c` then `humidity`, each a
/// big-endian `f32`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Telemetry {
    /// Temperature in degrees Celsius.
    pub temp_c: f32,
    /// Relative humidity in percent.
    pub humidity: f32,
}

impl Telemetry {
    /// Encoded size in bytes.
    pub const WIRE_LEN: usize = 8;

    /// Decodes a node's telemetry response. Returns `None` if `bytes` is not exactly
    /// [`Telemetry::WIRE_LEN`] long.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; Self::WIRE_LEN] = bytes.try_into().ok()?;
        let (temp, hum) = bytes.split_at(4);
        Some(Self {
            temp_c: f32::from_be_bytes(temp.try_into().ok()?),
            humidity: f32::from_be_bytes(hum.try_into().ok()?),
        })
    }
}

impl fmt::Display for Telemetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2} °C, {:.2} % RH", self.temp_c, self.humidity)
    }
}

/// Builds the frame that asks the gateway to send `command` and `data` to `node_id`.
///
/// Returns `None` if the node id plus `data` is longer than [`MAX_PAYLOAD`].
pub fn encode_request(command: Command, node_id: u8, data: &[u8]) -> Option<Vec<u8>> {
    let payload_len = 1 + data.len();
    if payload_len > MAX_PAYLOAD {
        return None;
    }
    let mut frame = Vec::with_capacity(HEADER_LEN + payload_len);
    frame.push(MAGIC);
    frame.extend_from_slice(&(payload_len as u16).to_be_bytes());
    frame.push(command as u8);
    frame.push(node_id);
    frame.extend_from_slice(data);
    Some(frame)
}

/// A decoded reply header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub command: u8,
    pub payload_len: usize,
}

/// Errors in a reply header from the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderError {
    /// The first byte was not [`MAGIC`].
    BadMagic(u8),
    /// The payload length is larger than [`MAX_PAYLOAD`].
    PayloadTooLarge(usize),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HeaderError::BadMagic(byte) => write!(f, "bad magic byte 0x{byte:02X}"),
            HeaderError::PayloadTooLarge(len) => {
                write!(f, "payload length {len} exceeds {MAX_PAYLOAD}")
            }
        }
    }
}

impl std::error::Error for HeaderError {}

/// Decodes and checks a reply header.
pub fn decode_header(header: [u8; HEADER_LEN]) -> Result<Header, HeaderError> {
    if header[0] != MAGIC {
        return Err(HeaderError::BadMagic(header[0]));
    }
    let payload_len = u16::from_be_bytes([header[1], header[2]]) as usize;
    if payload_len > MAX_PAYLOAD {
        return Err(HeaderError::PayloadTooLarge(payload_len));
    }
    Ok(Header {
        command: header[3],
        payload_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_puts_node_id_first_in_payload() {
        let frame = encode_request(Command::GetTelemetry, 0x01, &[0xAA, 0xBB]).unwrap();
        assert_eq!(frame, [MAGIC, 0x00, 0x03, 0x00, 0x01, 0xAA, 0xBB]);
    }

    #[test]
    fn request_rejects_oversized_payload() {
        assert!(encode_request(Command::GetTemp, 1, &[0; MAX_PAYLOAD]).is_none());
        assert!(encode_request(Command::GetTemp, 1, &[0; MAX_PAYLOAD - 1]).is_some());
    }

    #[test]
    fn header_checks_magic_and_length() {
        assert_eq!(
            decode_header([MAGIC, 0x00, 0x08, ACK]),
            Ok(Header { command: ACK, payload_len: 8 })
        );
        assert_eq!(decode_header([0x00, 0, 0, ACK]), Err(HeaderError::BadMagic(0)));
        assert_eq!(
            decode_header([MAGIC, 0x01, 0x01, ACK]),
            Err(HeaderError::PayloadTooLarge(257))
        );
    }

    #[test]
    fn nack_reason_decodes_payload() {
        assert_eq!(NackReason::from_payload(&[1]), NackReason::UnknownCommand);
        assert_eq!(NackReason::from_payload(&[4]), NackReason::NodeUnreachable);
        assert_eq!(NackReason::from_payload(&[]), NackReason::Unspecified);
        assert_eq!(NackReason::from_payload(&[0x42]), NackReason::Other(0x42));
    }

    #[test]
    fn telemetry_round_trips_firmware_encoding() {
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&21.5f32.to_be_bytes());
        bytes[4..].copy_from_slice(&40.25f32.to_be_bytes());
        assert_eq!(
            Telemetry::from_bytes(&bytes),
            Some(Telemetry { temp_c: 21.5, humidity: 40.25 })
        );
        assert_eq!(Telemetry::from_bytes(&bytes[..7]), None);
    }
}
