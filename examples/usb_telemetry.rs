//! Sends `GetTelemetry` to nodes through the gateway's USB CDC-ACM port and prints the
//! readings. Without `--node`, it first surveys `AVAILABLE_NODES` to find which nodes
//! answer, then asks each of them.
//!
//! Flash the `gateway_node` example on the gateway board and `rx_node` on the node, then:
//!
//! ```text
//! cargo run --example usb_telemetry                          # find the gateway, survey nodes
//! cargo run --example usb_telemetry -- --node 2              # find the gateway, ask node 2
//! cargo run --example usb_telemetry -- --port COM4           # use a port by name
//! cargo run --example usb_telemetry -- -p COM4 -n 0x02       # both
//! cargo run --example usb_telemetry -- --help                # show usage
//! ```

use std::env;
use std::error::Error;
use std::process::ExitCode;

use node_orchestrator::client::{DEFAULT_TIMEOUT, GATEWAY_PID, GATEWAY_SERIAL, GATEWAY_VID};
use node_orchestrator::{AVAILABLE_NODES, GatewayClient, find_gateway_port};

/// Printed for `-h` / `--help`.
fn usage() -> String {
    format!(
        "\
Ask nodes for their temperature and humidity through the radio gateway.

Usage: usb_telemetry [-p PORT] [-n NODE_ID]
       usb_telemetry -h | --help

Options:
  -p, --port PORT     Serial port of the gateway, e.g. COM4 or /dev/ttyACM0.
                      If omitted, the first USB port with VID {GATEWAY_VID:04x},
                      PID {GATEWAY_PID:04x} and serial number \"{GATEWAY_SERIAL}\" is used.
  -n, --node NODE_ID  Node to ask, in decimal (1) or hex (0x01). Must be one of
                      the gateway's RX_NODES. If omitted, the nodes in
                      AVAILABLE_NODES {AVAILABLE_NODES:?} are surveyed and every
                      node that answers is asked.
  -h, --help          Print this help and exit.

Options can be given in any order, and as --port=COM4 / --node=2.

Examples:
  cargo run --example usb_telemetry
  cargo run --example usb_telemetry -- --node 2
  cargo run --example usb_telemetry -- --port COM4
  cargo run --example usb_telemetry -- -p COM4 -n 0x02"
    )
}

/// Parsed command-line options.
struct Args {
    /// `None` means find the gateway by its USB VID/PID/serial number.
    port: Option<String>,
    /// `None` means survey `AVAILABLE_NODES` and ask every node that answers.
    node_id: Option<u8>,
}

/// Parses `--port` / `-p` and `--node` / `-n`, each given at most once.
fn parse_args(args: &[String]) -> Result<Args, Box<dyn Error>> {
    let mut port = None;
    let mut node_id = None;
    let mut args = args.iter();

    while let Some(arg) = args.next() {
        // Accept both `--port COM4` and `--port=COM4`.
        let (flag, inline_value) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };

        let mut value = || {
            inline_value
                .clone()
                .or_else(|| args.next().cloned())
                .ok_or_else(|| format!("{flag} needs a value"))
        };

        match flag {
            "-p" | "--port" => {
                if port.replace(value()?).is_some() {
                    return Err(format!("{flag} given more than once").into());
                }
            }
            "-n" | "--node" => {
                if node_id.replace(parse_node_id(&value()?)?).is_some() {
                    return Err(format!("{flag} given more than once").into());
                }
            }
            other => return Err(format!("unexpected argument {other:?}").into()),
        }
    }

    Ok(Args { port, node_id })
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }

    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("Run with --help for usage.");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let Args { port, node_id } = parse_args(args)?;

    let port_name = match port {
        Some(name) => name,
        None => find_gateway_port()?
            .ok_or("gateway not found; plug it in or pass the port, e.g. --port COM4")?,
    };

    println!("Opening {port_name}");
    let mut client = GatewayClient::open(&port_name, DEFAULT_TIMEOUT)?;

    let nodes = match node_id {
        Some(id) => vec![id],
        None => {
            println!("Surveying nodes {AVAILABLE_NODES:?}");
            let found = client.survey(&AVAILABLE_NODES)?;
            if found.is_empty() {
                return Err("no nodes answered the survey".into());
            }
            println!("Found nodes {found:?}");
            found
        }
    };

    for node_id in nodes {
        match client.get_telemetry(node_id) {
            Ok(telemetry) => println!("Node {node_id}: {telemetry}"),
            // A node can drop out between the survey and this request; report it and
            // carry on with the rest.
            Err(err) => eprintln!("Node {node_id}: {err}"),
        }
    }

    Ok(())
}

/// Parses a node id given in decimal (`1`) or hex (`0x01`).
fn parse_node_id(text: &str) -> Result<u8, Box<dyn Error>> {
    let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u8::from_str_radix(hex, 16),
        None => text.parse(),
    };
    parsed.map_err(|err| format!("invalid node id {text:?}: {err}").into())
}
