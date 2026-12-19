//! A client that sends commands to the gateway over its USB CDC-ACM serial port.

use std::fmt;
use std::io::{self, Read, Write};
use std::time::Duration;

use serialport::{ClearBuffer, SerialPort, SerialPortType};

use crate::protocol::{self, ACK, Command, HEADER_LEN, HeaderError, NACK, Telemetry};

/// USB vendor id the gateway firmware reports (`embassy_usb::Config::new(0xc0de, 0xcafe)`).
pub const GATEWAY_VID: u16 = 0xc0de;
/// USB product id the gateway firmware reports.
pub const GATEWAY_PID: u16 = 0xcafe;
/// USB serial number the gateway firmware reports (`device_config.serial_number`).
/// Other boards running embassy-usb examples share the VID/PID, so this is what tells
/// the gateway apart.
pub const GATEWAY_SERIAL: &str = "GATEWAY";
/// How long to wait for a reply. The gateway retries the radio request up to 3 times
/// with a 100 ms timeout, so a reply normally arrives well within this.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors from talking to the gateway.
#[derive(Debug)]
pub enum ClientError {
    /// Opening or configuring the serial port failed.
    Serial(serialport::Error),
    /// Reading or writing the port failed, including timeouts.
    Io(io::Error),
    /// The reply header was invalid.
    Header(HeaderError),
    /// The request payload is larger than the protocol allows.
    RequestTooLarge,
    /// The gateway rejected the request or the radio request failed.
    Nack,
    /// The reply command was neither ACK nor NACK.
    UnexpectedReply(u8),
    /// The node's response could not be decoded for this command.
    MalformedResponse { command: Command, payload: Vec<u8> },
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Serial(err) => write!(f, "serial port error: {err}"),
            ClientError::Io(err) => write!(f, "I/O error: {err}"),
            ClientError::Header(err) => write!(f, "invalid reply: {err}"),
            ClientError::RequestTooLarge => write!(f, "request payload is too large"),
            ClientError::Nack => write!(
                f,
                "gateway sent NACK (unknown node, bad frame, or the node did not answer)"
            ),
            ClientError::UnexpectedReply(cmd) => write!(f, "unexpected reply command 0x{cmd:02X}"),
            ClientError::MalformedResponse { command, payload } => write!(
                f,
                "malformed response to {command:?} ({} bytes): {payload:02X?}",
                payload.len()
            ),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ClientError::Serial(err) => Some(err),
            ClientError::Io(err) => Some(err),
            ClientError::Header(err) => Some(err),
            _ => None,
        }
    }
}

impl From<serialport::Error> for ClientError {
    fn from(err: serialport::Error) -> Self {
        ClientError::Serial(err)
    }
}

impl From<io::Error> for ClientError {
    fn from(err: io::Error) -> Self {
        ClientError::Io(err)
    }
}

impl From<HeaderError> for ClientError {
    fn from(err: HeaderError) -> Self {
        ClientError::Header(err)
    }
}

/// Returns the name of the first serial port whose USB VID, PID and serial number match
/// the gateway ([`GATEWAY_VID`], [`GATEWAY_PID`], [`GATEWAY_SERIAL`]), such as `COM4`
/// or `/dev/ttyACM0`. Returns `None` if no such port is found.
pub fn find_gateway_port() -> Result<Option<String>, ClientError> {
    let port = serialport::available_ports()?
        .into_iter()
        .find(|port| is_gateway(&port.port_type));
    Ok(port.map(|port| port.port_name))
}

/// True if `port_type` is a USB port with the gateway's VID, PID and serial number.
fn is_gateway(port_type: &SerialPortType) -> bool {
    matches!(
        port_type,
        SerialPortType::UsbPort(usb)
            if usb.vid == GATEWAY_VID
                && usb.pid == GATEWAY_PID
                && usb.serial_number.as_deref() == Some(GATEWAY_SERIAL)
    )
}

/// Sends commands to the gateway and reads its replies.
///
/// Generic over the transport so it can be tested without hardware. Use
/// [`GatewayClient::open`] for a real serial port.
pub struct GatewayClient<P> {
    port: P,
}

impl GatewayClient<Box<dyn SerialPort>> {
    /// Opens the gateway's serial port, such as `COM4` or `/dev/ttyACM0`.
    ///
    /// `timeout` is how long each read waits for a reply.
    pub fn open(port_name: &str, timeout: Duration) -> Result<Self, ClientError> {
        // CDC-ACM ignores the baud rate, but the API needs one.
        let mut port = serialport::new(port_name, 115_200).timeout(timeout).open()?;
        // The firmware's `wait_connection` waits for DTR. Some platforms don't set it
        // when the port opens, so set it here.
        port.write_data_terminal_ready(true)?;
        // Drop any bytes left over from an earlier session.
        port.clear(ClearBuffer::All)?;
        Ok(Self { port })
    }
}

impl<P: Read + Write> GatewayClient<P> {
    /// Wraps a transport that is already open.
    pub fn new(port: P) -> Self {
        Self { port }
    }

    /// Sends `command` and `data` to node `node_id` and returns the node's response.
    ///
    /// # Errors
    /// [`ClientError::Nack`] if the gateway rejected the request or the node didn't
    /// answer. I/O errors include read timeouts.
    pub fn request(
        &mut self,
        command: Command,
        node_id: u8,
        data: &[u8],
    ) -> Result<Vec<u8>, ClientError> {
        let frame =
            protocol::encode_request(command, node_id, data).ok_or(ClientError::RequestTooLarge)?;
        self.port.write_all(&frame)?;
        self.port.flush()?;

        let mut header = [0u8; HEADER_LEN];
        self.port.read_exact(&mut header)?;
        let header = protocol::decode_header(header)?;

        // Read the payload even for a NACK, so the next reply starts on a header.
        let mut payload = vec![0u8; header.payload_len];
        self.port.read_exact(&mut payload)?;

        match header.command {
            ACK => Ok(payload),
            NACK => Err(ClientError::Nack),
            other => Err(ClientError::UnexpectedReply(other)),
        }
    }

    /// Asks node `node_id` for its latest temperature and humidity.
    pub fn get_telemetry(&mut self, node_id: u8) -> Result<Telemetry, ClientError> {
        let command = Command::GetTelemetry;
        let payload = self.request(command, node_id, &[])?;
        Telemetry::from_bytes(&payload)
            .ok_or(ClientError::MalformedResponse { command, payload })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MAGIC;
    use std::io::Cursor;

    /// A fake port: reads come from `rx`, writes go to `tx`.
    struct FakePort {
        rx: Cursor<Vec<u8>>,
        tx: Vec<u8>,
    }

    impl FakePort {
        fn replying(reply: Vec<u8>) -> Self {
            Self { rx: Cursor::new(reply), tx: Vec::new() }
        }
    }

    impl Read for FakePort {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for FakePort {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn usb_port(vid: u16, pid: u16, serial: Option<&str>) -> SerialPortType {
        SerialPortType::UsbPort(serialport::UsbPortInfo {
            vid,
            pid,
            serial_number: serial.map(str::to_owned),
            manufacturer: None,
            product: None,
        })
    }

    #[test]
    fn gateway_needs_matching_vid_pid_and_serial() {
        assert!(is_gateway(&usb_port(GATEWAY_VID, GATEWAY_PID, Some(GATEWAY_SERIAL))));
        // Another embassy-usb board: same VID/PID, different serial.
        assert!(!is_gateway(&usb_port(GATEWAY_VID, GATEWAY_PID, Some("12345678"))));
        assert!(!is_gateway(&usb_port(GATEWAY_VID, GATEWAY_PID, None)));
        assert!(!is_gateway(&usb_port(0x1234, GATEWAY_PID, Some(GATEWAY_SERIAL))));
        assert!(!is_gateway(&SerialPortType::Unknown));
    }

    #[test]
    fn get_telemetry_sends_request_and_decodes_ack() {
        let mut reply = vec![MAGIC, 0x00, 0x08, ACK];
        reply.extend_from_slice(&22.0f32.to_be_bytes());
        reply.extend_from_slice(&55.5f32.to_be_bytes());
        let mut client = GatewayClient::new(FakePort::replying(reply));

        let telemetry = client.get_telemetry(0x01).unwrap();

        assert_eq!(telemetry, Telemetry { temp_c: 22.0, humidity: 55.5 });
        assert_eq!(client.port.tx, [MAGIC, 0x00, 0x01, Command::GetTelemetry as u8, 0x01]);
    }

    #[test]
    fn nack_is_an_error() {
        let mut client = GatewayClient::new(FakePort::replying(vec![MAGIC, 0, 0, NACK]));
        assert!(matches!(client.get_telemetry(0x07), Err(ClientError::Nack)));
    }

    #[test]
    fn wrong_length_telemetry_is_malformed() {
        let reply = vec![MAGIC, 0x00, 0x02, ACK, 0x12, 0x34];
        let mut client = GatewayClient::new(FakePort::replying(reply));
        assert!(matches!(
            client.get_telemetry(0x01),
            Err(ClientError::MalformedResponse { .. })
        ));
    }

    #[test]
    fn truncated_reply_is_an_io_error() {
        let mut client = GatewayClient::new(FakePort::replying(vec![MAGIC, 0x00]));
        assert!(matches!(client.get_telemetry(0x01), Err(ClientError::Io(_))));
    }
}
